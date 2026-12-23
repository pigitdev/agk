//! Anthropic Messages API wire types and the mapping to/from Agenkit's neutral
//! request/response.
//!
//! The Messages API differs from OpenAI Chat Completions in three ways this
//! module bridges: the system prompt is a **top-level field** (not a message
//! role), tool use/results are **content blocks** inside user/assistant
//! messages (there is no `tool` role), and there is **no `response_format`**.
//! Structured output uses JSON outputs (`output_config.format`) on the models
//! that accept them, and otherwise forces a single tool whose `input_schema` is
//! the desired shape, or asks for the shape in the system prompt.
//!
//! [`MessagesRequest::with_cache`] adds prompt-cache breakpoints (Anthropic
//! caches by prefix, in the order tools, system, messages): one on the last
//! tool, one on the system prompt, and one on the last block of a continuing
//! conversation, so each step of an agent loop reads what the step before it
//! wrote.

use serde::{Deserialize, Serialize, Serializer};
use snout::server::{FinishReason, GenerateRequest, GenerateResponse};
use snout_core::{
    AgenkitError, AgenkitResult, Content, ContentPart, Message, ProviderFailure, Role,
    ThinkingLevel, ToolCall, ToolDescriptor, ToolNameMap, Usage,
};

use crate::PromptCaching;

mod json_output;

use json_output::json_output_schema;

/// Parts of a request a model was found to refuse with a 400, so later
/// requests leave them out. Learned per model and kept by the provider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Refused {
    /// Adaptive thinking: the model takes a thinking budget instead.
    pub(crate) adaptive: bool,
    /// `display` on the thinking block.
    pub(crate) display: bool,
    /// `output_config.effort`.
    pub(crate) effort: bool,
}

/// Name of the synthetic tool used to coax schema-shaped structured output.
/// Conforms to Anthropic's `^[a-zA-Z0-9_-]{1,64}$` tool-name rule.
pub(crate) const STRUCTURED_TOOL_NAME: &str = "structured_output";

/// How a Claude model is asked to reason. The model list says which shape a
/// model takes; [`Refused`] corrects it when Anthropic refuses that shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThinkingStyle {
    /// `{"type":"enabled","budget_tokens":N}`: Claude 4.5 and earlier.
    Budget,
    /// `{"type":"adaptive"}`, depth through `output_config.effort`: Opus and
    /// Sonnet 4.6 (where budgets are deprecated) and every later model (where
    /// a budget is refused with a 400).
    Adaptive {
        /// The model reasons when the request says nothing, and cannot be
        /// told not to. A forced `tool_choice` is refused while it reasons.
        by_default: bool,
        /// Ask for reasoning text with `display: "summarized"`, unless the
        /// model was found to refuse the field.
        summarize: bool,
    },
}

/// `output_config.effort` for a [`ThinkingLevel`] on an adaptive model.
fn reasoning_effort(level: ThinkingLevel) -> Option<&'static str> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Minimal | ThinkingLevel::Low => Some("low"),
        ThinkingLevel::Medium => Some("medium"),
        ThinkingLevel::High => Some("high"),
        ThinkingLevel::ExtraHigh => Some("xhigh"),
        ThinkingLevel::Max => Some("max"),
    }
}

/// The smallest `budget_tokens` the Messages API accepts.
const MIN_BUDGET_TOKENS: u32 = 1_024;

/// Map a [`ThinkingLevel`] to an Anthropic extended-thinking `budget_tokens`,
/// also the output room added for an adaptive model's reasoning. `Off`
/// requests no thinking. Each level is a share of `output_limit`, the
/// model's output limit, so a model with more output room thinks longer at
/// the same level: a sixteenth at `Low`, doubling at each level to half at
/// `ExtraHigh`, and three quarters at `Max`. `Minimal` is the smallest budget
/// the API accepts.
fn reasoning_budget(level: ThinkingLevel, output_limit: u32) -> Option<u32> {
    let share = match level {
        ThinkingLevel::Off => return None,
        ThinkingLevel::Minimal => 0,
        ThinkingLevel::Low => output_limit / 16,
        ThinkingLevel::Medium => output_limit / 8,
        ThinkingLevel::High => output_limit / 4,
        ThinkingLevel::ExtraHigh => output_limit / 2,
        ThinkingLevel::Max => output_limit - output_limit / 4,
    };
    Some(share.max(MIN_BUDGET_TOKENS))
}

// Tool-name sanitization and the collision-safe reverse map live in
// `snout_core::tool_name` (shared with the OpenAI provider).

// ---- request ----------------------------------------------------------------

#[derive(Serialize)]
pub(crate) struct MessagesRequest {
    pub(crate) model: String,
    /// Anthropic **requires** `max_tokens`; the provider supplies a default
    /// when the neutral request leaves it unset.
    pub(crate) max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) system: Option<SystemPrompt>,
    pub(crate) messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tools: Vec<WireTool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_choice: Option<ToolChoice>,
    /// The reasoning request (roadmap W4): a budget or adaptive, by the
    /// model ([`ThinkingStyle`]); omitted unless requested for a model that
    /// reasons.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) thinking: Option<ThinkingConfig>,
    /// `effort` with adaptive thinking and `format` for JSON outputs; omitted
    /// when neither applies, and when the caller's `provider_options` carry
    /// their own `output_config`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) output_config: Option<OutputConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stream: Option<bool>,
    /// Provider-specific extra body fields
    /// (`GenerateRequest::provider_options`), flattened verbatim into the top
    /// level of the request. Serialized after the typed fields, so a
    /// duplicated key reaches the provider twice (most JSON parsers keep the
    /// later one).
    #[serde(flatten)]
    pub(crate) extra: serde_json::Map<String, serde_json::Value>,
}

/// Anthropic's thinking request block: `{"type":"enabled","budget_tokens":N}`
/// for a [`ThinkingStyle::Budget`] model, `{"type":"adaptive"}` (with
/// `"display":"summarized"` where the model needs it) otherwise.
#[derive(Serialize)]
pub(crate) struct ThinkingConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) block_binding: Option<BlockBinding>,
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) budget_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) display: Option<&'static str>,
}

#[derive(Serialize)]
pub(crate) struct BlockBinding {
    prefix_mismatch_behavior: crate::PrefixMismatch,
}

/// `output_config`: how much the model reasons on an adaptive model, and the
/// JSON Schema its answer must match.
#[derive(Serialize)]
pub(crate) struct OutputConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) effort: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) format: Option<OutputFormat>,
}

/// `output_config.format`: `{"type":"json_schema","schema":{..}}`.
#[derive(Serialize)]
pub(crate) struct OutputFormat {
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) schema: serde_json::Value,
}

impl MessagesRequest {
    /// Map a neutral request. `stream` toggles SSE; `default_max_tokens` fills
    /// the required cap when the request omits one.
    ///
    /// Errors (config) when the request carries media this wire cannot deliver
    /// — see [`GenerateRequest::ensure_media_support`] — instead of silently
    /// dropping an attachment.
    #[cfg(test)]
    pub(crate) fn from_agenkit(
        request: &GenerateRequest,
        stream: bool,
        default_max_tokens: u32,
    ) -> AgenkitResult<Self> {
        Self::from_agenkit_with_binding(
            request,
            stream,
            default_max_tokens,
            None,
            Refused::default(),
        )
    }

