//! OpenAI Chat Completions wire types and the mapping to/from Agenkit's
//! neutral request/response.

use serde::{Deserialize, Serialize};
use snout::server::{FinishReason, GenerateRequest, GenerateResponse};
use snout_core::{
    AgenkitError, AgenkitResult, Content, ContentPart, Message, ProviderFailure, Role,
    ThinkingLevel, ToolCall, ToolNameMap, Usage,
};

use crate::{MaxTokensParam, ThinkingParam};

pub(crate) fn thought_signature(extra_content: &serde_json::Value) -> Option<&str> {
    extra_content
        .get("google")?
        .get("thought_signature")?
        .as_str()
        .filter(|signature| !signature.is_empty())
}

pub(crate) fn with_tool_signature(
    call: ToolCall,
    scope: Option<&str>,
    signature: Option<String>,
) -> ToolCall {
    match (scope, signature) {
        (Some(scope), Some(signature)) => call.with_replay_token(scope, signature),
        _ => call,
    }
}

/// A tool call from the model's arguments. Arguments that are not valid JSON
/// make a malformed call the loop answers with an error, so one bad call does
/// not end the turn. The parser's message names a position, never the text.
pub(crate) fn tool_call(id: String, tool_id: String, arguments: &str) -> ToolCall {
    if arguments.trim().is_empty() {
        return ToolCall::new(id, tool_id, serde_json::json!({}));
    }
    match serde_json::from_str(arguments) {
        Ok(args) => ToolCall::new(id, tool_id, args),
        Err(error) => ToolCall::malformed(id, tool_id, error.to_string()),
    }
}

/// Map a [`ThinkingLevel`] to OpenAI's `reasoning_effort`. `Off` requests none.
fn reasoning_effort(level: ThinkingLevel) -> Option<&'static str> {
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Minimal => Some("minimal"),
        ThinkingLevel::Low => Some("low"),
        ThinkingLevel::Medium => Some("medium"),
        ThinkingLevel::High => Some("high"),
        ThinkingLevel::ExtraHigh => Some("xhigh"),
        ThinkingLevel::Max => Some("max"),
    }
}

fn reasoning_budget(effort: &str) -> u32 {
    match effort {
        "high" | "xhigh" | "max" => 24_576,
        "medium" => 8_192,
        _ => 1_024,
    }
}

// Tool-name sanitization and the collision-safe reverse map live in
// `snout_core::tool_name` (shared with the Anthropic provider).

// ---- request ----------------------------------------------------------------

#[derive(Serialize)]
pub(crate) struct ChatRequest {
    pub(crate) model: String,
    pub(crate) messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tools: Vec<WireTool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) response_format: Option<ResponseFormat>,
    /// Legacy output-token cap, accepted by most compatible gateways.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_tokens: Option<u32>,
    /// Output-token cap required by OpenAI's o-series / gpt-5-class models
    /// (which reject `max_tokens`). Exactly one of the two is ever set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stream_options: Option<StreamOptions>,
    /// Reasoning budget for o-series / reasoning models (roadmap W4); omitted
    /// unless requested for a reasoning-capable model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reasoning_effort: Option<&'static str>,
    /// DashScope's thinking toggle (Qwen3 family), sent instead of
    /// `reasoning_effort` under [`ThinkingParam::EnableThinking`]: `true` for
    /// any requested level on a reasoning-capable model. `Off` omits the field
    /// (the endpoint's default stands; an explicit `false` rides
    /// `provider_options`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) enable_thinking: Option<bool>,
    /// Provider-specific extra body fields
    /// (`GenerateRequest::provider_options`), flattened verbatim into the top
    /// level of the request — e.g. DashScope's `enable_search`. Serialized
    /// after the typed fields, so a duplicated key reaches the provider twice
    /// (most JSON parsers keep the later one).
    #[serde(flatten)]
    pub(crate) extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize)]
pub(crate) struct StreamOptions {
    pub(crate) include_usage: bool,
}

