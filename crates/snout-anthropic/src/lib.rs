//! Native Anthropic **Claude (Messages API)** provider for Snout.
//!
//! Implements the Agenkit `Provider` trait against `/v1/messages`, parallel to
//! `snout-oai`. This is the recommended provider when building AI
//! applications using Snout (default to the latest Claude models).
//!
//! ```no_run
//! use snout::server::{Agenkit};
//! use snout_anthropic::AnthropicProvider;
//!
//! let agenkit = Agenkit::builder()
//!     // Credentials are read from ANTHROPIC_API_KEY — server-only (§D10).
//!     .provider(AnthropicProvider::from_env("anthropic").expect("ANTHROPIC_API_KEY"))
//!     .default_model("anthropic/claude-opus-4-8")
//!     .build()
//!     .unwrap();
//! # let _ = agenkit;
//! ```
//!
//! Supports text + native **SSE streaming**, function **tools** (mapped to
//! Anthropic content blocks), and schema-constrained **structured output** via
//! a forced single tool (Anthropic has no `response_format`). Requests are
//! marked for Anthropic's **prompt cache** ([`PromptCaching`], on by default):
//! the tools, the system prompt, and the history of a continuing conversation,
//! so each step of an agent loop reads the prefix the step before it wrote,
//! at a tenth of the input price or less. The API key lives
//! only in the `x-api-key` header, is redacted from `Debug`, and never appears
//! in errors (§D10).
#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]

mod learned;
mod model_source;
pub use model_source::AnthropicModelSource;
mod wire;

use std::collections::BTreeMap;
use std::time::Duration;

use futures::StreamExt;
use serde::Deserialize;
use snout::server::{
    BoxFuture, BoxStream, FinishReason, GenerateRequest, GenerateResponse, Provider,
    ProviderCapabilities, ProviderContext, ProviderCredential, StreamChunk,
};
use snout_core::{
    AgenkitError, AgenkitResult, ProviderFailure, SseFraming, ToolCall, ToolNameMap, Usage,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio_stream::wrappers::UnboundedReceiverStream;

use wire::{
    MessagesRequest, MessagesResponse, STRUCTURED_TOOL_NAME, StreamBlockStart, StreamDelta,
    StreamEvent,
};

/// The default Anthropic API base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";

/// The Anthropic API version sent in the `anthropic-version` header.
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";

/// `max_tokens` for a request that omits one, for a model whose output limit
/// the model list does not give (Anthropic requires the field). A known model
/// gets its own limit. Change it with `with_default_max_tokens`.
const DEFAULT_MAX_TOKENS: u32 = 32_000;

/// Default retries on transient failures (429 / 5xx / network).
const DEFAULT_MAX_RETRIES: u32 = 2;

/// How requests are marked for Anthropic's prompt cache. A marked prefix is
/// written once (at 1.25× the input price for five minutes, 2× for an hour)
/// and read back by later requests that start with it, at a tenth of the
/// input price or less; every read restarts its lifetime. Prefixes shorter
/// than the model's minimum (512 to 4,096 tokens) are not cached, silently.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum PromptCaching {
    /// No cache markers: every request pays the full input price.
    Off,
    /// Entries live five minutes from their last read: the right choice when
    /// steps or turns follow each other within minutes.
    #[default]
    FiveMinutes,
    /// Entries live an hour from their last read: worth the dearer writes
    /// only when requests sharing a prefix come 5 to 60 minutes apart.
    OneHour,
}

/// How Anthropic handles replayed thinking whose conversation prefix changed.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PrefixMismatch {
    /// Reject the request if a saved block no longer matches.
    Error,
    /// Drop incompatible thinking and continue generating.
    DropBlock,
}

const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// A provider backed by the Anthropic Messages API (`/v1/messages`).
#[derive(Clone)]
pub struct AnthropicProvider {
    alias: String,
    credential: ProviderCredential,
    base_url: String,
    version: String,
    default_max_tokens: u32,
    request_timeout: Option<Duration>,
    max_retries: u32,
    prompt_caching: PromptCaching,
    prefix_mismatch: Option<PrefixMismatch>,
    learned: learned::Learned,
    http: reqwest::Client,
}