    pub(crate) fn from_agenkit_with_binding(
        request: &GenerateRequest,
        stream: bool,
        default_max_tokens: u32,
        binding: Option<crate::PrefixMismatch>,
        refused: Refused,
    ) -> AgenkitResult<Self> {
        request.ensure_media_support()?;
        request.ensure_tool_support()?;
        // The Messages API has no system role: hoist `request.system` plus any
        // System-role messages into the top-level `system` field.
        let mut system = request.system.clone();
        for message in &request.messages {
            if message.role == Role::System {
                append_system(&mut system, message.content.as_text());
            }
        }

        // Collision-safe tool-name map for this request's tools, used for both
        // the tool defs and any replayed assistant tool calls in history.
        let names = ToolNameMap::from_descriptors(&request.tools);
        let messages = fold_messages(&request.messages, &names);

        let mut tools: Vec<WireTool> = request
            .tools
            .iter()
            .map(|tool| WireTool::from_descriptor(tool, &names))
            .collect();
        let has_user_tools = !tools.is_empty();

        let metadata = request.model_info.as_deref();
        let style = match metadata {
            Some(model) if model.reasoning == Some(false) => None,
            Some(model) => match model.thinking_style {
                Some(snout::server::ThinkingStyle::Adaptive) => Some(ThinkingStyle::Adaptive {
                    by_default: model.thinking_can_disable == Some(false),
                    summarize: true,
                }),
                Some(snout::server::ThinkingStyle::Budget) => Some(ThinkingStyle::Budget),
                None => None,
            },
            // A model the model list does not know is asked in the current
            // shape; one that refuses it gets a budget from then on.
            None => Some(ThinkingStyle::Adaptive {
                by_default: false,
                summarize: true,
            }),
        };
        let style = match style {
            Some(ThinkingStyle::Adaptive { .. }) if refused.adaptive => Some(ThinkingStyle::Budget),
            Some(ThinkingStyle::Adaptive { by_default, .. }) if refused.display => {
                Some(ThinkingStyle::Adaptive {
                    by_default,
                    summarize: false,
                })
            }
            style => style,
        };
        let block_binding = binding.map(|prefix_mismatch_behavior| BlockBinding {
            prefix_mismatch_behavior,
        });
        let level = request.thinking;
        let limit = metadata.and_then(|model| model.max_output);
        // Budgets scale with the model's output limit; a model the model list
        // gives none for is scaled to the default output.
        let budget = |level| reasoning_budget(level, limit.unwrap_or(default_max_tokens));
        // `(request block, effort, output room added for the reasoning)`.
        let (thinking, effort, thinking_room) = match style {
            Some(ThinkingStyle::Budget) => match budget(level) {
                Some(budget) => (
                    Some(ThinkingConfig {
                        block_binding: None,
                        kind: "enabled",
                        budget_tokens: Some(budget),
                        display: None,
                    }),
                    None,
                    budget,
                ),
                None => (None, None, 0),
            },
            Some(ThinkingStyle::Adaptive {
                by_default,
                summarize,
            }) => match budget(level) {
                Some(room) => (
                    Some(ThinkingConfig {
                        block_binding,
                        kind: "adaptive",
                        budget_tokens: None,
                        display: summarize.then_some("summarized"),
                    }),
                    reasoning_effort(level),
                    room,
                ),
                // Asked for none, a model that reasons anyway still does, at
                // its default effort: leave it room so its answer is not cut.
                // It still replays its thinking, so an explicit adaptive block
                // carries the binding setting. A model that can turn thinking
                // off keeps it off.
                None if by_default => (
                    block_binding.map(|binding| ThinkingConfig {
                        kind: "adaptive",
                        budget_tokens: None,
                        display: None,
                        block_binding: Some(binding),
                    }),
                    None,
                    budget(ThinkingLevel::Medium).unwrap_or(0),
                ),
                None if metadata.and_then(|model| model.thinking_can_disable) == Some(true) => (
                    Some(ThinkingConfig {
                        kind: "disabled",
                        budget_tokens: None,
                        display: None,
                        block_binding: None,
                    }),
                    None,
                    0,
                ),
                None => (None, None, 0),
            },
            None => (None, None, 0),
        };
        let reasons = thinking
            .as_ref()
            .is_some_and(|config| config.kind != "disabled")
            || matches!(
                style,
                Some(ThinkingStyle::Adaptive {
                    by_default: true,
                    ..
                })
            );

        // Structured output: Anthropic has no `response_format`.
        let callers_output_config = request.provider_options.contains_key("output_config");
        let mut tool_choice = None;
        let mut format = None;
        if let Some(schema) = &request.json_schema {
            // JSON outputs hold the answer to the schema, with or without user
            // tools and while the model reasons. A caller that sends its own
            // `output_config` owns that object, so it keeps the older paths.
            let native = metadata.and_then(|model| model.structured_output) == Some(true);
            let json_output = (!callers_output_config && native)
                .then(|| json_output_schema(schema))
                .flatten();
            if let Some(schema) = json_output {
                format = Some(OutputFormat {
                    kind: "json_schema",
                    schema,
                });
            } else if !has_user_tools
                && !reasons
                && metadata.and_then(|model| model.tools) != Some(false)
            {
                // With no user tools, force a single tool whose `input_schema` is
                // the requested shape — the model must "call" it, yielding
                // schema-constrained JSON. A forced `tool_choice` is refused
                // while the model reasons, asked to or by default, and the
                // trick rides tool calling, so a reasoning model or one the
                // registry positively marks toolless takes the prompt path below.
                tools.push(WireTool {
                    name: STRUCTURED_TOOL_NAME.to_string(),
                    description: "Return the final answer as a structured JSON object.".to_string(),
                    input_schema: snout_core::schema::ToolInputSchema {
                        schema: normalize_schema(schema),
                        property_order: Vec::new(),
                    },
                    eager_input_streaming: None,
                    cache_control: None,
                });
                tool_choice = Some(ToolChoice {
                    kind: "tool",
                    name: STRUCTURED_TOOL_NAME.to_string(),
                });
            } else {
                // With user tools present (or thinking on) we cannot force the
                // structured tool — Anthropic forces at most one tool per turn,
                // which would suppress the user tools (`tool_choice: tool`
                // prefills a tool_use and emits no other tools). Instead instruct
                // the model to emit the schema-shaped JSON as its final answer
                // once it is done calling tools; the runtime parses that JSON.
                // This is the documented "auto + prompt" approach and is the path
                // the agent loop takes.
                append_system(&mut system, structured_instruction(schema));
            }
        }

        // Anthropic counts thinking + visible output both against `max_tokens`.
        // The caller's `max_tokens` is their OUTPUT budget, so add the thinking
        // room ON TOP of it — rather than overriding the caller's explicit cap
        // (which silently billed far more output than requested). Without
        // one, a reply may use the model's whole output limit; only a model
        // the model list gives no limit for gets the provider's default.
        let max_tokens = match (request.max_tokens, limit) {
            (Some(output), _) => output.saturating_add(thinking_room),
            (None, Some(limit)) => limit,
            (None, None) => default_max_tokens.saturating_add(thinking_room),
        };
        let effort = effort.filter(|effort| {
            !refused.effort
                && metadata
                    .and_then(|model| model.effort_levels.as_ref())
                    .is_none_or(|levels| levels.iter().any(|level| level == *effort))
        });
        let max_tokens = limit.map_or(max_tokens, |limit| max_tokens.min(limit));
        let output_config = (!callers_output_config && (effort.is_some() || format.is_some()))
            .then_some(OutputConfig { effort, format });

        Ok(Self {
            model: request.model.model().to_string(),
            max_tokens,
            system: system.map(SystemPrompt::new),
            messages,
            tools,
            tool_choice,
            thinking,
            output_config,
            stream: stream.then_some(true),
            extra: request.provider_options.clone(),
        })
    }
}