impl ChatRequest {
    /// Map a neutral request. `stream` toggles SSE; `strict_schema` selects
    /// native `json_schema` structured output (vs `json_object`);
    /// `max_tokens_param` selects which output-token field to send;
    /// `thinking_param` selects which reasoning field a thinking level maps to.
    ///
    /// Errors (config) when the request carries media this wire cannot deliver
    /// — see [`GenerateRequest::ensure_media_support`] — instead of silently
    /// dropping an attachment.
    pub(crate) fn from_agenkit(
        request: &GenerateRequest,
        stream: bool,
        strict_schema: bool,
        max_tokens_param: MaxTokensParam,
        thinking_param: ThinkingParam,
        tool_replay_scope: Option<&str>,
    ) -> AgenkitResult<Self> {
        request.ensure_media_support()?;
        request.ensure_tool_support()?;
        // A model the registry positively marks structured_output: false can't
        // take native strict json_schema — demote to the json_object fallback
        // (still valid JSON; the runtime validates the shape).
        let metadata = request.model_info.as_deref();
        let strict_schema =
            strict_schema && metadata.and_then(|model| model.structured_output) != Some(false);
        let has_tools = !request.tools.is_empty();
        // Collision-safe tool-name map for this request's tools, used for both
        // the tool defs and any replayed assistant tool calls in history.
        let names = ToolNameMap::from_descriptors(&request.tools);
        // Whether the request will get native strict `json_schema` enforcement
        // (vs the `json_object` fallback, which guarantees valid JSON but NOT the
        // schema shape) — mirrors the decision in `response_format`.
        let use_strict = request
            .json_schema
            .as_ref()
            .is_some_and(|schema| strict_schema && !has_tools && strict_form(schema).is_some());

        let mut messages = Vec::new();
        let mut system = request.system.clone();
        // `json_object` mode requires the word "json" in the conversation, so fold
        // a structured instruction into the system turn. Under native strict mode
        // the shape is enforced by the API; otherwise (the `json_object` fallback,
        // which the agent loop always hits since it sends tools) the model gets
        // validity but no shape — so convey the full schema, or it guesses field
        // names and the runtime's `from_value::<T>` fails.
        if let Some(schema) = &request.json_schema {
            let note = if use_strict {
                "Respond with a single valid JSON object.".to_string()
            } else {
                format!(
                    "Respond with a single JSON object that conforms to this JSON Schema, \
                     and nothing else:\n{schema}"
                )
            };
            system = Some(match system {
                Some(existing) => format!("{existing}\n{note}"),
                None => note,
            });
        }
        if let Some(system) = system {
            messages.push(WireMessage::text("system", system));
        }
        messages.extend(
            request
                .messages
                .iter()
                .map(|message| WireMessage::from_message(message, &names, tool_replay_scope)),
        );
        // o-series / gpt-5-class models reject `max_tokens`; compatible gateways
        // reject `max_completion_tokens`. Send exactly the one the endpoint wants.
        let (max_tokens, max_completion_tokens) = match max_tokens_param {
            MaxTokensParam::MaxTokens => (request.max_tokens, None),
            MaxTokensParam::MaxCompletionTokens => (None, request.max_tokens),
        };
        // Reasoning (W4): only for reasoning-capable models — `Off` and
        // unknown/non-reasoning models send nothing. The endpoint dialect and
        // capabilities decide whether to send a level or a thinking toggle.
        let levels = metadata.and_then(|model| model.effort_levels.as_ref());
        let wants_reasoning = metadata.is_some_and(|model| {
            model.reasoning.unwrap_or_else(|| {
                model.thinking_style.is_some() || levels.is_some_and(|levels| !levels.is_empty())
            })
        }) && request.thinking != ThinkingLevel::Off;
        let effort = reasoning_effort(request.thinking).filter(|effort| {
            wants_reasoning
                && levels.is_none_or(|levels| levels.iter().any(|level| level == *effort))
        });
        let (mut reasoning_effort, enable_thinking) = match thinking_param {
            ThinkingParam::ReasoningEffort => (effort, None),
            ThinkingParam::EnableThinking if levels.is_some() && effort.is_some() => (effort, None),
            ThinkingParam::EnableThinking => (None, wants_reasoning.then_some(true)),
        };
        let budget_style = metadata.and_then(|model| model.thinking_style)
            == Some(snout::server::ThinkingStyle::Budget);
        let mut extra = request.provider_options.clone();
        if tool_replay_scope.is_some()
            && let Some(config) = extra
                .get_mut("extra_body")
                .and_then(|body| body.pointer_mut("/google/thinking_config"))
                .and_then(serde_json::Value::as_object_mut)
            && let Some(effort) = reasoning_effort.take()
            && !config.contains_key("thinking_level")
            && !config.contains_key("thinking_budget")
        {
            // Gemini accepts either reasoning_effort or a custom thinking_config.
            if budget_style {
                // Gemini documents these Chat Completions effort equivalents.
                let budget = reasoning_budget(effort);
                config.insert("thinking_budget".into(), budget.into());
            } else {
                config.insert("thinking_level".into(), effort.into());
            }
        }
        if request.model.provider() == Some("openrouter")
            && budget_style
            && let Some(effort) = reasoning_effort.take()
        {
            extra
                .entry("reasoning")
                .or_insert_with(|| serde_json::json!({"max_tokens": reasoning_budget(effort)}));
        }
        // OpenRouter documents its advanced levels in the unified reasoning object.
        if request.model.provider() == Some("openrouter")
            && matches!(
                request.thinking,
                ThinkingLevel::ExtraHigh | ThinkingLevel::Max
            )
            && let Some(effort) = reasoning_effort.take()
        {
            extra
                .entry("reasoning")
                .or_insert_with(|| serde_json::json!({"effort": effort}));
        }
        Ok(Self {
            model: request.model.model().to_string(),
            messages,
            tools: request
                .tools
                .iter()
                .map(|tool| WireTool::from_descriptor(tool, &names))
                .collect(),
            response_format: response_format(
                request.json_schema.as_ref(),
                strict_schema,
                has_tools,
            ),
            max_tokens,
            max_completion_tokens,
            stream: stream.then_some(true),
            stream_options: stream.then_some(StreamOptions {
                include_usage: true,
            }),
            reasoning_effort,
            enable_thinking,
            extra,
        })
    }
}

fn response_format(
    schema: Option<&serde_json::Value>,
    strict_schema: bool,
    has_tools: bool,
) -> Option<ResponseFormat> {
    let schema = schema?;
    // Native strict `json_schema` only when asked, the schema is one OpenAI's
    // strict subset can express, AND no tools are offered — strict structured
    // output forces the model to emit the schema, which suppresses tool calls
    // (the agent loop sends both). In every other case fall back to JSON-object
    // mode (the model still returns a JSON object; the runtime validates it).
    if strict_schema
        && !has_tools
        && let Some(strict) = strict_form(schema)
    {
        Some(ResponseFormat::JsonSchema {
            json_schema: JsonSchemaSpec {
                name: "agenkit_output".to_string(),
                strict: true,
                schema: strict,
            },
        })
    } else {
        Some(ResponseFormat::JsonObject)
    }
}

/// The schema as strict mode receives it, or `None` when OpenAI's strict subset
/// can't express it.
fn strict_form(schema: &serde_json::Value) -> Option<serde_json::Value> {
    let mut strict = schema.clone();
    inline_described_refs(&mut strict);
    if !is_strict_compatible(&strict) {
        return None;
    }
    make_strict(&mut strict);
    Some(strict)
}

/// Strict mode takes a `$ref` only on its own. schemars 1 puts a field's doc
/// comment beside the reference (`{"$ref": ..., "description": ...}`), so such
/// a node gets the definition copied in and keeps its own keys, as OpenAI's own
/// SDK does. A type that reaches itself this way keeps the bare reference at
/// the repeat and loses the keys beside it there, so the copying ends.
fn inline_described_refs(schema: &mut serde_json::Value) {
    let defs = match schema.get("$defs") {
        Some(serde_json::Value::Object(defs)) => defs.clone(),
        _ => serde_json::Map::new(),
    };
    inline_refs_in(schema, &defs, &mut Vec::new());
}