// Hand-rolled so the credential never lands in logs or panic messages (§D10).
// `ProviderCredential`/`SecretString` redact themselves, but spell out the rest.
impl std::fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicProvider")
            .field("alias", &self.alias)
            .field("base_url", &self.base_url)
            .field("version", &self.version)
            .field("default_max_tokens", &self.default_max_tokens)
            .field("prompt_caching", &self.prompt_caching)
            .field("credential", &self.credential)
            .finish()
    }
}

impl AnthropicProvider {
    /// A provider serving `alias`, authenticating with `api_key`, against the
    /// default Anthropic base URL.
    pub fn new(alias: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            alias: alias.into(),
            credential: ProviderCredential::api_key(api_key),
            base_url: DEFAULT_BASE_URL.to_string(),
            version: DEFAULT_ANTHROPIC_VERSION.to_string(),
            default_max_tokens: DEFAULT_MAX_TOKENS,
            request_timeout: None,
            max_retries: DEFAULT_MAX_RETRIES,
            prompt_caching: PromptCaching::default(),
            prefix_mismatch: None,
            learned: learned::Learned::default(),
            // Connect timeout only on the shared client; a long reply, streamed
            // or not, is never cut off. `with_request_timeout` caps a
            // non-streaming request; `with_http_client` gives finer control.
            http: snout::server::http_client_builder()
                .connect_timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
        }
    }

    /// Build from the environment: `ANTHROPIC_API_KEY` (required) and optionally
    /// `ANTHROPIC_BASE_URL`. Credentials never enter app code or client bundles.
    pub fn from_env(alias: impl Into<String>) -> AgenkitResult<Self> {
        let api_key = std::env::var("ANTHROPIC_API_KEY")
            .map_err(|_| AgenkitError::config("ANTHROPIC_API_KEY is not set"))?;
        let mut provider = Self::new(alias, api_key);
        if let Ok(base_url) = std::env::var("ANTHROPIC_BASE_URL") {
            provider.base_url = base_url;
        }
        Ok(provider)
    }

    /// Point at a compatible endpoint (e.g. a proxy or Bedrock-compatible URL).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Override the `anthropic-version` header.
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    /// Keep what models were found to refuse in `file`. When Anthropic
    /// refuses part of a request (adaptive thinking, `display`, `effort`),
    /// the provider sends it again without that part, and later requests to
    /// that model leave it out from the start, in this process and in later
    /// ones that use the same file.
    pub fn with_learned_file(mut self, file: impl Into<std::path::PathBuf>) -> Self {
        self.learned = learned::Learned::from_file(file.into());
        self
    }

    /// Set the `max_tokens` used when a request omits one and the model list
    /// gives no output limit for the model.
    pub fn with_default_max_tokens(mut self, max_tokens: u32) -> Self {
        self.default_max_tokens = max_tokens.max(1);
        self
    }

    /// Cap the total time of a non-streaming request. Unset, a request may
    /// take as long as the model needs; streaming is never capped.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = Some(timeout);
        self
    }

    /// Retries on transient failures (429 / 5xx / network errors). `0` disables.
    pub fn with_max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }

    /// How requests are marked for the prompt cache; on (five minutes) by
    /// default. Use [`PromptCaching::Off`] for an endpoint that rejects
    /// `cache_control`.
    pub fn with_prompt_caching(mut self, caching: PromptCaching) -> Self {
        self.prompt_caching = caching;
        self
    }

    /// Opt adaptive-thinking requests into Anthropic's thinking binding beta.
    /// The provider leaves binding controls unset by default.
    pub fn with_thinking_block_binding(mut self, behavior: PrefixMismatch) -> Self {
        self.prefix_mismatch = Some(behavior);
        self
    }

    /// Use a pre-configured `reqwest::Client` (timeouts, proxy, ...).
    pub fn with_http_client(mut self, http: reqwest::Client) -> Self {
        self.http = http;
        self
    }

    /// This provider with the per-request credential applied — a cheap clone
    /// (the `reqwest::Client` is `Arc`-backed). `cx.credential == None` keeps the
    /// built-in credential, so the rest of the request path is credential-agnostic.
    fn effective(&self, cx: &ProviderContext) -> Self {
        match &cx.credential {
            Some(credential) => Self {
                credential: credential.clone(),
                ..self.clone()
            },
            None => self.clone(),
        }
    }

    fn endpoint(&self) -> String {
        format!("{}/messages", self.base_url.trim_end_matches('/'))
    }

    fn post(&self, wire: &MessagesRequest, timeout: Option<Duration>) -> reqwest::RequestBuilder {
        let mut builder = self
            .http
            .post(self.endpoint())
            .header("anthropic-version", &self.version)
            .json(wire);
        if wire
            .thinking
            .as_ref()
            .is_some_and(|thinking| thinking.block_binding.is_some())
        {
            builder = builder.header("anthropic-beta", THINKING_BINDING_BETA);
        }
        // A static key authenticates via `x-api-key`; an OAuth access token
        // (W6.3) via `Authorization: Bearer` — the Messages API accepts either.
        builder = match &self.credential {
            ProviderCredential::ApiKey(key) => builder.header("x-api-key", key.expose()),
            ProviderCredential::Bearer(token) => builder.bearer_auth(token.expose()),
            // `ProviderCredential` is non_exhaustive: an unmappable scheme is sent
            // unauthenticated and fails server-side (401), redacted like any error.
            _ => builder,
        };
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        builder
    }

    /// Send `request`, and when Anthropic refuses part of it with a 400,
    /// send it again without that part and remember the lesson for the model.
    async fn send_adapting(
        &self,
        request: &GenerateRequest,
        stream: bool,
        timeout: Option<Duration>,
    ) -> AgenkitResult<reqwest::Response> {
        let model = request.model.as_str();
        let mut refused = self.learned.get(model);
        loop {
            let wire = MessagesRequest::from_agenkit_with_binding(
                request,
                stream,
                self.default_max_tokens,
                self.prefix_mismatch,
                refused,
            )?
            .with_cache(self.prompt_caching);
            match self.send_with_retry(&wire, timeout).await {
                Ok(response) => return Ok(response),
                Err((error, message)) => {
                    let Some(next) = message.and_then(|message| wire.adapt(refused, &message))
                    else {
                        return Err(error);
                    };
                    tracing::info!(
                        model,
                        ?next,
                        "Anthropic refused part of a request; sending it again without it"
                    );
                    self.learned.remember(model, next);
                    refused = next;
                }
            }
        }
    }

    /// POST with retry on transient failures (429 / 5xx / network errors).
    /// `timeout` caps each attempt (non-streaming only). On a terminal non-2xx
    /// the error carries only the status/type, never the body message (§D10);
    /// a 400's message comes back beside it, for [`Self::send_adapting`] only.
    async fn send_with_retry(
        &self,
        wire: &MessagesRequest,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response, (AgenkitError, Option<String>)> {
        let mut attempt: u32 = 0;
        loop {
            match self.post(wire, timeout).send().await {
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response) => {
                    let status = response.status().as_u16();
                    if is_retryable_status(status) && attempt < self.max_retries {
                        let delay = retry_delay(attempt, response.headers());
                        attempt += 1;
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    let body = response.text().await.unwrap_or_default();
                    let message = (status == 400)
                        .then(|| anthropic_error_detail(&body))
                        .flatten();
                    return Err((
                        AgenkitError::classified_provider(
                            ProviderFailure::from_http_status(status),
                            anthropic_error_message(status, &body),
                        ),
                        message,
                    ));
                }
                Err(err) => {
                    let failure = if err.is_builder() {
                        ProviderFailure::RequestRejected
                    } else if err.is_timeout() {
                        ProviderFailure::RequestTimedOut
                    } else {
                        ProviderFailure::ConnectionFailed
                    };
                    if failure.retryable() && attempt < self.max_retries {
                        let delay = retry_delay(attempt, &reqwest::header::HeaderMap::new());
                        attempt += 1;
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                    return Err((AgenkitError::provider_failure(failure), None));
                }
            }
        }
    }

    async fn message(&self, request: GenerateRequest) -> AgenkitResult<GenerateResponse> {
        let names = ToolNameMap::from_descriptors(&request.tools);
        let response = self
            .send_adapting(&request, false, self.request_timeout)
            .await?;
        let body = response.text().await.map_err(|err| {
            AgenkitError::provider(format!("reading response body failed: {err}"))
        })?;
        let parsed = serde_json::from_str::<MessagesResponse>(&body)
            .map_err(|err| AgenkitError::provider(format!("invalid response shape: {err}")))?;
        log_input_transformations(&parsed.input_transformations);
        if parsed.stop_reason.as_deref() == Some("refusal") {
            return Err(wire::refusal(parsed.stop_details.as_ref()));
        }
        let response = parsed.into_agenkit(&names);
        if response.finish_reason == FinishReason::Length && !response.tool_calls.is_empty() {
            return Err(AgenkitError::provider_failure(ProviderFailure::OutputLimit));
        }
        Ok(response)
    }

    /// Read the SSE stream into `tx`, forwarding text deltas and accumulating
    /// tool-call fragments by content-block index.
    async fn stream_into(
        &self,
        request: GenerateRequest,
        tx: UnboundedSender<AgenkitResult<StreamChunk>>,
    ) -> AgenkitResult<()> {
        let names = ToolNameMap::from_descriptors(&request.tools);
        // No total timeout on a stream; retry only the connect/status handshake.
        let response = self.send_adapting(&request, true, None).await?;

        // `SseFraming` buffers raw bytes and yields whole events; the decoder
        // applies each and holds the cross-event tool/usage state.
        let mut bytes = response.bytes_stream();
        let mut framing = SseFraming::new();
        let streaming_tools = request
            .tools
            .iter()
            .filter(|tool| tool.stream_input)
            .map(|tool| names.wire(&tool.id))
            .collect();
        let mut decoder = SseDecoder::new(&names, streaming_tools);

        while let Some(chunk) = bytes.next().await {
            let chunk = chunk
                .map_err(|_| AgenkitError::provider_failure(ProviderFailure::StreamInterrupted))?;
            for data in framing.push(&chunk) {
                // `message_stop`: the decoder already drained tools + usage.
                if decoder.apply_data(&data, &tx)? {
                    return Ok(());
                }
            }
        }
        // A final event buffered with no terminating blank line — if it's
        // `message_stop`, the stream closed cleanly and `finish` already ran.
        if let Some(data) = framing.flush()
            && decoder.apply_data(&data, &tx)?
        {
            return Ok(());
        }
        decoder.emit_usage(&tx);
        Err(AgenkitError::provider_failure(
            ProviderFailure::StreamInterrupted,
        ))
    }
}

impl Provider for AnthropicProvider {
    fn id(&self) -> &str {
        &self.alias
    }

    fn capabilities(&self) -> ProviderCapabilities {
        // Anthropic streams natively, calls tools, and owns its structured-output
        // strategy in `MessagesRequest::from_agenkit`: with no user tools it
        // forces a schema-typed `structured_output` tool; with user tools present
        // (forcing a tool would suppress them) it injects a schema instruction
        // into the system prompt. Either way the provider handles the schema, so
        // it reports `json_schema: true` to suppress the runtime's prompt
        // fallback — otherwise the schema would be sent twice (§D13).
        ProviderCapabilities {
            streaming: true,
            json_schema: true,
            tools: true,
        }
    }

    fn generate<'a>(
        &'a self,
        request: GenerateRequest,
        cx: &'a ProviderContext,
    ) -> BoxFuture<'a, AgenkitResult<GenerateResponse>> {
        let provider = self.effective(cx);
        Box::pin(async move { provider.message(request).await })
    }

    fn generate_stream<'a>(
        &'a self,
        request: GenerateRequest,
        cx: &'a ProviderContext,
    ) -> BoxStream<'a, AgenkitResult<StreamChunk>> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let provider = self.effective(cx);
        let forward = tx.clone();
        tokio::spawn(async move {
            if let Err(error) = provider.stream_into(request, forward.clone()).await {
                let _ = forward.send(Err(error));
            }
        });
        Box::pin(UnboundedReceiverStream::new(rx))
    }
}