impl MessagesRequest {
    /// When a 400's `message` names a part of this request the model does not
    /// take, `refused` with that part added: the request to send instead.
    /// `None` when the message names nothing this request sent, or a part
    /// already refused, so a request is adapted at most once per part.
    pub(crate) fn adapt(&self, refused: Refused, message: &str) -> Option<Refused> {
        let message = message.to_ascii_lowercase();
        let thinking = self.thinking.as_ref();
        if !refused.adaptive
            && thinking.is_some_and(|thinking| thinking.kind == "adaptive")
            && message.contains("adaptive")
        {
            return Some(Refused {
                adaptive: true,
                ..refused
            });
        }
        if !refused.display
            && thinking.is_some_and(|thinking| thinking.display.is_some())
            && message.contains("display")
        {
            return Some(Refused {
                display: true,
                ..refused
            });
        }
        if !refused.effort
            && self
                .output_config
                .as_ref()
                .is_some_and(|config| config.effort.is_some())
            && message.contains("effort")
        {
            return Some(Refused {
                effort: true,
                ..refused
            });
        }
        None
    }

    /// Mark the request for Anthropic's prompt cache (at most 3 of the 4
    /// breakpoints a request may carry):
    ///
    /// - the last tool, so the tool definitions are read back even when the
    ///   system prompt differs;
    /// - the system prompt, which caches tools and system together;
    /// - the last block of the conversation, once it has an assistant turn:
    ///   the next step of a loop, or the next turn of a thread, extends this
    ///   prefix and reads it. A one-off request (no assistant turn yet) gets no
    ///   history marker, so it never pays the cache-write premium on a prompt
    ///   nothing reads again.
    ///
    /// A request whose `provider_options` set the top-level `cache_control`
    /// (Anthropic's automatic caching) gets no history marker: that field
    /// already places one on the last block.
    pub(crate) fn with_cache(mut self, caching: PromptCaching) -> Self {
        let Some(marker) = CacheControl::of(caching) else {
            return self;
        };
        if let Some(tool) = self.tools.last_mut() {
            tool.cache_control = Some(marker);
        }
        if let Some(system) = &mut self.system {
            system.cache_control = Some(marker);
        }
        let continuing = self.messages.iter().any(|m| m.role == "assistant");
        if continuing && !self.extra.contains_key("cache_control") {
            if self
                .thinking
                .as_ref()
                .is_some_and(|thinking| thinking.block_binding.is_some())
            {
                // Keep the serialized history byte-identical between turns, so a
                // request diff shows only real edits: the top-level marker caches
                // the same prefix without moving a block-level marker.
                self.extra
                    .insert("cache_control".into(), serde_json::json!(marker));
            } else {
                mark_last_block(&mut self.messages, marker);
            }
        }
        self
    }
}

/// Put `marker` on the last block that can carry one. A `thinking` block
/// cannot, so a trailing one is skipped.
fn mark_last_block(messages: &mut [WireMessage], marker: CacheControl) {
    let blocks = messages
        .iter_mut()
        .rev()
        .flat_map(|m| m.content.iter_mut().rev());
    for block in blocks {
        if !matches!(block.block, ContentBlock::Thinking { .. }) {
            block.cache_control = Some(marker);
            return;
        }
    }
}

/// A prompt-cache breakpoint: `{"type":"ephemeral"}`, with `"ttl":"1h"` for
/// the one-hour lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl: Option<&'static str>,
}

impl CacheControl {
    fn of(caching: PromptCaching) -> Option<Self> {
        let ttl = match caching {
            PromptCaching::Off => return None,
            PromptCaching::FiveMinutes => None,
            PromptCaching::OneHour => Some("1h"),
        };
        Some(Self {
            kind: "ephemeral",
            ttl,
        })
    }
}

/// The top-level `system` field: a plain string, or one text block when it
/// carries a cache breakpoint (only blocks can).
pub(crate) struct SystemPrompt {
    pub(crate) text: String,
    cache_control: Option<CacheControl>,
}

impl SystemPrompt {
    fn new(text: String) -> Self {
        Self {
            text,
            cache_control: None,
        }
    }
}

impl Serialize for SystemPrompt {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct TextBlock<'a> {
            #[serde(rename = "type")]
            kind: &'static str,
            text: &'a str,
            cache_control: CacheControl,
        }
        match self.cache_control {
            None => serializer.serialize_str(&self.text),
            Some(cache_control) => [TextBlock {
                kind: "text",
                text: &self.text,
                cache_control,
            }]
            .serialize(serializer),
        }
    }
}

fn append_system(system: &mut Option<String>, text: String) {
    if text.is_empty() {
        return;
    }
    *system = Some(match system.take() {
        Some(existing) => format!("{existing}\n{text}"),
        None => text,
    });
}

/// Map neutral messages to Anthropic messages, folding consecutive same-role
/// messages into one (the Messages API expects content blocks grouped per
/// turn — e.g. several tool results belong in one user message).
fn fold_messages(messages: &[Message], names: &ToolNameMap) -> Vec<WireMessage> {
    let mut folded: Vec<WireMessage> = Vec::new();
    for message in messages {
        let (role, blocks) = match message.role {
            Role::System => continue, // hoisted to top-level `system`
            Role::User => ("user", user_blocks(&message.content)),
            Role::Assistant => assistant_blocks(message, names),
            Role::Tool => ("user", tool_result_blocks(message)),
        };
        if blocks.is_empty() {
            continue;
        }
        let blocks = blocks.into_iter().map(WireBlock::from);
        match folded.last_mut() {
            Some(last) if last.role == role => last.content.extend(blocks),
            _ => folded.push(WireMessage {
                role,
                content: blocks.collect(),
            }),
        }
    }
    folded
}

fn text_block(content: &Content) -> Option<ContentBlock> {
    let text = content.as_text();
    (!text.is_empty()).then_some(ContentBlock::Text { text })
}

/// User content: the single joined text block when there is no media (the
/// common path, unchanged), else per-part text and media blocks in author order.
/// `GenerateRequest::ensure_media_support` (checked at request mapping)
/// guarantees every media part is an image or PDF with a source.
fn user_blocks(content: &Content) -> Vec<ContentBlock> {
    let has_media = content
        .parts
        .iter()
        .any(|part| matches!(part, ContentPart::Media(_)));
    if !has_media {
        return text_block(content).into_iter().collect();
    }
    let mut blocks = Vec::new();
    for part in &content.parts {
        match part {
            ContentPart::Text { text } if !text.is_empty() => {
                blocks.push(ContentBlock::Text { text: text.clone() })
            }
            ContentPart::Media(media) => {
                let source = match (&media.url, &media.data_base64) {
                    (Some(url), _) => MediaSource::Url { url: url.clone() },
                    (None, Some(data)) => MediaSource::Base64 {
                        media_type: media.media_type.clone(),
                        data: data.clone(),
                    },
                    // Rejected upstream by `ensure_media_support`.
                    (None, None) => continue,
                };
                blocks.push(if media.media_type == "application/pdf" {
                    ContentBlock::Document { source }
                } else {
                    ContentBlock::Image { source }
                });
            }
            // Parity with `Content::as_text()`: Json/Thinking parts never cross
            // the wire as user-visible content.
            _ => {}
        }
    }
    blocks
}