fn inline_refs_in(
    node: &mut serde_json::Value,
    defs: &serde_json::Map<String, serde_json::Value>,
    inlining: &mut Vec<String>,
) {
    match node {
        serde_json::Value::Object(map) => {
            let reference = map
                .get("$ref")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            if let Some(reference) = reference
                && map.len() > 1
            {
                let name = reference.strip_prefix("#/$defs/").unwrap_or_default();
                match defs.get(name) {
                    Some(serde_json::Value::Object(def))
                        if !inlining.iter().any(|open| open == name) =>
                    {
                        map.remove("$ref");
                        for (key, value) in def {
                            map.entry(key.clone()).or_insert_with(|| value.clone());
                        }
                        inlining.push(name.to_owned());
                        for value in map.values_mut() {
                            inline_refs_in(value, defs, inlining);
                        }
                        inlining.pop();
                    }
                    _ => map.retain(|key, _| key == "$ref"),
                }
                return;
            }
            for value in map.values_mut() {
                inline_refs_in(value, defs, inlining);
            }
        }
        serde_json::Value::Array(items) => {
            for value in items {
                inline_refs_in(value, defs, inlining);
            }
        }
        _ => {}
    }
}

/// Whether a derived schema is one OpenAI strict `json_schema` mode can express:
/// a concrete root object (not a bare `$ref`/marker) with no
/// strict-incompatible construct anywhere. Anything else degrades to
/// `json_object`.
fn is_strict_compatible(schema: &serde_json::Value) -> bool {
    schema.get("properties").is_some() && !contains_strict_incompatible(schema)
}

/// True if any node carries a construct OpenAI strict mode rejects with a hard
/// 400: a schema-valued `additionalProperties` (an open map like
/// `HashMap<String, T>`), an `allOf`/`oneOf` combinator (strict supports only
/// `anyOf`), or a draft-07 `definitions` block (strict expects `$defs`).
/// schemars derives a data-carrying enum as `oneOf`, and older schemas wrap a
/// documented reference in `allOf`, so these degrade to `json_object` instead
/// of failing the request at the provider.
fn contains_strict_incompatible(schema: &serde_json::Value) -> bool {
    match schema {
        serde_json::Value::Object(map) => {
            matches!(map.get("additionalProperties"), Some(v) if v.is_object())
                || map.contains_key("allOf")
                || map.contains_key("oneOf")
                || map.contains_key("definitions")
                || map.values().any(contains_strict_incompatible)
        }
        serde_json::Value::Array(items) => items.iter().any(contains_strict_incompatible),
        _ => false,
    }
}

/// Best-effort transform of a derived JSON Schema into OpenAI's strict subset:
/// every object gets `additionalProperties: false` and *all* properties listed
/// in `required` (strict mode requires this) — but a property that `schemars`
/// left optional (an `Option<T>` field, absent from the original `required`) is
/// made nullable so it can still be omitted in spirit. `$schema`/`format` (which
/// strict mode rejects) are dropped. Applied recursively through `properties`,
/// `$defs`, `items`, and `anyOf`/`allOf`/`oneOf`.
pub(crate) fn make_strict(schema: &mut serde_json::Value) {
    let serde_json::Value::Object(map) = schema else {
        return;
    };
    map.remove("$schema");
    map.remove("format");

    if map.get("properties").map(|p| p.is_object()) == Some(true) {
        // Capture which keys were optional before we overwrite `required`.
        let originally_required: std::collections::HashSet<String> = map
            .get("required")
            .and_then(|r| r.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        let Some(serde_json::Value::Object(properties)) = map.get_mut("properties") else {
            unreachable!("checked is_object above");
        };
        let keys: Vec<serde_json::Value> = properties
            .keys()
            .cloned()
            .map(serde_json::Value::String)
            .collect();
        for (key, value) in properties.iter_mut() {
            make_strict(value);
            if !originally_required.contains(key) {
                make_nullable(value);
            }
        }
        map.insert(
            "additionalProperties".to_string(),
            serde_json::Value::Bool(false),
        );
        map.insert("required".to_string(), serde_json::Value::Array(keys));
    }
    for defs_key in ["$defs", "definitions"] {
        if let Some(serde_json::Value::Object(defs)) = map.get_mut(defs_key) {
            for value in defs.values_mut() {
                make_strict(value);
            }
        }
    }
    if let Some(items) = map.get_mut("items") {
        make_strict(items);
    }
    for combinator in ["anyOf", "allOf", "oneOf"] {
        if let Some(serde_json::Value::Array(variants)) = map.get_mut(combinator) {
            for value in variants.iter_mut() {
                make_strict(value);
            }
        }
    }
}

/// Allow `null` for an (originally-optional) property's type, so a strict schema
/// that lists it as `required` still lets the model omit it by emitting `null`.
fn make_nullable(schema: &mut serde_json::Value) {
    let serde_json::Value::Object(map) = schema else {
        return;
    };
    match map.get_mut("type") {
        Some(serde_json::Value::String(ty)) => {
            if ty != "null" {
                let ty = ty.clone();
                map.insert(
                    "type".to_string(),
                    serde_json::Value::Array(vec![
                        serde_json::Value::String(ty),
                        serde_json::Value::String("null".to_string()),
                    ]),
                );
            }
        }
        Some(serde_json::Value::Array(types)) => {
            if !types.iter().any(|v| v == "null") {
                types.push(serde_json::Value::String("null".to_string()));
            }
        }
        // No scalar `type` (e.g. a `$ref` or `anyOf` optional): leave as-is —
        // adding null would require rewriting the combinator; the field is still
        // `required`, which is the strict-mode default.
        _ => {}
    }
}

#[derive(Serialize)]
pub(crate) struct WireMessage {
    pub(crate) role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) content: Option<WireContent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tool_calls: Vec<WireToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_call_id: Option<String>,
}