/// An accumulating tool-use content block.
struct ToolAccumulator {
    id: String,
    name: String,
    json: String,
    input: Option<serde_json::Value>,
    /// True for the synthetic structured-output tool, whose JSON input is
    /// forwarded as text deltas (so the runtime parses partial objects) rather
    /// than surfaced as a tool call.
    structured: bool,
    stream_input: bool,
}

/// An accumulating reasoning ("thinking") content block (W4): the text arrives
/// as `thinking_delta`s and the opaque `signature` once near the end.
#[derive(Default)]
struct ThinkingAccumulator {
    text: String,
    signature: Option<String>,
}

/// Applies decoded Anthropic SSE events to the chunk stream, holding the
/// cross-event tool/usage state. Transport framing (byte buffering, line
/// splitting, `data:` joining) is handled by
/// [`snout_core::SseFraming`].
struct SseDecoder<'a> {
    tools: BTreeMap<u32, ToolAccumulator>,
    completed: BTreeMap<u32, ToolCall>,
    thinking: BTreeMap<u32, ThinkingAccumulator>,
    usage: Usage,
    /// Set when the message stopped on a refusal: reported after the usage.
    refused: Option<wire::StopDetails>,
    failure: Option<ProviderFailure>,
    name_map: &'a ToolNameMap,
    streaming_tools: std::collections::BTreeSet<String>,
}