fn assistant_blocks(message: &Message, names: &ToolNameMap) -> (&'static str, Vec<ContentBlock>) {
    let mut blocks: Vec<ContentBlock> = Vec::new();
    // Replay any reasoning blocks first (W4) — Anthropic requires the original
    // `thinking` block, with its signature verbatim, to precede the final answer
    // on a turn that follows extended thinking, or the request 400s. A thinking
    // part with no signature can't be replayed, so it is dropped.
    for part in &message.content.parts {
        if let Some((thinking, Some(signature))) = part.as_thinking() {
            blocks.push(ContentBlock::Thinking {
                thinking: thinking.to_string(),
                signature: signature.to_string(),
            });
        }
    }
    blocks.extend(text_block(&message.content));
    for call in &message.tool_calls {
        blocks.push(ContentBlock::ToolUse {
            id: call.id.clone(),
            name: names.wire(&call.tool_id),
            input: call.args.clone(),
        });
    }
    ("assistant", blocks)
}

fn tool_result_blocks(message: &Message) -> Vec<ContentBlock> {
    match message.tool_call_id.clone() {
        Some(tool_use_id) => vec![ContentBlock::ToolResult {
            tool_use_id,
            content: message.content.as_text(),
        }],
        // A tool message without a `tool_call_id` can't form a valid
        // `tool_result` (which must reference a `tool_use_id`, or the Messages
        // API 400s). Rather than silently dropping the turn, surface its content
        // as plain user text so the model still sees the output. The agent loop
        // always sets the id; a missing one only occurs in a hand-built history.
        None => text_block(&message.content).into_iter().collect(),
    }
}

/// The system-prompt instruction used when structured output cannot be forced
/// via a tool (user tools are present). Mirrors the runtime's JSON-mode fallback
/// so the model emits a single schema-shaped JSON object as its final answer.
fn structured_instruction(schema: &serde_json::Value) -> String {
    format!(
        "After any tool use is complete, respond with a single JSON object that conforms to \
         this JSON Schema, and nothing else:\n{}",
        normalize_schema(schema)
    )
}

/// Anthropic's `input_schema` is plain JSON Schema; drop the `$schema` meta key
/// schemars emits (harmless but unnecessary on the wire).
fn normalize_schema(schema: &serde_json::Value) -> serde_json::Value {
    let mut schema = schema.clone();
    if let Some(map) = schema.as_object_mut() {
        map.remove("$schema");
    }
    schema
}

#[derive(Serialize)]
pub(crate) struct WireMessage {
    pub(crate) role: &'static str,
    pub(crate) content: Vec<WireBlock>,
}

/// A content block as sent, with its cache breakpoint when it has one.
#[derive(Serialize)]
pub(crate) struct WireBlock {
    #[serde(flatten)]
    pub(crate) block: ContentBlock,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cache_control: Option<CacheControl>,
}

impl From<ContentBlock> for WireBlock {
    fn from(block: ContentBlock) -> Self {
        Self {
            block,
            cache_control: None,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ContentBlock {
    Text {
        text: String,
    },
    /// An image attachment in a user message, referenced by URL or inlined as
    /// base64.
    Image {
        source: MediaSource,
    },
    Document {
        source: MediaSource,
    },
    /// A replayed reasoning block (W4): `thinking` text + the opaque `signature`
    /// the model returned, sent back verbatim so Anthropic can verify it.
    Thinking {
        thinking: String,
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
    },
}

/// A media block's source: `{"type":"url","url":..}` or
/// `{"type":"base64","media_type":..,"data":..}`.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum MediaSource {
    Base64 { media_type: String, data: String },
    Url { url: String },
}

#[derive(Serialize)]
pub(crate) struct ToolChoice {
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) name: String,
}

#[derive(Serialize)]
pub(crate) struct WireTool {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) input_schema: snout_core::schema::ToolInputSchema,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) eager_input_streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cache_control: Option<CacheControl>,
}

impl WireTool {
    fn from_descriptor(descriptor: &ToolDescriptor, names: &ToolNameMap) -> Self {
        let input_schema = descriptor
            .input
            .json_schema
            .clone()
            .map(|schema| normalize_schema(&schema))
            .unwrap_or_else(|| serde_json::json!({ "type": "object" }));
        Self {
            name: names.wire(&descriptor.id),
            description: descriptor.description.clone(),
            input_schema: snout_core::schema::ToolInputSchema {
                schema: input_schema,
                property_order: descriptor.input_property_order.clone(),
            },
            eager_input_streaming: descriptor.stream_input.then_some(true),
            cache_control: None,
        }
    }
}

// ---- non-streaming response -------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct MessagesResponse {
    #[serde(default)]
    pub(crate) input_transformations: serde_json::Value,
    #[serde(default)]
    pub(crate) content: Vec<ResponseBlock>,
    #[serde(default)]
    pub(crate) stop_reason: Option<String>,
    #[serde(default)]
    pub(crate) stop_details: Option<StopDetails>,
    #[serde(default)]
    pub(crate) usage: Option<WireUsage>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ResponseBlock {
    Text {
        text: String,
    },
    /// A reasoning block (W4). The `signature` is opaque and replayed verbatim on
    /// the next turn; an empty/absent one means the block can't be replayed.
    Thinking {
        #[serde(default)]
        thinking: String,
        #[serde(default)]
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        #[serde(default)]
        input: serde_json::Value,
    },
    /// Ignore block types we don't model (e.g. `redacted_thinking`).
    #[serde(other)]
    Other,
}

impl MessagesResponse {
    pub(crate) fn into_agenkit(self, names: &ToolNameMap) -> GenerateResponse {
        let mut text = String::new();
        let mut tool_calls = Vec::new();
        let mut structured: Option<serde_json::Value> = None;
        // Reasoning blocks (W4): kept server-side for replay/observability, and
        // skipped by `Content::as_text()` so they never reach user-visible text.
        let mut thinking_parts: Vec<ContentPart> = Vec::new();

        for block in self.content {
            match block {
                ResponseBlock::Text { text: fragment } => text.push_str(&fragment),
                ResponseBlock::Thinking {
                    thinking,
                    signature,
                } => {
                    let signature = (!signature.is_empty()).then_some(signature);
                    thinking_parts.push(ContentPart::thinking(thinking, signature));
                }
                ResponseBlock::ToolUse { id, name, input } => {
                    // A `tool_use` input is normally an object (`{}` for a no-arg
                    // tool), but normalize a missing/`null` input to `{}` — a
                    // struct-typed tool input deserializes from `{}`, never from
                    // `null` (which would fail with a cryptic "expected object").
                    let input = if input.is_null() {
                        serde_json::json!({})
                    } else {
                        input
                    };
                    if name == STRUCTURED_TOOL_NAME {
                        // The forced structured tool: its input IS the answer.
                        structured = Some(input);
                    } else {
                        tool_calls.push(ToolCall::new(id, names.resolve(&name), input));
                    }
                }
                ResponseBlock::Other => {}
            }
        }

        let mut response = match structured {
            Some(value) => GenerateResponse::structured(value),
            None => GenerateResponse::text(text),
        };
        // Reasoning precedes the answer: prepend thinking parts to the content so
        // a stored assistant turn replays them in order (server-side only).
        if !thinking_parts.is_empty() {
            thinking_parts.extend(std::mem::take(&mut response.content.parts));
            response.content = Content::from_parts(thinking_parts);
        }
        response.tool_calls = tool_calls;
        response.usage = self.usage.map(WireUsage::into_usage);
        response.finish_reason = finish_reason(self.stop_reason.as_deref());
        response
    }
}