/// A message body: the plain string shape for text-only content (what every
/// gateway accepts), or the content-parts array when media rides along.
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum WireContent {
    Text(String),
    Parts(Vec<WireContentPart>),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum WireContentPart {
    Text { text: String },
    ImageUrl { image_url: WireImageUrl },
}

#[derive(Serialize)]
pub(crate) struct WireImageUrl {
    pub(crate) url: String,
}

/// Map neutral content to the wire body. Text-only content keeps the plain
/// string shape (unchanged, maximum gateway compatibility); content carrying
/// media becomes a parts array in author order. Images and PDFs use an
/// `image_url` part, with a URL or inline data URI. Gemini's Chat Completions
/// endpoint accepts PDF data URIs in this form.
fn wire_content(content: &Content) -> WireContent {
    let has_media = content
        .parts
        .iter()
        .any(|part| matches!(part, ContentPart::Media(_)));
    if !has_media {
        return WireContent::Text(content.as_text());
    }
    let mut parts = Vec::new();
    for part in &content.parts {
        match part {
            ContentPart::Text { text } => parts.push(WireContentPart::Text { text: text.clone() }),
            ContentPart::Media(media) => {
                let url = media.url.clone().unwrap_or_else(|| {
                    format!(
                        "data:{};base64,{}",
                        media.media_type,
                        media.data_base64.as_deref().unwrap_or_default()
                    )
                });
                parts.push(WireContentPart::ImageUrl {
                    image_url: WireImageUrl { url },
                });
            }
            // Parity with `Content::as_text()`: Json/Thinking parts never cross
            // the wire as user-visible content.
            ContentPart::Json { .. } | ContentPart::Thinking { .. } => {}
        }
    }
    WireContent::Parts(parts)
}

impl WireMessage {
    pub(crate) fn text(role: &'static str, content: impl Into<String>) -> Self {
        Self {
            role,
            content: Some(WireContent::Text(content.into())),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub(crate) fn from_message(
        message: &Message,
        names: &ToolNameMap,
        tool_replay_scope: Option<&str>,
    ) -> Self {
        let role = match message.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        let tool_calls = message
            .tool_calls
            .iter()
            .map(|call| WireToolCall::from_tool_call(call, names, tool_replay_scope))
            .collect();
        let content = if message.content.is_empty() && !message.tool_calls.is_empty() {
            None
        } else {
            Some(wire_content(&message.content))
        };
        Self {
            role,
            content,
            tool_calls,
            tool_call_id: message.tool_call_id.clone(),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct WireToolCall {
    pub(crate) id: String,
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) function: WireFunctionCall,
    #[serde(skip_serializing_if = "Option::is_none")]
    extra_content: Option<serde_json::Value>,
}

impl WireToolCall {
    fn from_tool_call(call: &ToolCall, names: &ToolNameMap, scope: Option<&str>) -> Self {
        Self {
            id: call.id.clone(),
            kind: "function",
            function: WireFunctionCall {
                // Match the wire name the tool was offered under, so a replayed
                // assistant turn stays consistent with the tool defs.
                name: names.wire(&call.tool_id),
                arguments: serde_json::to_string(&call.args).unwrap_or_else(|_| "{}".to_string()),
            },
            extra_content: scope.and_then(|scope| call.replay_token(scope)).map(
                |signature| serde_json::json!({ "google": { "thought_signature": signature } }),
            ),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct WireFunctionCall {
    pub(crate) name: String,
    pub(crate) arguments: String,
}

#[derive(Serialize)]
pub(crate) struct WireTool {
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    pub(crate) function: WireFunctionDef,
}

impl WireTool {
    fn from_descriptor(descriptor: &snout_core::ToolDescriptor, names: &ToolNameMap) -> Self {
        let parameters = descriptor
            .input
            .json_schema
            .clone()
            .unwrap_or_else(|| serde_json::json!({ "type": "object" }));
        Self {
            kind: "function",
            function: WireFunctionDef {
                name: names.wire(&descriptor.id),
                description: descriptor.description.clone(),
                parameters: snout_core::schema::ToolInputSchema {
                    schema: parameters,
                    property_order: descriptor.input_property_order.clone(),
                },
            },
        }
    }
}

#[derive(Serialize)]
pub(crate) struct WireFunctionDef {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) parameters: snout_core::schema::ToolInputSchema,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ResponseFormat {
    JsonObject,
    JsonSchema { json_schema: JsonSchemaSpec },
}

#[derive(Serialize)]
pub(crate) struct JsonSchemaSpec {
    pub(crate) name: String,
    pub(crate) strict: bool,
    pub(crate) schema: serde_json::Value,
}

// ---- non-streaming response -------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct ChatResponse {
    #[serde(default)]
    pub(crate) choices: Vec<Choice>,
    #[serde(default)]
    pub(crate) usage: Option<WireUsage>,
}

impl ChatResponse {
    pub(crate) fn into_agenkit(
        self,
        names: &ToolNameMap,
        tool_replay_scope: Option<&str>,
    ) -> AgenkitResult<GenerateResponse> {
        let choice = self
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| AgenkitError::provider("OpenAI response contained no choices"))?;
        let reason = choice.finish_reason.as_deref();
        if reason != Some("length") || !choice.message.tool_calls.is_empty() {
            validate_stream_finish(reason)?;
        }

        // Reasoning ("thinking") content (W4): OpenAI-compatible reasoning models
        // return it in `reasoning_content`. It rides the response server-side
        // (replay/observability) but `Content::as_text()` skips it, so it never
        // reaches user-visible text. OpenAI exposes no replay signature → `None`.
        let text = choice.message.content.unwrap_or_default();
        let content = match choice.message.reasoning_content.filter(|r| !r.is_empty()) {
            Some(reasoning) => Content::from_parts(vec![
                ContentPart::thinking(reasoning, None),
                ContentPart::text(text),
            ]),
            None => Content::text(text),
        };
        let tool_calls = choice
            .message
            .tool_calls
            .into_iter()
            .map(|call| call.into_call(names, tool_replay_scope))
            .collect::<AgenkitResult<Vec<_>>>()?;
        let finish_reason = finish_reason(choice.finish_reason.as_deref());
        let usage = self.usage.map(WireUsage::into_usage);

        Ok(GenerateResponse {
            content,
            tool_calls,
            usage,
            finish_reason,
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct Choice {
    pub(crate) message: ChoiceMessage,
    #[serde(default)]
    pub(crate) finish_reason: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct ChoiceMessage {
    #[serde(default)]
    pub(crate) content: Option<String>,
    /// Reasoning text from a reasoning model (W4). Non-standard but emitted by
    /// DeepSeek-R1, many OpenRouter reasoning models, and OpenAI-compatible
    /// gateways. Absent on non-reasoning responses.
    #[serde(default)]
    pub(crate) reasoning_content: Option<String>,
    #[serde(default)]
    pub(crate) tool_calls: Vec<ResponseToolCall>,
}

#[derive(Deserialize)]
pub(crate) struct ResponseToolCall {
    pub(crate) id: String,
    pub(crate) function: ResponseFunction,
    #[serde(default)]
    extra_content: serde_json::Value,
}

impl ResponseToolCall {
    fn into_call(self, names: &ToolNameMap, scope: Option<&str>) -> AgenkitResult<ToolCall> {
        let tool_id = names.resolve(&self.function.name);
        Ok(with_tool_signature(
            tool_call(self.id, tool_id, &self.function.arguments),
            scope,
            thought_signature(&self.extra_content).map(str::to_owned),
        ))
    }
}

#[derive(Deserialize)]
pub(crate) struct ResponseFunction {
    pub(crate) name: String,
    pub(crate) arguments: String,
}

#[derive(Deserialize)]
pub(crate) struct WireUsage {
    #[serde(default)]
    pub(crate) prompt_tokens: u64,
    #[serde(default)]
    pub(crate) completion_tokens: u64,
    // OpenAI's `prompt_tokens` INCLUDES the cached subset; subtract it so
    // `Usage.input_tokens` is the uncached count.
    #[serde(default)]
    pub(crate) prompt_tokens_details: Option<PromptTokensDetails>,
    #[serde(default)]
    server_tool_use: Option<ServerToolUsage>,
}

#[derive(Deserialize)]
pub(crate) struct PromptTokensDetails {
    #[serde(default)]
    pub(crate) cached_tokens: u64,
    #[serde(default)]
    cache_write_tokens: u64,
}

#[derive(Deserialize)]
struct ServerToolUsage {
    #[serde(default)]
    web_search_requests: u64,
}

impl WireUsage {
    pub(crate) fn into_usage(self) -> Usage {
        let (cached, written) = self.prompt_tokens_details.map_or((0, 0), |details| {
            (details.cached_tokens, details.cache_write_tokens)
        });
        let mut usage = Usage::new(
            self.prompt_tokens
                .saturating_sub(cached)
                .saturating_sub(written),
            self.completion_tokens,
        )
        .with_cache(cached, written);
        usage.web_search_requests = self
            .server_tool_use
            .map_or(0, |tools| tools.web_search_requests);
        usage
    }
}

pub(crate) fn finish_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("length") => FinishReason::Length,
        Some("tool_calls") => FinishReason::ToolCalls,
        _ => FinishReason::Stop,
    }
}

pub(crate) fn validate_stream_finish(reason: Option<&str>) -> AgenkitResult<()> {
    let failure = match reason {
        None | Some("stop" | "tool_calls") => return Ok(()),
        Some("length") => ProviderFailure::OutputLimit,
        Some("content_filter" | "refusal") => ProviderFailure::Refused,
        Some(_) => ProviderFailure::InvalidResponse,
    };
    Err(AgenkitError::provider_failure(failure))
}

// ---- streaming response -----------------------------------------------------

/// One SSE `data:` chunk from a streaming completion.
#[derive(Deserialize)]
pub(crate) struct StreamEvent {
    #[serde(default)]
    pub(crate) choices: Vec<StreamChoice>,
    #[serde(default)]
    pub(crate) usage: Option<WireUsage>,
    pub(crate) error: Option<StreamError>,
}

#[derive(Deserialize)]
pub(crate) struct StreamError {
    #[serde(rename = "type", default)]
    pub(crate) kind: String,
}

#[derive(Deserialize)]
pub(crate) struct StreamChoice {
    #[serde(default)]
    pub(crate) delta: StreamDelta,
    pub(crate) finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
pub(crate) struct StreamDelta {
    #[serde(default)]
    pub(crate) content: Option<String>,
    /// Incremental reasoning text from a reasoning model (W4).
    #[serde(default)]
    pub(crate) reasoning_content: Option<String>,
    #[serde(default)]
    pub(crate) extra_content: serde_json::Value,
    #[serde(default)]
    pub(crate) tool_calls: Vec<StreamToolCallDelta>,
}

/// A tool-call fragment. OpenAI supplies an index, while some compatible
/// endpoints send complete calls identified only by id.
#[derive(Deserialize)]
pub(crate) struct StreamToolCallDelta {
    #[serde(default)]
    pub(crate) index: Option<u32>,
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) function: Option<StreamFunctionDelta>,
    #[serde(default)]
    pub(crate) extra_content: serde_json::Value,
}

#[derive(Deserialize)]
pub(crate) struct StreamFunctionDelta {
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) arguments: Option<String>,
}

#[cfg(test)]
mod tests {
    fn metadata(info: snout::server::ModelInfo) -> Option<std::sync::Arc<snout::server::Model>> {
        Some(std::sync::Arc::new(info.into()))
    }

    use super::*;
    use snout_core::ModelRef;

    #[test]
    fn router_usage_preserves_paid_cache_writes_and_web_search() {
        let wire: WireUsage = serde_json::from_value(serde_json::json!({
            "prompt_tokens": 150, "completion_tokens": 10,
            "prompt_tokens_details": {"cached_tokens": 40, "cache_write_tokens": 60},
            "server_tool_use": {"web_search_requests": 2}
        }))
        .unwrap();
        let usage = wire.into_usage();
        assert_eq!(usage.input_tokens, 50);
        assert_eq!(usage.cache_read_tokens, 40);
        assert_eq!(usage.cache_write_5m_tokens(), 60);
        assert_eq!(usage.web_search_requests, 2);
    }

    #[test]
    fn make_strict_locks_objects_down() {
        let mut schema = serde_json::json!({
            "$schema": "https://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "count": {"type": "integer", "format": "uint32"}
            }
        });
        make_strict(&mut schema);
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
        let required = schema["required"].as_array().unwrap();
        assert_eq!(required.len(), 2);
        assert!(required.contains(&serde_json::json!("title")));
        assert!(required.contains(&serde_json::json!("count")));
        assert!(schema.get("$schema").is_none());
        assert!(schema["properties"]["count"].get("format").is_none());
    }

    // Tool-name sanitization + the collision-safe reverse map are tested in
    // `snout_core::tool_name`.

    #[test]
    fn provider_options_flatten_into_the_request_body() {
        let mut request = GenerateRequest {
            model: ModelRef::new("qwen/qwen-plus"),
            messages: vec![Message::new(Role::User, "hi")],
            ..GenerateRequest::default()
        };
        request
            .provider_options
            .insert("enable_search".to_string(), serde_json::json!(true));
        request.provider_options.insert(
            "search_options".to_string(),
            serde_json::json!({"forced_search": true}),
        );
        let wire = ChatRequest::from_agenkit(
            &request,
            false,
            false,
            MaxTokensParam::MaxTokens,
            ThinkingParam::ReasoningEffort,
            None,
        )
        .unwrap();
        let body = serde_json::to_value(&wire).unwrap();
        assert_eq!(body["enable_search"], serde_json::json!(true));
        assert_eq!(
            body["search_options"]["forced_search"],
            serde_json::json!(true)
        );
        // Typed fields are unaffected.
        assert_eq!(body["model"], serde_json::json!("qwen-plus"));
    }

    #[test]
    fn structured_output_denial_demotes_strict_to_json_object() {
        // gpt-3.5-turbo is positively structured_output: false in the registry:
        // even with strict requested and a strict-compatible schema, the wire
        // degrades to json_object instead of a response_format the endpoint
        // rejects. An unknown alias keeps strict (the provider decides).
        let schema = serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}});
        let request = |model: &str| GenerateRequest {
            model: ModelRef::new(model),
            model_info: if model == "openai/gpt-3.5-turbo" {
                metadata(snout::server::ModelInfo {
                    structured_output: Some(false),
                    ..snout::server::ModelInfo::new(model)
                })
            } else {
                None
            },
            messages: vec![Message::new(Role::User, "hi")],
            json_schema: Some(schema.clone()),
            ..GenerateRequest::default()
        };
        let wire = ChatRequest::from_agenkit(
            &request("openai/gpt-3.5-turbo"),
            false,
            true,
            MaxTokensParam::MaxTokens,
            ThinkingParam::ReasoningEffort,
            None,
        )
        .unwrap();
        assert!(matches!(
            wire.response_format,
            Some(ResponseFormat::JsonObject)
        ));
        let wire = ChatRequest::from_agenkit(
            &request("openrouter/unlisted"),
            false,
            true,
            MaxTokensParam::MaxTokens,
            ThinkingParam::ReasoningEffort,
            None,
        )
        .unwrap();
        assert!(matches!(
            wire.response_format,
            Some(ResponseFormat::JsonSchema { .. })
        ));
    }

    #[test]
    fn toolless_models_fail_fast_at_the_wire() {
        let request = GenerateRequest {
            model: ModelRef::new("openai/gpt-5-chat-latest"),
            model_info: metadata(snout::server::ModelInfo {
                tools: Some(false),
                ..snout::server::ModelInfo::new("openai/gpt-5-chat-latest")
            }),
            messages: vec![Message::new(Role::User, "hi")],
            tools: vec![snout_core::ToolDescriptor::new("echo", "Echo")],
            ..GenerateRequest::default()
        };
        let result = ChatRequest::from_agenkit(
            &request,
            false,
            false,
            MaxTokensParam::MaxTokens,
            ThinkingParam::ReasoningEffort,
            None,
        );
        assert!(result.is_err());
    }

    #[test]
    fn thinking_param_selects_the_reasoning_field() {
        // qwen-plus is reasoning-capable per the registry.
        let request = GenerateRequest {
            model: ModelRef::new("qwen/qwen-plus"),
            model_info: metadata(snout::server::ModelInfo {
                reasoning: Some(true),
                ..snout::server::ModelInfo::new("qwen/qwen-plus")
            }),
            messages: vec![Message::new(Role::User, "hi")],
            thinking: ThinkingLevel::Medium,
            ..GenerateRequest::default()
        };
        // OpenAI dialect: `reasoning_effort`, no `enable_thinking`.
        let wire = ChatRequest::from_agenkit(
            &request,
            false,
            false,
            MaxTokensParam::MaxTokens,
            ThinkingParam::ReasoningEffort,
            None,
        )
        .unwrap();
        let body = serde_json::to_value(&wire).unwrap();
        assert_eq!(body["reasoning_effort"], "medium");
        assert!(body.get("enable_thinking").is_none());
        // DashScope dialect: `enable_thinking: true`, no `reasoning_effort`.
        let wire = ChatRequest::from_agenkit(
            &request,
            false,
            false,
            MaxTokensParam::MaxTokens,
            ThinkingParam::EnableThinking,
            None,
        )
        .unwrap();
        let body = serde_json::to_value(&wire).unwrap();
        assert_eq!(body["enable_thinking"], serde_json::json!(true));
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn thinking_off_and_non_reasoning_models_send_no_reasoning_field() {
        let params = [
            ThinkingParam::ReasoningEffort,
            ThinkingParam::EnableThinking,
        ];
        // `Off` on a reasoning-capable model: nothing, under either dialect.
        let off = GenerateRequest {
            model: ModelRef::new("qwen/qwen-plus"),
            model_info: metadata(snout::server::ModelInfo {
                reasoning: Some(true),
                ..snout::server::ModelInfo::new("qwen/qwen-plus")
            }),
            messages: vec![Message::new(Role::User, "hi")],
            ..GenerateRequest::default()
        };
        // A level on a model the registry marks non-reasoning: nothing either.
        let non_reasoning = GenerateRequest {
            model: ModelRef::new("openai/gpt-3.5-turbo"),
            model_info: metadata(snout::server::ModelInfo {
                reasoning: Some(false),
                ..snout::server::ModelInfo::new("openai/gpt-3.5-turbo")
            }),
            messages: vec![Message::new(Role::User, "hi")],
            thinking: ThinkingLevel::High,
            ..GenerateRequest::default()
        };
        for request in [&off, &non_reasoning] {
            for param in params {
                let wire = ChatRequest::from_agenkit(
                    request,
                    false,
                    false,
                    MaxTokensParam::MaxTokens,
                    param,
                    None,
                )
                .unwrap();
                let body = serde_json::to_value(&wire).unwrap();
                assert!(body.get("reasoning_effort").is_none());
                assert!(body.get("enable_thinking").is_none());
            }
        }
    }

    #[test]
    fn user_images_and_pdfs_become_content_parts() {
        use snout_core::MediaPart;
        let request = GenerateRequest {
            model: ModelRef::new("gemini/gemini-2.5-pro"),
            messages: vec![Message::new(
                Role::User,
                Content::from_parts(vec![
                    ContentPart::text("what is in this image?"),
                    ContentPart::Media(MediaPart {
                        media_type: "image/png".to_string(),
                        url: Some("https://example.com/cat.png".to_string()),
                        data_base64: None,
                        name: None,
                    }),
                    ContentPart::Media(MediaPart {
                        media_type: "image/jpeg".to_string(),
                        url: None,
                        data_base64: Some("QUJD".to_string()),
                        name: None,
                    }),
                    ContentPart::Media(MediaPart {
                        media_type: "application/pdf".into(),
                        url: None,
                        data_base64: Some("REVG".into()),
                        name: None,
                    }),
                ]),
            )],
            ..GenerateRequest::default()
        };
        let wire = ChatRequest::from_agenkit(
            &request,
            false,
            false,
            MaxTokensParam::MaxTokens,
            ThinkingParam::ReasoningEffort,
            None,
        )
        .unwrap();
        let body = serde_json::to_value(&wire).unwrap();
        let content = &body["messages"][0]["content"];
        assert!(content.is_array(), "media content uses the parts shape");
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "what is in this image?");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "https://example.com/cat.png"
        );
        // Inline base64 is carried as a data: URI.
        assert_eq!(
            content[2]["image_url"]["url"],
            "data:image/jpeg;base64,QUJD"
        );
        assert_eq!(content[3]["type"], "image_url");
        assert_eq!(
            content[3]["image_url"]["url"],
            "data:application/pdf;base64,REVG"
        );
    }

    #[test]
    fn text_only_content_keeps_the_plain_string_shape() {
        // Gateways universally accept the plain string body; text-only messages
        // must not silently migrate to the parts shape.
        let request = GenerateRequest {
            model: ModelRef::new("openai/gpt-4o"),
            messages: vec![Message::new(Role::User, "hi")],
            ..GenerateRequest::default()
        };
        let wire = ChatRequest::from_agenkit(
            &request,
            false,
            false,
            MaxTokensParam::MaxTokens,
            ThinkingParam::ReasoningEffort,
            None,
        )
        .unwrap();
        let body = serde_json::to_value(&wire).unwrap();
        assert_eq!(body["messages"][0]["content"], serde_json::json!("hi"));
    }

    #[test]
    fn media_the_wire_cannot_carry_errors_instead_of_dropping() {
        use snout_core::MediaPart;
        // Audio has no Chat Completions mapping here yet — the request must
        // fail loudly, not silently strip the attachment.
        let request = GenerateRequest {
            model: ModelRef::new("openai/gpt-4o"),
            messages: vec![Message::new(
                Role::User,
                Content::from_parts(vec![ContentPart::Media(MediaPart {
                    media_type: "audio/mpeg".to_string(),
                    url: Some("https://example.com/a.mp3".to_string()),
                    data_base64: None,
                    name: None,
                })]),
            )],
            ..GenerateRequest::default()
        };
        let result = ChatRequest::from_agenkit(
            &request,
            false,
            false,
            MaxTokensParam::MaxTokens,
            ThinkingParam::ReasoningEffort,
            None,
        );
        assert!(result.is_err());
    }

    #[test]
    fn tool_descriptor_schema_becomes_function_parameters() {
        use snout_core::{SchemaRef, ToolDescriptor};
        // The runtime derives this from the tool's `Input` type; it must land in
        // the function's `parameters` so the model sees the argument shape.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"query": {"type": "string"}},
            "required": ["query"]
        });
        let descriptor = ToolDescriptor::new("search_docs", "Search project docs")
            .with_input(SchemaRef::named("SearchInput").with_json_schema(schema.clone()));

        let names = ToolNameMap::from_descriptors(std::slice::from_ref(&descriptor));
        let wire = WireTool::from_descriptor(&descriptor, &names);
        assert_eq!(wire.function.name, "search_docs");
        assert_eq!(wire.function.parameters.schema, schema);
    }

    #[test]
    fn tool_without_a_schema_falls_back_to_an_object() {
        use snout_core::ToolDescriptor;
        let descriptor = ToolDescriptor::new("noop", "Does nothing");
        let names = ToolNameMap::from_descriptors(std::slice::from_ref(&descriptor));
        let wire = WireTool::from_descriptor(&descriptor, &names);
        assert_eq!(
            wire.function.parameters.schema,
            serde_json::json!({"type": "object"})
        );
    }

    #[test]
    fn real_schema_selects_json_schema_mode_only_when_strict() {
        let schema = serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}});
        assert!(matches!(
            response_format(Some(&schema), true, false),
            Some(ResponseFormat::JsonSchema { .. })
        ));
        assert!(matches!(
            response_format(Some(&schema), false, false),
            Some(ResponseFormat::JsonObject)
        ));
        // A marker schema (no properties) always uses json_object.
        let marker = serde_json::json!({"type": "object"});
        assert!(matches!(
            response_format(Some(&marker), true, false),
            Some(ResponseFormat::JsonObject)
        ));
    }

    /// No node keeps a `$ref` with other keys beside it.
    fn no_ref_has_company(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(map) => {
                (!map.contains_key("$ref") || map.len() == 1)
                    && map.values().all(no_ref_has_company)
            }
            serde_json::Value::Array(items) => items.iter().all(no_ref_has_company),
            _ => true,
        }
    }

    fn sent_strict_schema(schema: &serde_json::Value) -> serde_json::Value {
        match response_format(Some(schema), true, false) {
            Some(ResponseFormat::JsonSchema { json_schema }) => json_schema.schema,
            _ => panic!("expected strict json_schema mode for {schema}"),
        }
    }

    #[test]
    fn a_documented_reference_is_copied_in_for_strict_mode() {
        // schemars 1 shape: the field's doc comment sits beside its `$ref`.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "answer": {"$ref": "#/$defs/Inner", "description": "the answer"}
            },
            "required": ["answer"],
            "$defs": {"Inner": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}
        });
        let sent = sent_strict_schema(&schema);
        assert!(no_ref_has_company(&sent), "{sent}");
        let answer = &sent["properties"]["answer"];
        assert_eq!(answer["description"], "the answer");
        assert_eq!(answer["type"], "object");
        assert_eq!(answer["additionalProperties"], false);
        assert_eq!(answer["required"], serde_json::json!(["text"]));
    }

    #[test]
    fn a_type_that_reaches_itself_is_copied_in_once() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"head": {"$ref": "#/$defs/Node", "description": "first"}},
            "required": ["head"],
            "$defs": {"Node": {
                "type": "object",
                "properties": {
                    "label": {"type": "string"},
                    "next": {"$ref": "#/$defs/Node", "description": "the one after"}
                },
                "required": ["label", "next"]
            }}
        });
        let sent = sent_strict_schema(&schema);
        assert!(no_ref_has_company(&sent), "{sent}");
        assert_eq!(sent["properties"]["head"]["description"], "first");
        assert_eq!(
            sent["properties"]["head"]["properties"]["next"],
            serde_json::json!({"$ref": "#/$defs/Node"})
        );
    }

    #[test]
    fn a_derived_schema_with_a_documented_field_reaches_strict_mode_whole() {
        #[derive(Debug, PartialEq, serde::Deserialize, schemars::JsonSchema)]
        struct Finding {
            text: String,
        }
        #[derive(Debug, PartialEq, serde::Deserialize, schemars::JsonSchema)]
        struct Review {
            /// What the reviewer found.
            finding: Finding,
            note: Option<String>,
            score: u32,
        }
        let schema = serde_json::to_value(schemars::schema_for!(Review)).unwrap();
        let sent = sent_strict_schema(&schema);
        assert!(no_ref_has_company(&sent), "{sent}");
        assert_eq!(
            sent["properties"]["finding"]["description"],
            "What the reviewer found."
        );
        // An answer the strict schema allows (every field present, `note`
        // null) reads back as the type.
        let answer = serde_json::json!({"finding": {"text": "ok"}, "note": null, "score": 3});
        assert_eq!(
            serde_json::from_value::<Review>(answer).unwrap(),
            Review {
                finding: Finding {
                    text: "ok".to_owned()
                },
                note: None,
                score: 3
            }
        );
    }

    #[test]
    fn tools_force_json_object_over_strict_schema() {
        // Strict json_schema would suppress tool calling, so a request that
        // carries tools degrades to json_object even with a real schema.
        let schema = serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}});
        assert!(matches!(
            response_format(Some(&schema), true, true),
            Some(ResponseFormat::JsonObject)
        ));
    }

    #[test]
    fn open_map_schema_falls_back_to_json_object() {
        // A HashMap<String, u32> field -> open `additionalProperties`, which
        // strict mode can't express; degrade instead of sending an invalid schema.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "counts": {"type": "object", "additionalProperties": {"type": "integer"}}
            }
        });
        assert!(matches!(
            response_format(Some(&schema), true, false),
            Some(ResponseFormat::JsonObject)
        ));
    }

    #[test]
    fn all_of_wrapped_ref_falls_back_to_json_object() {
        // Older schemas (schemars 0.8 among them) wrap a doc-commented nested
        // field in `allOf: [{$ref}]`; strict mode rejects `allOf` with a 400,
        // so the request must degrade instead.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "nested": {
                    "allOf": [{"$ref": "#/definitions/Nested"}],
                    "description": "doc comment"
                }
            },
            "definitions": {
                "Nested": {"type": "object", "properties": {"x": {"type": "string"}}}
            }
        });
        assert!(matches!(
            response_format(Some(&schema), true, false),
            Some(ResponseFormat::JsonObject)
        ));
    }

    #[test]
    fn one_of_enum_falls_back_to_json_object() {
        // A data-carrying enum derives to `oneOf`, which strict mode rejects
        // (only `anyOf` is supported); degrade instead of a provider 400.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "kind": {"oneOf": [
                    {"type": "object", "properties": {"a": {"type": "string"}}},
                    {"type": "object", "properties": {"b": {"type": "integer"}}}
                ]}
            }
        });
        assert!(matches!(
            response_format(Some(&schema), true, false),
            Some(ResponseFormat::JsonObject)
        ));
    }

    #[test]
    fn ref_root_schema_falls_back_to_json_object() {
        // A newtype/enum root serializes as a bare `$ref`; make_strict can't lock
        // it, so it must degrade rather than send an under-constrained root.
        let schema = serde_json::json!({"$ref": "#/$defs/T", "$defs": {"T": {"type": "string"}}});
        assert!(matches!(
            response_format(Some(&schema), true, false),
            Some(ResponseFormat::JsonObject)
        ));
    }

    #[test]
    fn optional_fields_become_nullable_and_required() {
        // schemars leaves an Option<T> field out of `required`; strict mode wants
        // every field required, so it must be made nullable to stay omittable.
        let mut schema = serde_json::json!({
            "type": "object",
            "properties": {
                "title": {"type": "string"},
                "note": {"type": "string"}
            },
            "required": ["title"]
        });
        make_strict(&mut schema);
        let required = schema["required"].as_array().unwrap();
        assert_eq!(required.len(), 2, "all fields required under strict mode");
        // The required field keeps its scalar type; the optional one is nullable.
        assert_eq!(schema["properties"]["title"]["type"], "string");
        assert_eq!(
            schema["properties"]["note"]["type"],
            serde_json::json!(["string", "null"])
        );
    }

    #[test]
    fn wire_usage_subtracts_cached_from_prompt_tokens() {
        // OpenAI's prompt_tokens INCLUDES the cached subset; into_usage subtracts it.
        let u: super::WireUsage = serde_json::from_str(
            r#"{"prompt_tokens":150,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":120}}"#,
        )
        .unwrap();
        let usage = u.into_usage();
        assert_eq!(usage.input_tokens, 30); // 150 - 120
        assert_eq!(usage.output_tokens, 20);
        assert_eq!(usage.cache_read_tokens, 120);
        assert_eq!(usage.cache_creation_tokens, 0); // OpenAI doesn't bill cache writes
        // No details → no cached subset.
        let plain: super::WireUsage =
            serde_json::from_str(r#"{"prompt_tokens":10,"completion_tokens":2}"#).unwrap();
        let usage = plain.into_usage();
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.cache_read_tokens, 0);
    }
}