impl<'a> SseDecoder<'a> {
    fn new(name_map: &'a ToolNameMap, streaming_tools: std::collections::BTreeSet<String>) -> Self {
        Self {
            tools: BTreeMap::new(),
            completed: BTreeMap::new(),
            thinking: BTreeMap::new(),
            usage: Usage::default(),
            refused: None,
            failure: None,
            name_map,
            streaming_tools,
        }
    }

    /// Parse and apply one SSE event payload (its joined `data:` fields). Returns
    /// `true` on a successfully completed message.
    fn apply_data(
        &mut self,
        data: &str,
        tx: &UnboundedSender<AgenkitResult<StreamChunk>>,
    ) -> AgenkitResult<bool> {
        let data = data.trim();
        if data.is_empty() || data == "ping" {
            return Ok(false);
        }
        let event = serde_json::from_str::<StreamEvent>(data)
            .map_err(|_| AgenkitError::provider_failure(ProviderFailure::InvalidResponse))?;
        self.apply(event, tx)
    }

    fn apply(
        &mut self,
        event: StreamEvent,
        tx: &UnboundedSender<AgenkitResult<StreamChunk>>,
    ) -> AgenkitResult<bool> {
        match event {
            StreamEvent::MessageStart { message } => {
                log_input_transformations(&message.input_transformations);
                if let Some(usage) = message.usage {
                    self.usage = usage.into_usage();
                }
            }
            StreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                let StreamBlockStart {
                    kind,
                    id,
                    name,
                    input,
                } = content_block;
                if kind == "tool_use" {
                    let name = name.unwrap_or_default();
                    let id = id.unwrap_or_default();
                    if id.is_empty()
                        || name.is_empty()
                        || self.tools.contains_key(&index)
                        || self.completed.contains_key(&index)
                        || self.tools.values().any(|call| call.id == id)
                        || self.completed.values().any(|call| call.id == id)
                    {
                        return Err(AgenkitError::provider_failure(
                            ProviderFailure::InvalidResponse,
                        ));
                    }
                    let structured = name == STRUCTURED_TOOL_NAME;
                    let stream_input = !structured && self.streaming_tools.contains(&name);
                    if stream_input {
                        let _ = tx.send(Ok(StreamChunk::ToolInputStarted {
                            id: id.clone(),
                            tool: self.name_map.resolve(&name),
                        }));
                    }
                    self.tools.insert(
                        index,
                        ToolAccumulator {
                            id,
                            name,
                            json: String::new(),
                            input,
                            structured,
                            stream_input,
                        },
                    );
                } else if kind == "thinking" {
                    self.thinking.insert(index, ThinkingAccumulator::default());
                }
            }
            StreamEvent::ContentBlockDelta { index, delta } => match delta {
                StreamDelta::TextDelta { text } => {
                    if !text.is_empty() {
                        let _ = tx.send(Ok(StreamChunk::Text(text)));
                    }
                }
                StreamDelta::InputJsonDelta { partial_json } => {
                    let Some(acc) = self.tools.get_mut(&index) else {
                        return Err(AgenkitError::provider_failure(
                            ProviderFailure::InvalidResponse,
                        ));
                    };
                    acc.json.push_str(&partial_json);
                    if acc.structured && !partial_json.is_empty() {
                        let _ = tx.send(Ok(StreamChunk::Text(partial_json)));
                    } else if acc.stream_input {
                        let _ = tx.send(Ok(StreamChunk::ToolInputDelta {
                            id: acc.id.clone(),
                            partial_json,
                        }));
                    }
                }
                // Reasoning deltas (W4) accumulate per block; the completed block
                // is emitted on `content_block_stop` (server-side only).
                StreamDelta::ThinkingDelta { thinking } => {
                    if let Some(acc) = self.thinking.get_mut(&index) {
                        acc.text.push_str(&thinking);
                    }
                }
                StreamDelta::SignatureDelta { signature } => {
                    if let Some(acc) = self.thinking.get_mut(&index) {
                        acc.signature = Some(signature);
                    }
                }
                StreamDelta::Other => {}
            },
            StreamEvent::ContentBlockStop { index } => {
                self.complete_tool(index, tx)?;
                self.emit_thinking(index, tx);
            }
            StreamEvent::MessageDelta { usage, delta } => {
                if let Some(delta) = delta {
                    match delta.stop_reason.as_deref() {
                        Some("refusal") => {
                            self.refused = Some(delta.stop_details.unwrap_or_default())
                        }
                        Some("max_tokens" | "model_context_window_exceeded") => {
                            self.failure = Some(ProviderFailure::OutputLimit)
                        }
                        None | Some("tool_use" | "end_turn" | "stop_sequence" | "pause_turn") => {}
                        Some(_) => self.failure = Some(ProviderFailure::InvalidResponse),
                    }
                }
                if let Some(usage) = usage {
                    // `message_delta` usage is cumulative, so the latest value
                    // wins. It may also restate `input_tokens` (e.g. when a
                    // server-side tool inflated the prompt); take it when given.
                    let update = usage.into_usage();
                    self.usage.output_tokens = update.output_tokens;
                    if update.input_tokens > 0 {
                        self.usage.input_tokens = update.input_tokens;
                    }
                    if update.cache_read_tokens > 0 {
                        self.usage.cache_read_tokens = update.cache_read_tokens;
                    }
                    if update.cache_creation_tokens > 0 {
                        self.usage.cache_creation_tokens = update.cache_creation_tokens;
                    }
                    if update.cache_write_1h_tokens > 0 {
                        self.usage.cache_write_1h_tokens = update.cache_write_1h_tokens;
                    }
                    self.usage.web_search_requests = self
                        .usage
                        .web_search_requests
                        .max(update.web_search_requests);
                }
            }
            StreamEvent::MessageStop => {
                self.finish(tx)?;
                return Ok(true);
            }
            StreamEvent::Error { error } => {
                self.emit_usage(tx);
                return Err(AgenkitError::provider_failure(
                    ProviderFailure::from_stream_error(&error.kind),
                ));
            }
            StreamEvent::Other => {}
        }
        Ok(false)
    }

    /// Release the tool batch only after a successful message terminal.
    fn finish(&mut self, tx: &UnboundedSender<AgenkitResult<StreamChunk>>) -> AgenkitResult<()> {
        if let Some(details) = self.refused.take() {
            self.emit_usage(tx);
            return Err(wire::refusal(Some(&details)));
        }
        if let Some(failure) = self.failure {
            self.emit_usage(tx);
            return Err(AgenkitError::provider_failure(failure));
        }
        if !self.tools.is_empty() || !self.thinking.is_empty() {
            self.emit_usage(tx);
            return Err(AgenkitError::provider_failure(
                ProviderFailure::StreamInterrupted,
            ));
        }
        for (_, call) in std::mem::take(&mut self.completed) {
            let _ = tx.send(Ok(StreamChunk::ToolCall(call)));
        }
        self.emit_usage(tx);
        Ok(())
    }

    fn emit_usage(&self, tx: &UnboundedSender<AgenkitResult<StreamChunk>>) {
        if self.usage.total() > 0 || self.usage.web_search_requests > 0 {
            let _ = tx.send(Ok(StreamChunk::Usage(self.usage)));
        }
    }

    /// Emit a finished (non-structured) tool call, resolving its name back to
    /// the original tool id. Structured-tool blocks were already streamed as text.
    fn complete_tool(
        &mut self,
        index: u32,
        tx: &UnboundedSender<AgenkitResult<StreamChunk>>,
    ) -> AgenkitResult<()> {
        let Some(acc) = self.tools.remove(&index) else {
            return Ok(());
        };
        let initial = acc.input.filter(|value| !value.is_null());
        let args = if acc.json.trim().is_empty() {
            initial.unwrap_or_else(|| serde_json::json!({}))
        } else {
            match serde_json::from_str(&acc.json) {
                Ok(args) => {
                    if initial.is_some_and(|value| value != serde_json::json!({}) && value != args)
                    {
                        return Err(AgenkitError::provider_failure(
                            ProviderFailure::InvalidToolArguments,
                        ));
                    }
                    args
                }
                // The model's own JSON did not parse: answer the call with
                // an error so the model can send it again. The parser's
                // message names a position, never the text.
                Err(error) if !acc.structured => {
                    let name = self.name_map.resolve(&acc.name);
                    self.completed
                        .insert(index, ToolCall::malformed(acc.id, name, error.to_string()));
                    return Ok(());
                }
                Err(_) => {
                    return Err(AgenkitError::provider_failure(
                        ProviderFailure::InvalidToolArguments,
                    ));
                }
            }
        };
        if acc.structured {
            if acc.json.trim().is_empty() {
                let _ = tx.send(Ok(StreamChunk::Text(args.to_string())));
            }
            return Ok(());
        }
        let name = self.name_map.resolve(&acc.name);
        self.completed
            .insert(index, ToolCall::new(acc.id, name, args));
        Ok(())
    }

    /// Emit a finished reasoning block (W4) as an internal `Thinking` chunk; the
    /// runtime folds it into the assembled response server-side but never streams
    /// it to the client (§D10).
    fn emit_thinking(&mut self, index: u32, tx: &UnboundedSender<AgenkitResult<StreamChunk>>) {
        let Some(acc) = self.thinking.remove(&index) else {
            return;
        };
        if acc.text.is_empty() && acc.signature.is_none() {
            return;
        }
        let _ = tx.send(Ok(StreamChunk::Thinking {
            text: acc.text,
            signature: acc.signature,
        }));
    }
}