#[derive(Deserialize)]
pub(crate) struct WireUsage {
    #[serde(default)]
    pub(crate) input_tokens: u64,
    #[serde(default)]
    pub(crate) output_tokens: u64,
    // Anthropic reports cache tokens separately; `input_tokens` is already the
    // uncached count, so no subtraction is needed.
    #[serde(default)]
    pub(crate) cache_read_input_tokens: u64,
    #[serde(default)]
    pub(crate) cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_creation: Option<CacheCreation>,
    #[serde(default)]
    server_tool_use: Option<ServerToolUsage>,
}

#[derive(Deserialize)]
struct CacheCreation {
    #[serde(default)]
    ephemeral_5m_input_tokens: u64,
    #[serde(default)]
    ephemeral_1h_input_tokens: u64,
}

#[derive(Deserialize)]
struct ServerToolUsage {
    #[serde(default)]
    web_search_requests: u64,
}

impl WireUsage {
    pub(crate) fn into_usage(self) -> Usage {
        let (five_minutes, one_hour) = self.cache_creation.map_or((0, 0), |cache| {
            (
                cache.ephemeral_5m_input_tokens,
                cache.ephemeral_1h_input_tokens,
            )
        });
        let mut usage = Usage::new(self.input_tokens, self.output_tokens).with_cache(
            self.cache_read_input_tokens,
            self.cache_creation_input_tokens
                .max(five_minutes.saturating_add(one_hour)),
        );
        usage.cache_write_1h_tokens = one_hour;
        usage.web_search_requests = self
            .server_tool_use
            .map_or(0, |tools| tools.web_search_requests);
        usage
    }
}

/// What Anthropic says about a refused response (`stop_reason: "refusal"`):
/// the safety classifier's category and its explanation.
#[derive(Clone, Default, Deserialize)]
pub(crate) struct StopDetails {
    #[serde(default)]
    pub(crate) category: Option<String>,
    #[serde(default)]
    pub(crate) explanation: Option<String>,
}

/// The error for a refused response. A safety classifier stopped the model
/// (the 5 generation, Fable and Mythos have them), so whatever came before is
/// not an answer, and an empty one would read as the model's.
pub(crate) fn refusal(details: Option<&StopDetails>) -> AgenkitError {
    let category = details.and_then(|d| d.category.as_deref());
    let explanation = details.and_then(|d| d.explanation.as_deref());
    AgenkitError::classified_provider(
        ProviderFailure::Refused,
        match (category, explanation) {
            (Some(c), Some(e)) => format!("the model refused the request ({c}): {e}"),
            (Some(c), None) => format!("the model refused the request ({c})"),
            (None, Some(e)) => format!("the model refused the request: {e}"),
            (None, None) => "the model refused the request".to_string(),
        },
    )
}

pub(crate) fn finish_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("max_tokens") => FinishReason::Length,
        Some("tool_use") => FinishReason::ToolCalls,
        _ => FinishReason::Stop,
    }
}

// ---- streaming events -------------------------------------------------------

/// The `delta` of a `message_delta` event: how the message stopped.
#[derive(Deserialize)]
pub(crate) struct MessageDeltaBody {
    #[serde(default)]
    pub(crate) stop_reason: Option<String>,
    #[serde(default)]
    pub(crate) stop_details: Option<StopDetails>,
}

/// One decoded Anthropic SSE event. The `data:` payload is self-describing via
/// its `type`, so the `event:` line is ignored.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum StreamEvent {
    MessageStart {
        message: StreamMessageStart,
    },
    ContentBlockStart {
        index: u32,
        content_block: StreamBlockStart,
    },
    ContentBlockDelta {
        index: u32,
        delta: StreamDelta,
    },
    ContentBlockStop {
        index: u32,
    },
    MessageDelta {
        #[serde(default)]
        usage: Option<WireUsage>,
        #[serde(default)]
        delta: Option<MessageDeltaBody>,
    },
    MessageStop,
    Error {
        error: StreamError,
    },
    /// `ping` and any future event types.
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(crate) struct StreamError {
    #[serde(rename = "type", default)]
    pub(crate) kind: String,
}

#[derive(Deserialize)]
pub(crate) struct StreamMessageStart {
    #[serde(default)]
    pub(crate) input_transformations: serde_json::Value,
    #[serde(default)]
    pub(crate) usage: Option<WireUsage>,
}

#[derive(Deserialize)]
pub(crate) struct StreamBlockStart {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
    pub(crate) input: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum StreamDelta {
    TextDelta {
        text: String,
    },
    InputJsonDelta {
        partial_json: String,
    },
    /// Incremental reasoning text (W4).
    ThinkingDelta {
        thinking: String,
    },
    /// The reasoning block's opaque signature, delivered once near its end (W4).
    SignatureDelta {
        signature: String,
    },
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;
    use snout_core::ModelRef;

    fn thinking_request(model: &str, level: ThinkingLevel) -> GenerateRequest {
        GenerateRequest {
            model: ModelRef::new(model),
            messages: vec![Message::new(Role::User, "think")],
            thinking: level,
            ..GenerateRequest::default()
        }
    }

    use snout_core::Content;

    fn to_value(request: &MessagesRequest) -> serde_json::Value {
        serde_json::to_value(request).unwrap()
    }

    // Tool-name sanitization + the collision-safe reverse map are tested in
    // `snout_core::tool_name`.

    #[test]
    fn hoists_system_field_and_system_messages() {
        let request = GenerateRequest {
            model: "anthropic/claude-opus-4-8".into(),
            system: Some("be brief".to_string()),
            messages: vec![
                Message::new(Role::System, "also be kind"),
                Message::new(Role::User, "hi"),
            ],
            ..GenerateRequest::default()
        };
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        assert_eq!(
            wire.system.as_ref().map(|s| s.text.as_str()),
            Some("be brief\nalso be kind")
        );
        // The system message is hoisted out, leaving only the user turn.
        let value = to_value(&wire);
        assert_eq!(value["messages"].as_array().unwrap().len(), 1);
        assert_eq!(value["messages"][0]["role"], "user");
        assert_eq!(value["max_tokens"], 4096);
    }

    #[test]
    fn toolless_model_gets_the_prompt_fallback_not_a_forced_tool() {
        // The forced structured-output tool rides tool calling; a model the
        // registry positively marks toolless (gpt-5-chat-latest resolves via the
        // model-portion fallback) gets the system-prompt fallback instead.
        let request = GenerateRequest {
            model: ModelRef::new("openai/gpt-5-chat-latest"),
            model_info: Some(std::sync::Arc::new(
                snout::server::ModelInfo {
                    tools: Some(false),
                    ..snout::server::ModelInfo::new("openai/gpt-5-chat-latest")
                }
                .into(),
            )),
            messages: vec![Message::new(Role::User, "summarize")],
            json_schema: Some(serde_json::json!({"type": "object", "properties": {}})),
            ..GenerateRequest::default()
        };
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        let value = to_value(&wire);
        assert!(value.get("tool_choice").is_none() || value["tool_choice"].is_null());
        assert!(
            value.get("tools").is_none() || value["tools"].as_array().is_none_or(Vec::is_empty)
        );
        assert!(
            wire.system
                .as_ref()
                .is_some_and(|s| s.text.contains("JSON Schema")),
            "schema instruction should ride the system prompt"
        );
    }

    #[test]
    fn user_images_become_image_blocks() {
        use snout_core::MediaPart;
        let request = GenerateRequest {
            model: "anthropic/claude-opus-4-8".into(),
            messages: vec![Message::new(
                Role::User,
                Content::from_parts(vec![
                    ContentPart::text("describe this"),
                    ContentPart::Media(MediaPart {
                        media_type: "image/png".to_string(),
                        url: None,
                        data_base64: Some("QUJD".to_string()),
                        name: None,
                    }),
                    ContentPart::Media(MediaPart {
                        media_type: "image/png".to_string(),
                        url: Some("https://example.com/cat.png".to_string()),
                        data_base64: None,
                        name: None,
                    }),
                ]),
            )],
            ..GenerateRequest::default()
        };
        let value = to_value(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap());
        let content = &value["messages"][0]["content"];
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "describe this");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["type"], "base64");
        assert_eq!(content[1]["source"]["media_type"], "image/png");
        assert_eq!(content[1]["source"]["data"], "QUJD");
        assert_eq!(content[2]["source"]["type"], "url");
        assert_eq!(content[2]["source"]["url"], "https://example.com/cat.png");
    }

    #[test]
    fn provider_options_flatten_into_the_request_body() {
        let mut request = GenerateRequest {
            model: "anthropic/claude-opus-4-8".into(),
            messages: vec![Message::new(Role::User, "hi")],
            ..GenerateRequest::default()
        };
        request.provider_options.insert(
            "metadata".to_string(),
            serde_json::json!({"user_id": "u-1"}),
        );
        let value = to_value(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap());
        assert_eq!(value["metadata"]["user_id"], "u-1");
        // Typed fields are unaffected.
        assert_eq!(value["max_tokens"], 4096);
    }

    #[test]
    fn forces_a_tool_for_structured_output_without_user_tools() {
        // A model without JSON outputs that reasons only when asked.
        let request = GenerateRequest {
            model: "anthropic/claude-opus-4-1".into(),
            messages: vec![Message::new(Role::User, "summarize")],
            json_schema: Some(serde_json::json!({"type": "object", "properties": {}})),
            ..GenerateRequest::default()
        };
        let value = to_value(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap());
        assert_eq!(value["tool_choice"]["type"], "tool");
        assert_eq!(value["tool_choice"]["name"], STRUCTURED_TOOL_NAME);
        assert_eq!(value["tools"][0]["name"], STRUCTURED_TOOL_NAME);
    }

    #[test]
    fn does_not_force_a_tool_when_user_tools_are_present() {
        let request = GenerateRequest {
            model: "anthropic/claude-opus-4-1".into(),
            messages: vec![Message::new(Role::User, "summarize")],
            tools: vec![ToolDescriptor::new("search", "Search")],
            json_schema: Some(serde_json::json!({"type": "object"})),
            ..GenerateRequest::default()
        };
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        let value = to_value(&wire);
        assert!(value.get("tool_choice").is_none() || value["tool_choice"].is_null());
        assert_eq!(value["tools"][0]["name"], "search");
        assert!(wire.system.as_ref().unwrap().text.contains("JSON Schema"));
    }

    fn structured_model(
        id: &ModelRef,
        always_thinks: bool,
    ) -> Option<std::sync::Arc<snout::server::Model>> {
        Some(std::sync::Arc::new(
            snout::server::ModelInfo {
                structured_output: Some(true),
                reasoning: Some(true),
                thinking_style: Some(snout::server::ThinkingStyle::Adaptive),
                thinking_can_disable: always_thinks.then_some(false),
                ..snout::server::ModelInfo::new(id.clone())
            }
            .into(),
        ))
    }

    #[test]
    fn json_outputs_carry_the_schema_beside_the_effort() {
        let mut request = thinking_request("anthropic/claude-opus-5-5", ThinkingLevel::High);
        request.model_info = structured_model(&request.model, true);
        request.json_schema = Some(serde_json::json!({
            "type": "object",
            "properties": {"rank": {"type": "integer", "format": "uint32", "minimum": 0.0}}
        }));
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        let value = to_value(&wire);
        assert_eq!(value["output_config"]["effort"], "high");
        assert_eq!(
            value["output_config"]["format"],
            serde_json::json!({
                "type": "json_schema",
                "schema": {
                    "type": "object",
                    "properties": {"rank": {"type": "integer"}},
                    "additionalProperties": false
                }
            })
        );
        // Neither older path rides along.
        assert!(value.get("tool_choice").is_none());
        assert!(value.get("tools").is_none());
        assert!(wire.system.is_none());
    }

    #[test]
    fn json_outputs_keep_the_user_tools() {
        let request = GenerateRequest {
            model: "anthropic/claude-opus-4-8".into(),
            model_info: structured_model(&"anthropic/claude-opus-4-8".into(), false),
            messages: vec![Message::new(Role::User, "find buyers")],
            tools: vec![ToolDescriptor::new("search", "Search")],
            json_schema: Some(serde_json::json!({"type": "object", "properties": {}})),
            ..GenerateRequest::default()
        };
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        let value = to_value(&wire);
        assert_eq!(value["tools"][0]["name"], "search");
        assert_eq!(value["tools"].as_array().unwrap().len(), 1);
        assert!(value.get("tool_choice").is_none());
        assert_eq!(value["output_config"]["format"]["type"], "json_schema");
        assert!(value["output_config"].get("effort").is_none());
        assert!(wire.system.is_none());
    }

    #[test]
    fn a_callers_output_config_keeps_the_older_structured_path() {
        let mut request = thinking_request("anthropic/claude-opus-4-8", ThinkingLevel::Off);
        request.model_info = structured_model(&request.model, false);
        request.json_schema = Some(serde_json::json!({"type": "object"}));
        request.provider_options.insert(
            "output_config".to_string(),
            serde_json::json!({"effort": "low"}),
        );
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        let body = serde_json::to_string(&wire).unwrap();
        assert_eq!(body.matches("\"output_config\"").count(), 1);
        let value = to_value(&wire);
        assert_eq!(value["output_config"], serde_json::json!({"effort": "low"}));
        assert_eq!(value["tool_choice"]["name"], STRUCTURED_TOOL_NAME);
    }

    #[test]
    fn json_outputs_follow_registry_capability() {
        for (id, support) in [
            ("anthropic/alias", Some(true)),
            ("anthropic/claude-opus-4-8", Some(false)),
            ("anthropic/unknown", None),
        ] {
            let request = GenerateRequest {
                model: id.into(),
                model_info: Some(std::sync::Arc::new(
                    snout::server::ModelInfo {
                        structured_output: support,
                        ..snout::server::ModelInfo::new(id)
                    }
                    .into(),
                )),
                json_schema: Some(serde_json::json!({"type": "object"})),
                ..GenerateRequest::default()
            };
            let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
            let body = to_value(&wire);
            assert_eq!(
                body["output_config"]["format"]["type"] == "json_schema",
                support == Some(true)
            );
        }
    }

    #[test]
    fn colliding_tool_ids_get_distinct_wire_names() {
        // Two ids that sanitize to the same wire name must stay distinct, or a
        // model tool call would dispatch to the wrong tool (#5).
        let request = GenerateRequest {
            model: "anthropic/claude-opus-4-8".into(),
            messages: vec![Message::new(Role::User, "hi")],
            tools: vec![
                ToolDescriptor::new("weather.lookup", "a"),
                ToolDescriptor::new("weather/lookup", "b"),
            ],
            ..GenerateRequest::default()
        };
        let value = to_value(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap());
        let names: Vec<&str> = value["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 2);
        assert_ne!(names[0], names[1], "colliding ids must get distinct names");
    }

    #[test]
    fn tool_message_without_id_becomes_user_text_not_dropped() {
        // A tool turn with no `tool_call_id` can't form a valid `tool_result`;
        // its content must still reach the model as user text, never be dropped
        // (which would leave a preceding tool_use unpaired → 400) (#6).
        let request = GenerateRequest {
            model: "anthropic/claude-opus-4-8".into(),
            messages: vec![Message {
                role: Role::Tool,
                content: Content::text("tool output"),
                tool_calls: vec![],
                tool_call_id: None,
            }],
            ..GenerateRequest::default()
        };
        let value = to_value(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap());
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "the turn must not be dropped");
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"][0]["type"], "text");
        assert_eq!(messages[0]["content"][0]["text"], "tool output");
    }

    #[test]
    fn folds_assistant_tool_use_and_tool_result_turns() {
        let request = GenerateRequest {
            model: "anthropic/claude-opus-4-8".into(),
            messages: vec![
                Message::new(Role::User, "weather?"),
                Message {
                    role: Role::Assistant,
                    content: Content::text(""),
                    tool_calls: vec![ToolCall::new(
                        "toolu_1",
                        "get_weather",
                        serde_json::json!({"city": "Paris"}),
                    )],
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: Content::text("sunny"),
                    tool_calls: vec![],
                    tool_call_id: Some("toolu_1".to_string()),
                },
            ],
            ..GenerateRequest::default()
        };
        let value = to_value(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap());
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"][0]["type"], "tool_use");
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "toolu_1");
    }

    #[test]
    fn response_maps_text_tool_and_structured() {
        let names = ToolNameMap::from_descriptors(&[ToolDescriptor::new("weather.lookup", "w")]);
        // A real tool call: sanitized name maps back to the original id.
        let resp: MessagesResponse = serde_json::from_value(serde_json::json!({
            "content": [{"type": "tool_use", "id": "toolu_1", "name": "weather_lookup", "input": {"city": "Paris"}}],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 5, "output_tokens": 3}
        }))
        .unwrap();
        let mapped = resp.into_agenkit(&names);
        assert_eq!(mapped.tool_calls.len(), 1);
        assert_eq!(mapped.tool_calls[0].tool_id, "weather.lookup");

        // The forced structured tool surfaces as a structured value, not a call.
        let resp: MessagesResponse = serde_json::from_value(serde_json::json!({
            "content": [{"type": "tool_use", "id": "toolu_2", "name": STRUCTURED_TOOL_NAME, "input": {"title": "X"}}],
            "stop_reason": "tool_use"
        }))
        .unwrap();
        let mapped = resp.into_agenkit(&ToolNameMap::default());
        assert!(mapped.tool_calls.is_empty());
        assert_eq!(
            mapped.structured_value(),
            Some(&serde_json::json!({"title": "X"}))
        );
    }

    #[test]
    fn an_adaptive_model_gets_adaptive_thinking_and_an_effort() {
        let value = to_value(
            &MessagesRequest::from_agenkit(
                &thinking_request("anthropic/claude-opus-4-8", ThinkingLevel::High),
                false,
                4096,
            )
            .unwrap(),
        );
        assert_eq!(
            value["thinking"],
            serde_json::json!({"type": "adaptive", "display": "summarized"})
        );
        assert_eq!(
            value["output_config"],
            serde_json::json!({"effort": "high"})
        );
        // No output limit is listed, so High's room is a quarter of the
        // 4,096-token default.
        assert_eq!(value["max_tokens"], 4096 + 1_024);

        // A model found to refuse `display` is asked without it.
        let request = thinking_request("anthropic/claude-sonnet-4-6", ThinkingLevel::Minimal);
        let refused = Refused {
            display: true,
            ..Refused::default()
        };
        let value = to_value(
            &MessagesRequest::from_agenkit_with_binding(&request, false, 4096, None, refused)
                .unwrap(),
        );
        assert_eq!(value["thinking"], serde_json::json!({"type": "adaptive"}));
        assert_eq!(value["output_config"]["effort"], "low");
    }

    #[test]
    fn a_refusal_names_the_part_to_leave_out_once() {
        let request = thinking_request("anthropic/claude-opus-4-5", ThinkingLevel::High);
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        // Unknown to the model list: asked adaptively first.
        assert_eq!(wire.thinking.as_ref().unwrap().kind, "adaptive");
        let refused = wire
            .adapt(
                Refused::default(),
                "thinking.type: Input tag 'adaptive' does not match the expected tags",
            )
            .unwrap();
        assert!(refused.adaptive);
        let wire = MessagesRequest::from_agenkit_with_binding(&request, false, 4096, None, refused)
            .unwrap();
        let value = to_value(&wire);
        assert_eq!(value["thinking"]["type"], "enabled");
        assert_eq!(value["thinking"]["budget_tokens"], 1_024);
        // The same refusal again changes nothing: the error stands.
        assert_eq!(
            wire.adapt(refused, "adaptive thinking is not supported"),
            None
        );
        // A refusal of something the request did not send is not adapted.
        assert_eq!(wire.adapt(refused, "effort is not supported"), None);
        assert_eq!(wire.adapt(refused, "messages: roles must alternate"), None);

        let effort = thinking_request("anthropic/claude-sonnet-4-5", ThinkingLevel::High);
        let wire = MessagesRequest::from_agenkit(&effort, false, 4096).unwrap();
        let refused = wire
            .adapt(
                Refused::default(),
                "output_config.effort: Extra inputs are not permitted",
            )
            .unwrap();
        assert!(refused.effort && !refused.adaptive);
        let value = to_value(
            &MessagesRequest::from_agenkit_with_binding(&effort, false, 4096, None, refused)
                .unwrap(),
        );
        assert!(value.get("output_config").is_none());
    }

    #[test]
    fn a_model_that_always_reasons_gets_room_and_no_forced_tool() {
        // Off cannot turn its reasoning off: nothing is sent for it, the answer
        // gets room beside it, and structured output uses JSON outputs.
        let mut request = thinking_request("anthropic/claude-opus-5", ThinkingLevel::Off);
        request.model_info = structured_model(&request.model, true);
        request.json_schema = Some(serde_json::json!({"type": "object"}));
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        let value = to_value(&wire);
        assert!(value.get("thinking").is_none());
        assert!(value["output_config"].get("effort").is_none());
        assert_eq!(value["output_config"]["format"]["type"], "json_schema");
        // Medium's room, an eighth of the default, raised to the API minimum.
        assert_eq!(value["max_tokens"], 4096 + 1_024);
        assert!(value.get("tool_choice").is_none());

        // A schema JSON outputs can't express (a map) takes the prompt path,
        // since a forced tool is refused while the model reasons.
        request.json_schema = Some(serde_json::json!({
            "type": "object",
            "additionalProperties": {"type": "string"}
        }));
        let wire = MessagesRequest::from_agenkit(&request, false, 4096).unwrap();
        let value = to_value(&wire);
        assert!(value.get("output_config").is_none());
        assert!(value.get("tool_choice").is_none());
        assert!(wire.system.as_ref().unwrap().text.contains("JSON Schema"));

        // A model without JSON outputs that reasons only when asked keeps the
        // forced tool.
        let mut request = thinking_request("anthropic/claude-opus-4-1", ThinkingLevel::Off);
        request.json_schema = Some(serde_json::json!({"type": "object"}));
        let value = to_value(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap());
        assert_eq!(value["tool_choice"]["name"], STRUCTURED_TOOL_NAME);
        assert_eq!(value["max_tokens"], 4096);
    }

    #[test]
    fn a_callers_output_config_is_left_to_them() {
        let mut request = thinking_request("anthropic/claude-opus-4-8", ThinkingLevel::Medium);
        request.provider_options.insert(
            "output_config".to_string(),
            serde_json::json!({"effort": "xhigh"}),
        );
        let value = to_value(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap());
        // Only the caller's object reaches the wire, not a second key.
        let body =
            serde_json::to_string(&MessagesRequest::from_agenkit(&request, false, 4096).unwrap())
                .unwrap();
        assert_eq!(body.matches("\"output_config\"").count(), 1);
        assert_eq!(value["output_config"]["effort"], "xhigh");
        assert_eq!(value["thinking"]["type"], "adaptive");
    }

    /// A conversation in its second step: a prompt, the model's reasoning and
    /// tool call, and the tool's result.
    fn second_step() -> GenerateRequest {
        GenerateRequest {
            model: "anthropic/claude-opus-4-8".into(),
            system: Some("you edit code".to_string()),
            tools: vec![
                ToolDescriptor::new("fs.read", "Read a file"),
                ToolDescriptor::new("fs.write", "Write a file"),
            ],
            messages: vec![
                Message::new(Role::User, "fix the bug"),
                Message {
                    role: Role::Assistant,
                    content: Content::from_parts(vec![ContentPart::thinking(
                        "look first",
                        Some("sig".to_string()),
                    )]),
                    tool_calls: vec![ToolCall::new(
                        "toolu_1",
                        "fs.read",
                        serde_json::json!({"path": "a.rs"}),
                    )],
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: Content::text("fn main() {}"),
                    tool_calls: vec![],
                    tool_call_id: Some("toolu_1".to_string()),
                },
            ],
            ..GenerateRequest::default()
        }
    }

    fn cached(request: &GenerateRequest, caching: PromptCaching) -> serde_json::Value {
        to_value(
            &MessagesRequest::from_agenkit(request, false, 4096)
                .unwrap()
                .with_cache(caching),
        )
    }

    /// Every `cache_control` in a request body, by JSON pointer.
    fn markers(value: &serde_json::Value) -> Vec<(String, serde_json::Value)> {
        fn walk(v: &serde_json::Value, at: String, out: &mut Vec<(String, serde_json::Value)>) {
            match v {
                serde_json::Value::Object(map) => {
                    for (k, x) in map {
                        if k == "cache_control" {
                            out.push((at.clone(), x.clone()));
                        } else {
                            walk(x, format!("{at}/{k}"), out);
                        }
                    }
                }
                serde_json::Value::Array(items) => {
                    for (i, x) in items.iter().enumerate() {
                        walk(x, format!("{at}/{i}"), out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(value, String::new(), &mut out);
        out
    }

    #[test]
    fn caching_marks_the_tools_the_system_and_the_conversation() {
        let value = cached(&second_step(), PromptCaching::FiveMinutes);
        let ephemeral = serde_json::json!({"type": "ephemeral"});
        assert_eq!(
            markers(&value),
            vec![
                ("/messages/2/content/0".to_string(), ephemeral.clone()),
                ("/system/0".to_string(), ephemeral.clone()),
                ("/tools/1".to_string(), ephemeral),
            ]
        );
        // The system prompt becomes one text block, the only form that can
        // carry a marker; the marked tool_result keeps its own fields.
        assert_eq!(value["system"][0]["type"], "text");
        assert_eq!(value["system"][0]["text"], "you edit code");
        let result = &value["messages"][2]["content"][0];
        assert_eq!(result["type"], "tool_result");
        assert_eq!(result["tool_use_id"], "toolu_1");
    }

    #[test]
    fn caching_skips_a_trailing_thinking_block() {
        let mut request = second_step();
        request.messages.truncate(1);
        request.messages.push(Message {
            role: Role::Assistant,
            content: Content::from_parts(vec![
                ContentPart::text("done"),
                ContentPart::thinking("checked", Some("sig".to_string())),
            ]),
            tool_calls: vec![],
            tool_call_id: None,
        });
        let value = cached(&request, PromptCaching::FiveMinutes);
        // Thinking replays before text, so the text block is last and marked.
        let content = value["messages"][1]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "thinking");
        assert!(content[0].get("cache_control").is_none());
        assert_eq!(content[1]["cache_control"]["type"], "ephemeral");

        let mut thinking_only = second_step();
        thinking_only.messages[1].tool_calls.clear();
        thinking_only.messages.truncate(2);
        let value = cached(&thinking_only, PromptCaching::FiveMinutes);
        assert!(
            value["messages"][1]["content"][0]
                .get("cache_control")
                .is_none()
        );
        assert_eq!(
            value["messages"][0]["content"][0]["cache_control"]["type"], "ephemeral",
            "the marker walks back past the thinking block"
        );
    }

    #[test]
    fn a_one_off_request_marks_no_history() {
        let mut request = second_step();
        request.messages.truncate(1);
        let value = cached(&request, PromptCaching::FiveMinutes);
        let at: Vec<String> = markers(&value).into_iter().map(|(at, _)| at).collect();
        assert_eq!(at, ["/system/0", "/tools/1"]);
    }

    #[test]
    fn caching_off_leaves_the_request_as_it_was() {
        let value = cached(&second_step(), PromptCaching::Off);
        assert!(markers(&value).is_empty());
        assert_eq!(value["system"], "you edit code");
    }

    #[test]
    fn one_hour_caching_sets_the_ttl_on_every_marker() {
        let value = cached(&second_step(), PromptCaching::OneHour);
        let found = markers(&value);
        assert_eq!(found.len(), 3);
        for (_, marker) in found {
            assert_eq!(
                marker,
                serde_json::json!({"type": "ephemeral", "ttl": "1h"})
            );
        }
    }

    #[test]
    fn automatic_caching_in_provider_options_takes_the_history() {
        let mut request = second_step();
        request.provider_options.insert(
            "cache_control".to_string(),
            serde_json::json!({"type": "ephemeral"}),
        );
        let value = cached(&request, PromptCaching::FiveMinutes);
        let at: Vec<String> = markers(&value).into_iter().map(|(at, _)| at).collect();
        // The top-level field is the caller's; the provider adds only system
        // and tools, so the request stays within four breakpoints.
        assert_eq!(at, ["", "/system/0", "/tools/1"]);
    }

    #[test]
    fn wire_usage_parses_cache_tokens() {
        // Anthropic reports cache tokens separately; input_tokens is already uncached.
        let u: super::WireUsage = serde_json::from_str(
            r#"{"input_tokens":40,"output_tokens":12,"cache_read_input_tokens":100,"cache_creation_input_tokens":7}"#,
        )
        .unwrap();
        let usage = u.into_usage();
        assert_eq!(usage.input_tokens, 40);
        assert_eq!(usage.output_tokens, 12);
        assert_eq!(usage.cache_read_tokens, 100);
        assert_eq!(usage.cache_creation_tokens, 7);
        // Missing cache fields default to 0.
        let plain: super::WireUsage =
            serde_json::from_str(r#"{"input_tokens":5,"output_tokens":6}"#).unwrap();
        let usage = plain.into_usage();
        assert_eq!(
            (usage.cache_read_tokens, usage.cache_creation_tokens),
            (0, 0)
        );
    }
}