/// Whether a non-2xx status is worth retrying: rate limits and server errors.
fn is_retryable_status(status: u16) -> bool {
    status == 429 || status >= 500
}

/// Backoff before the next retry: honor `retry-after` (seconds, capped) when
/// present, else exponential from 250ms.
fn retry_delay(attempt: u32, headers: &reqwest::header::HeaderMap) -> Duration {
    if let Some(secs) = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(secs.min(30));
    }
    Duration::from_millis(250u64.saturating_mul(1u64 << attempt.min(5)))
}

fn log_input_transformations(transformations: &serde_json::Value) {
    for entry in transformations.as_array().into_iter().flatten() {
        let kind = entry["type"].as_str().unwrap_or_default();
        let reason = entry["reason"].as_str().unwrap_or_default();
        if !matches!(
            (kind, reason),
            (
                "thinking_dropped" | "thinking_mismatch_allowed",
                "prefix_binding_mismatch"
            ) | (
                "thinking_dropped",
                "model_binding_mismatch" | "organization_binding_mismatch"
            )
        ) {
            continue;
        }
        // Only log structural paths. Unknown fields can contain request data.
        let path = entry["path"].as_str().unwrap_or_default();
        if let ["messages", message, "content", block] =
            path.split('.').collect::<Vec<_>>().as_slice()
            && let (Ok(message), Ok(block)) = (message.parse::<usize>(), block.parse::<usize>())
        {
            tracing::warn!(r#type = kind, path = %format_args!("messages.{message}.content.{block}"), reason,
                "Anthropic transformed saved thinking");
        }
    }
}

/// The `error.message` of an Anthropic error body. Read only to adapt the
/// request; it never reaches an error, a log or the model (§D10).
fn anthropic_error_detail(body: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()?
        .pointer("/error/message")?
        .as_str()
        .map(str::to_owned)
}

/// Build a client-safe error string using known error types and fixed hints.
fn anthropic_error_message(status: u16, body: &str) -> String {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: ErrorDetail,
    }
    #[derive(Deserialize)]
    struct ErrorDetail {
        #[serde(rename = "type", default)]
        kind: String,
        #[serde(default)]
        message: String,
    }

    let Ok(parsed) = serde_json::from_str::<ErrorBody>(body) else {
        return format!("Anthropic API error {status}");
    };
    let kind = match parsed.error.kind.as_str() {
        kind @ ("invalid_request_error"
        | "authentication_error"
        | "billing_error"
        | "permission_error"
        | "not_found_error"
        | "request_too_large"
        | "rate_limit_error"
        | "api_error"
        | "overloaded_error"
        | "timeout_error") => kind,
        _ => "unknown",
    };
    let hint = if parsed
        .error
        .message
        .contains("bound to a different conversation")
    {
        " (a saved reasoning block no longer matches this conversation)"
    } else {
        ""
    };
    format!("Anthropic API error {status} (type={kind}){hint}")
}
