//! OpenAI-compatible provider for Snout.
//!
//! Implements the Agenkit `Provider` trait against any
//! `/v1/chat/completions` endpoint — OpenAI itself, or compatible gateways
//! (OpenRouter, Together, Groq, Fireworks, Ollama, vLLM, LM Studio, ...) — by
//! pointing [`OpenAiProvider::with_base_url`] at the target.
//!
//! ```no_run
//! use snout::server::{Agenkit};
//! use snout_oai::OpenAiProvider;
//! use snout_core::ModelRef;
//!
//! let agenkit = Agenkit::builder()
//!     // Credentials are read from OPENAI_API_KEY — server-only (§D10).
//!     .provider(OpenAiProvider::from_env("openai").expect("OPENAI_API_KEY"))
//!     .default_model("openai/gpt-4o-mini")
//!     // ...or any open-weight model behind a gateway the registry doesn't index:
//!     //   .default_model(ModelRef::new("openrouter/qwen/qwen3"))
//!     .build()
//!     .unwrap();
//! # let _ = (agenkit, ModelRef::new("x/y"));
//! ```
//!
//! Supports the full Agenkit contract: text + native **SSE streaming**,
//! schema-constrained **structured output** (strict `json_schema`), function
//! tools, and usage. Provider credentials live only in the `Authorization`
//! header and are never echoed in errors (§D10).
#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]

mod decisions;
mod model_source;
pub use model_source::GeminiModelSource;
mod thought_summary;
mod wire;

use std::time::Duration;

use futures::StreamExt;
use serde::Deserialize;
use snout::server::{
    BoxFuture, BoxStream, GenerateRequest, GenerateResponse, Provider, ProviderCapabilities,
    ProviderContext, ProviderCredential, StreamChunk,
};
use snout_core::{AgenkitError, AgenkitResult, ModelRef, ProviderFailure, SseFraming, ToolNameMap};
use tokio::sync::mpsc::UnboundedSender;
use tokio_stream::wrappers::UnboundedReceiverStream;

use wire::{ChatRequest, ChatResponse, StreamEvent};

pub use decisions::DecisionFormat;

/// The default OpenAI API base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// Google's OpenAI-compatible Gemini API endpoint.
pub const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";

/// Default number of retries on transient failures (429 / 5xx / network).
const DEFAULT_MAX_RETRIES: u32 = 2;

/// Which output-token-limit field a Chat Completions request sends.
///
/// OpenAI's o-series / gpt-5-class models reject the legacy `max_tokens` and
/// require `max_completion_tokens`; most compatible gateways still want
/// `max_tokens`. The provider picks the right one automatically by base URL
/// (see [`OpenAiProvider::with_max_tokens_param`] to override).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaxTokensParam {
    /// Send legacy `max_tokens` (broad gateway compatibility).
    MaxTokens,
    /// Send `max_completion_tokens` (required by newer OpenAI models).
    MaxCompletionTokens,
}

/// Which reasoning-request field a Chat Completions request sends when a
/// [`ThinkingLevel`](snout_core::ThinkingLevel) is set for a
/// reasoning-capable model (per the registry).
///
/// OpenAI and most compatible gateways take a `reasoning_effort` string;
/// DashScope (Alibaba Cloud Model Studio / Qwen3) takes an `enable_thinking`
/// boolean for toggle-only models. Newer models can advertise effort levels
/// in the model registry. Default is
/// [`ThinkingParam::ReasoningEffort`]; `QwenProvider` overrides (see
/// [`OpenAiProvider::with_thinking_param`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThinkingParam {
    /// Send the selected `reasoning_effort`.
    ReasoningEffort,
    /// Send `enable_thinking: true` for toggle-only models and
    /// `reasoning_effort` when the model advertises levels. `Off` omits the
    /// field, preserving the endpoint's default; an explicit
    /// `enable_thinking: false` can ride `provider_options`.
    EnableThinking,
}

/// A provider backed by an OpenAI-compatible `/v1/chat/completions` endpoint.
#[derive(Clone)]
pub struct OpenAiProvider {
    alias: String,
    credential: ProviderCredential,
    base_url: String,
    organization: Option<String>,
    gemini_tool_signatures: bool,
    decisions_endpoint: Option<(String, DecisionFormat)>,
    /// Use native strict `json_schema` structured output (vs `json_object`).
    strict_schema: bool,
    /// Which output-token field to send; `None` auto-derives from `base_url`.
    max_tokens_param: Option<MaxTokensParam>,
    /// Which reasoning-request field to send for a requested thinking level.
    thinking_param: ThinkingParam,
    /// Total timeout for a non-streaming request.
    request_timeout: Option<Duration>,
    /// Retries on transient failures (429 / 5xx / network errors).
    max_retries: u32,
    http: reqwest::Client,
}

// Hand-rolled so the credential never lands in logs or panic messages (§D10).
// `ProviderCredential` redacts itself; this also keeps the `reqwest::Client`
// noise out. (Previously `Debug` was omitted entirely to avoid key leaks.)
impl std::fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("alias", &self.alias)
            .field("base_url", &self.base_url)
            .field("organization", &self.organization)
            .field("credential", &self.credential)
            .finish()
    }
}

impl OpenAiProvider {
    /// A provider serving `alias`, authenticating with `api_key`, against the
    /// default OpenAI base URL.
    pub fn new(alias: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            alias: alias.into(),
            credential: ProviderCredential::api_key(api_key),
            base_url: DEFAULT_BASE_URL.to_string(),
            organization: None,
            gemini_tool_signatures: false,
            decisions_endpoint: None,
            strict_schema: true,
            max_tokens_param: None,
            thinking_param: ThinkingParam::ReasoningEffort,
            request_timeout: None,
            max_retries: DEFAULT_MAX_RETRIES,
            // A connect timeout only on the shared client: an unreachable
            // endpoint fails fast. The request timeout covers the response
            // headers for SSE and the whole request for non-streaming calls.
            // Use `with_http_client` for finer transport control.
            http: snout::server::http_client_builder()
                .connect_timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
        }
    }

    /// Configure the shared Chat Completions adapter for Gemini.
    pub fn gemini(api_key: impl Into<String>) -> Self {
        Self {
            gemini_tool_signatures: true,
            ..Self::new("gemini", api_key).with_base_url(GEMINI_BASE_URL)
        }
    }

    /// Build from the environment: `OPENAI_API_KEY` (required) and optionally
    /// `OPENAI_BASE_URL`. Credentials never enter app code or client bundles.
    pub fn from_env(alias: impl Into<String>) -> AgenkitResult<Self> {
        let api_key = std::env::var("OPENAI_API_KEY")
            .map_err(|_| AgenkitError::config("OPENAI_API_KEY is not set"))?;
        let mut provider = Self::new(alias, api_key);
        if let Ok(base_url) = std::env::var("OPENAI_BASE_URL") {
            provider.base_url = base_url;
        }
        Ok(provider)
    }

    /// Point at a compatible endpoint (e.g. `https://openrouter.ai/api/v1`).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Set the full Decisions URL and wire format independently of chat.
    pub fn with_decisions_endpoint(
        mut self,
        url: impl Into<String>,
        format: DecisionFormat,
    ) -> Self {
        self.decisions_endpoint = Some((url.into(), format));
        self
    }

    /// Set the `OpenAI-Organization` header.
    pub fn with_organization(mut self, organization: impl Into<String>) -> Self {
        self.organization = Some(organization.into());
        self
    }

    /// Toggle native strict `json_schema` structured output. Disable for
    /// endpoints/models that don't support it (falls back to `json_object`).
    pub fn with_strict_schema(mut self, strict: bool) -> Self {
        self.strict_schema = strict;
        self
    }

    /// Force which output-token field is sent, overriding base-URL detection.
    pub fn with_max_tokens_param(mut self, param: MaxTokensParam) -> Self {
        self.max_tokens_param = Some(param);
        self
    }

    /// Which reasoning-request field a thinking level maps to (default
    /// [`ThinkingParam::ReasoningEffort`]; DashScope endpoints want
    /// [`ThinkingParam::EnableThinking`]).
    pub fn with_thinking_param(mut self, param: ThinkingParam) -> Self {
        self.thinking_param = param;
        self
    }

    /// Cap the time of a non-streaming request or of opening a stream. Once
    /// a stream starts, this does not limit its total duration. Unset, a
    /// request may take as long as the model needs.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = Some(timeout);
        self
    }

    /// Retries on transient failures (429 / 5xx / network errors). `0` disables.
    pub fn with_max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }

    /// Use a pre-configured `reqwest::Client` (timeouts, proxy, ...).
    pub fn with_http_client(mut self, http: reqwest::Client) -> Self {
        self.http = http;
        self
    }

    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    fn gemini_compatibility(&self) -> bool {
        self.gemini_tool_signatures || self.base_url.trim_end_matches('/') == GEMINI_BASE_URL
    }

    fn tool_replay_scope(&self, model: &ModelRef) -> Option<String> {
        if !self.gemini_compatibility() {
            return None;
        }
        let key = match &self.credential {
            ProviderCredential::ApiKey(key) | ProviderCredential::Bearer(key) => key,
            _ => return None,
        };
        // Bind private replay state to the same destination, model and credential.
        // Only the digest is persisted. A BYOK or destination change drops the state.
        let key_digest = snout_primitives::sha256_hex(key.expose().as_bytes());
        let scope = format!("gemini\0{}\0{model}\0{key_digest}", self.endpoint());
        Some(snout_primitives::sha256_hex(scope.as_bytes()))
    }

    /// The output-token field to send: an explicit override, else
    /// `max_completion_tokens` for the official OpenAI host and the legacy
    /// `max_tokens` for any other (gateway) base URL. (Newer OpenAI models
    /// require `max_completion_tokens`; most gateways still want `max_tokens`.)
    fn max_tokens_param(&self) -> MaxTokensParam {
        self.max_tokens_param.unwrap_or_else(|| {
            if self.base_url.contains("api.openai.com") {
                MaxTokensParam::MaxCompletionTokens
            } else {
                MaxTokensParam::MaxTokens
            }
        })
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

    fn post(&self, wire: &ChatRequest, timeout: Option<Duration>) -> reqwest::RequestBuilder {
        let mut builder = self.http.post(self.endpoint()).json(wire);
        // OpenAI-compatible endpoints authenticate via `Authorization: Bearer` —
        // both a static key and an OAuth access token (W6.3) use it.
        builder = match &self.credential {
            ProviderCredential::ApiKey(s) | ProviderCredential::Bearer(s) => {
                builder.bearer_auth(s.expose())
            }
            // `ProviderCredential` is non_exhaustive: an unmappable scheme is sent
            // unauthenticated and fails server-side (401), redacted like any error.
            _ => builder,
        };
        if let Some(organization) = &self.organization {
            builder = builder.header("OpenAI-Organization", organization);
        }
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        builder
    }

    /// POST with retry on transient failures (429 / 5xx / network errors),
    /// returning the successful response. `timeout` caps each attempt (set only
    /// for non-streaming calls). On a terminal non-2xx, the error carries only
    /// the stable status/type, never the body message (§D10).
    async fn send_with_retry(
        &self,
        wire: &ChatRequest,
        timeout: Option<Duration>,
    ) -> AgenkitResult<reqwest::Response> {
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
                    return Err(AgenkitError::classified_provider(
                        ProviderFailure::from_http_status(status),
                        openai_error_message(status, &body),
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
                    return Err(AgenkitError::provider_failure(failure));
                }
            }
        }
    }

    async fn chat(&self, request: GenerateRequest) -> AgenkitResult<GenerateResponse> {
        let names = ToolNameMap::from_descriptors(&request.tools);
        let scope = self.tool_replay_scope(&request.model);
        let wire = ChatRequest::from_agenkit(
            &request,
            false,
            self.strict_schema,
            self.max_tokens_param(),
            self.thinking_param,
            scope.as_deref(),
        )?;
        let response = self.send_with_retry(&wire, self.request_timeout).await?;
        let body = response.text().await.map_err(|err| {
            AgenkitError::provider(format!("reading response body failed: {err}"))
        })?;
        serde_json::from_str::<ChatResponse>(&body)
            .map_err(|err| AgenkitError::provider(format!("invalid response shape: {err}")))?
            .into_agenkit(&names, scope.as_deref())
    }

    /// Read the SSE stream into `tx`, forwarding text deltas and accumulating
    /// tool-call fragments by call identity.
    async fn stream_into(
        &self,
        request: GenerateRequest,
        tx: UnboundedSender<AgenkitResult<StreamChunk>>,
    ) -> AgenkitResult<()> {
        let names = ToolNameMap::from_descriptors(&request.tools);
        let scope = self.tool_replay_scope(&request.model);
        let wire = ChatRequest::from_agenkit(
            &request,
            true,
            self.strict_schema,
            self.max_tokens_param(),
            self.thinking_param,
            scope.as_deref(),
        )?;
        // A set timeout bounds the time before the response opens without
        // cutting off an active stream. Expiry can mean the request reached
        // the provider.
        let opening = self.send_with_retry(&wire, None);
        let response = match self.request_timeout {
            Some(timeout) => tokio::time::timeout(timeout, opening)
                .await
                .map_err(|_| AgenkitError::provider_failure(ProviderFailure::RequestTimedOut))??,
            None => opening.await?,
        };
        let thought_summaries = self.gemini_compatibility()
            && wire
                .extra
                .get("extra_body")
                .and_then(|extra| extra.pointer("/google/thinking_config/include_thoughts"))
                == Some(&serde_json::Value::Bool(true));

        // `SseFraming` buffers raw bytes and yields whole events; tool-call
        // fragments (and any reasoning text) accumulate across events until
        // `[DONE]` / EOF.
        let mut bytes = response.bytes_stream();
        let mut framing = SseFraming::new();
        let mut state = StreamState {
            summaries: thought_summaries.then(thought_summary::Summary::default),
            streaming_tools: request
                .tools
                .iter()
                .filter(|tool| tool.stream_input)
                .map(|tool| (names.wire(&tool.id), tool.id.clone()))
                .collect(),
            ..StreamState::default()
        };

        while let Some(chunk) = bytes.next().await {
            let chunk = chunk
                .map_err(|_| AgenkitError::provider_failure(ProviderFailure::StreamInterrupted))?;
            for data in framing.push(&chunk) {
                if handle_event(&data, &mut state, &tx)? {
                    return state.finish(&tx, &names, scope.as_deref());
                }
            }
        }
        // A gateway that closes the body right after the last `data:` (no
        // terminating blank line and no `[DONE]`): flush the buffered event.
        if let Some(data) = framing.flush() {
            handle_event(&data, &mut state, &tx)?;
        }
        state.finish(&tx, &names, scope.as_deref())
    }
}

#[derive(Default)]
struct StreamState {
    tools: Vec<ToolAccumulator>,
    streaming_tools: std::collections::BTreeMap<String, String>,
    thinking: String,
    summaries: Option<thought_summary::Summary>,
    in_thought: bool,
    finished: bool,
}

impl StreamState {
    fn finish(
        mut self,
        tx: &UnboundedSender<AgenkitResult<StreamChunk>>,
        names: &ToolNameMap,
        scope: Option<&str>,
    ) -> AgenkitResult<()> {
        if !self.finished {
            return Err(AgenkitError::provider_failure(
                ProviderFailure::StreamInterrupted,
            ));
        }
        finish_thought_summary(&mut self.summaries, tx);
        emit_thinking(self.thinking, tx);
        emit_tool_calls(self.tools, tx, names, scope)
    }
}

/// Apply one decoded SSE event payload (its joined `data:` fields) to the
/// in-progress tool accumulators and the chunk stream. Returns `true` on the
/// terminal `[DONE]` sentinel. Transport framing is handled by
/// [`snout_core::SseFraming`].
fn handle_event(
    data: &str,
    state: &mut StreamState,
    tx: &UnboundedSender<AgenkitResult<StreamChunk>>,
) -> AgenkitResult<bool> {
    let data = data.trim();
    if data == "[DONE]" {
        state.finished = true;
        return Ok(true);
    }
    if !data.is_empty() && data != "ping" {
        let event = serde_json::from_str::<StreamEvent>(data)
            .map_err(|_| AgenkitError::provider_failure(ProviderFailure::InvalidResponse))?;
        if let Some(error) = event.error {
            return Err(AgenkitError::provider_failure(
                ProviderFailure::from_stream_error(&error.kind),
            ));
        }
        apply_event(event, state, tx)?;
    }
    Ok(false)
}

/// Apply one decoded stream event: forward text deltas, accumulate reasoning and
/// tool-call fragments, and forward usage.
fn apply_event(
    event: StreamEvent,
    state: &mut StreamState,
    tx: &UnboundedSender<AgenkitResult<StreamChunk>>,
) -> AgenkitResult<()> {
    // Single completion only: the runtime never requests `n > 1`, and the neutral
    // `StreamChunk` model has no choice dimension. Process only the first choice —
    // iterating all of them would mix unrelated text and tool-call fragments.
    if let Some(choice) = event.choices.into_iter().next() {
        wire::validate_stream_finish(choice.finish_reason.as_deref())?;
        if state.finished && !choice.delta.tool_calls.is_empty() {
            return Err(AgenkitError::provider_failure(
                ProviderFailure::InvalidResponse,
            ));
        }
        state.finished |= choice.finish_reason.is_some();
        if let Some(reasoning) = choice.delta.reasoning_content {
            state.thinking.push_str(&reasoning);
        }
        if let Some(content) = choice.delta.content
            && !content.is_empty()
        {
            if choice
                .delta
                .extra_content
                .pointer("/google/thought")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                state.in_thought = true;
                if let Some(summary) = state
                    .summaries
                    .as_mut()
                    .and_then(|summary| summary.push(&content))
                {
                    let _ = tx.send(Ok(StreamChunk::ThoughtSummary(summary)));
                }
            } else {
                let after_summary = std::mem::take(&mut state.in_thought);
                finish_thought_summary(&mut state.summaries, tx);
                let content = if after_summary {
                    content
                        .trim_start()
                        .strip_prefix("</thought>")
                        .map(str::to_owned)
                        .unwrap_or(content)
                } else {
                    content
                };
                if !content.is_empty() {
                    let _ = tx.send(Ok(StreamChunk::Text(content)));
                }
            }
        }
        for delta in choice.delta.tool_calls {
            let call = accumulate_tool_call(&mut state.tools, delta)?;
            if !call.id.is_empty()
                && let Some(tool) = state.streaming_tools.get(&call.name)
            {
                if call.streamed.is_none() {
                    let _ = tx.send(Ok(StreamChunk::ToolInputStarted {
                        id: call.id.clone(),
                        tool: tool.clone(),
                    }));
                }
                let offset = call.streamed.unwrap_or_default();
                if call.arguments.len() > offset {
                    let _ = tx.send(Ok(StreamChunk::ToolInputDelta {
                        id: call.id.clone(),
                        partial_json: call.arguments[offset..].to_owned(),
                    }));
                }
                call.streamed = Some(call.arguments.len());
            }
        }
    }
    if let Some(usage) = event.usage {
        let _ = tx.send(Ok(StreamChunk::Usage(usage.into_usage())));
    }
    Ok(())
}

/// Whether a non-2xx status is worth retrying: rate limits and server errors.
fn is_retryable_status(status: u16) -> bool {
    status == 429 || status >= 500
}

/// Backoff before the next retry: honor `Retry-After` (seconds, capped) when
/// present, otherwise exponential from 250ms (250ms, 500ms, 1s, ...).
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

impl Provider for OpenAiProvider {
    fn id(&self) -> &str {
        &self.alias
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::all()
    }

    fn generate<'a>(
        &'a self,
        request: GenerateRequest,
        cx: &'a ProviderContext,
    ) -> BoxFuture<'a, AgenkitResult<GenerateResponse>> {
        let provider = self.effective(cx);
        Box::pin(async move { provider.chat(request).await })
    }

    fn decide<'a>(
        &'a self,
        request: &'a snout_core::DecisionRequest,
        cx: &'a ProviderContext,
    ) -> BoxFuture<'a, AgenkitResult<snout_core::DecisionResponse>> {
        let provider = self.effective(cx);
        Box::pin(async move { provider.request_decision(request).await })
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

#[derive(Default)]
struct ToolAccumulator {
    index: Option<u32>,
    id: String,
    name: String,
    arguments: String,
    signature: Option<String>,
    streamed: Option<usize>,
}

fn accumulate_tool_call(
    tools: &mut Vec<ToolAccumulator>,
    delta: wire::StreamToolCallDelta,
) -> AgenkitResult<&mut ToolAccumulator> {
    let id = delta.id.filter(|id| !id.is_empty());
    let by_id = id
        .as_deref()
        .and_then(|id| tools.iter().position(|call| call.id == id));
    let slot = if let Some(slot) = by_id {
        Some(slot)
    } else if let Some(index) = delta.index {
        // A new id identifies a new call, even if the endpoint reuses an index.
        // Without an id, a fragment must have an unambiguous index.
        let mut matches = tools
            .iter()
            .enumerate()
            .filter(|(_, call)| call.index == Some(index) && (id.is_none() || call.id.is_empty()));
        let slot = matches.next().map(|(slot, _)| slot);
        if matches.next().is_some() {
            return Err(AgenkitError::classified_provider(
                ProviderFailure::InvalidResponse,
                "OpenAI-compatible endpoint returned an ambiguous tool-call index",
            ));
        }
        slot
    } else if id.is_some() {
        None
    } else {
        return Err(AgenkitError::classified_provider(
            ProviderFailure::InvalidResponse,
            "OpenAI-compatible endpoint returned a tool call without an index or id",
        ));
    };
    let slot = slot.unwrap_or_else(|| {
        let slot = tools.len();
        tools.push(ToolAccumulator::default());
        slot
    });
    let call = &mut tools[slot];
    if matches!((call.index, delta.index), (Some(previous), Some(index)) if previous != index) {
        return Err(AgenkitError::provider_failure(
            ProviderFailure::InvalidResponse,
        ));
    }
    call.index = call.index.or(delta.index);
    if let Some(id) = id {
        call.id = id;
    }
    if call.signature.is_none() {
        call.signature = wire::thought_signature(&delta.extra_content).map(str::to_owned);
    }
    if let Some(function) = delta.function {
        // Some gateways emit empty ids and names on continuation fragments.
        if let Some(name) = function.name.filter(|name| !name.is_empty()) {
            if !call.name.is_empty() && call.name != name {
                return Err(AgenkitError::provider_failure(
                    ProviderFailure::InvalidResponse,
                ));
            }
            call.name = name;
        }
        if let Some(arguments) = function.arguments {
            call.arguments.push_str(&arguments);
        }
    }
    Ok(call)
}

fn emit_thinking(thinking: String, tx: &UnboundedSender<AgenkitResult<StreamChunk>>) {
    if !thinking.is_empty() {
        let _ = tx.send(Ok(StreamChunk::Thinking {
            text: thinking,
            signature: None,
        }));
    }
}

fn finish_thought_summary(
    summaries: &mut Option<thought_summary::Summary>,
    tx: &UnboundedSender<AgenkitResult<StreamChunk>>,
) {
    if let Some(summary) = summaries
        .as_mut()
        .and_then(thought_summary::Summary::finish)
    {
        let _ = tx.send(Ok(StreamChunk::ThoughtSummary(summary)));
    }
}

fn emit_tool_calls(
    mut tools: Vec<ToolAccumulator>,
    tx: &UnboundedSender<AgenkitResult<StreamChunk>>,
    names: &ToolNameMap,
    scope: Option<&str>,
) -> AgenkitResult<()> {
    if tools.iter().all(|call| call.index.is_some()) {
        tools.sort_by_key(|call| call.index);
    }
    let calls = tools
        .into_iter()
        .map(|call| {
            if call.name.is_empty() || call.id.is_empty() {
                return Err(AgenkitError::provider_failure(
                    ProviderFailure::InvalidResponse,
                ));
            }
            let tool = wire::tool_call(call.id, names.resolve(&call.name), &call.arguments);
            Ok(wire::with_tool_signature(tool, scope, call.signature))
        })
        .collect::<AgenkitResult<Vec<_>>>()?;
    for call in calls {
        let _ = tx.send(Ok(StreamChunk::ToolCall(call)));
    }
    Ok(())
}

/// Build a client-safe error string from an OpenAI error body. Deliberately
/// surfaces only the stable status/type — never the free-form message, which
/// can echo a masked key on a 401 (§D10).
fn openai_error_message(status: u16, body: &str) -> String {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: ErrorDetail,
    }
    #[derive(Deserialize)]
    struct ErrorDetail {
        #[serde(rename = "type", default)]
        kind: Option<String>,
    }

    match serde_json::from_str::<ErrorBody>(body) {
        Ok(parsed) => format!(
            "OpenAI API error {status} (type={})",
            parsed.error.kind.as_deref().unwrap_or("unknown")
        ),
        Err(_) => format!("OpenAI API error {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_body_does_not_echo_the_message() {
        let body = r#"{"error":{"message":"Incorrect API key provided: sk-proj-LEAK","type":"invalid_request_error","code":"invalid_api_key"}}"#;
        let rendered = openai_error_message(401, body);
        assert!(rendered.contains("type=invalid_request_error"));
        assert!(!rendered.contains("sk-proj-LEAK"));
    }

    fn drain_text(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgenkitResult<StreamChunk>>,
    ) -> String {
        let mut text = String::new();
        while let Ok(Ok(StreamChunk::Text(fragment))) = rx.try_recv() {
            text.push_str(&fragment);
        }
        text
    }

    #[test]
    fn buffered_lines_reassemble_a_codepoint_split_across_chunks() {
        // Two SSE events (blank-line delimited, per spec) whose JSON content
        // carries multi-byte chars ("café", "naïve 🚀"), fed as a byte stream
        // re-sliced at arbitrary boundaries — including mid multi-byte char.
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"café \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"naïve 🚀\"}}]}\n\n",
            "data: [DONE]\n\n",
        )
        .as_bytes();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = StreamState::default();
        let mut framing = SseFraming::new();
        // Drive the buffering loop from `stream_into`, chunking every 3 bytes so
        // multi-byte sequences straddle chunk boundaries.
        let mut done = false;
        for chunk in sse.chunks(3) {
            for data in framing.push(chunk) {
                if handle_event(&data, &mut state, &tx).unwrap() {
                    done = true;
                }
            }
        }
        assert!(done, "should have seen [DONE]");
        assert_eq!(drain_text(&mut rx), "café naïve 🚀");
    }

    #[test]
    fn multi_line_data_fields_are_joined_before_parsing() {
        // A spec-conformant gateway split one JSON payload across two `data:`
        // lines; they must join with `\n` and parse as a single event.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = StreamState::default();
        let mut framing = SseFraming::new();
        for data in
            framing.push(b"data: {\"choices\":[{\"delta\":\ndata: {\"content\":\"joined\"}}]}\n\n")
        {
            handle_event(&data, &mut state, &tx).unwrap();
        }
        assert_eq!(drain_text(&mut rx), "joined");
    }

    #[test]
    fn trailing_event_without_blank_line_is_flushed() {
        // A final `data:` event with no terminating blank line and no `[DONE]`.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = StreamState::default();
        let mut framing = SseFraming::new();
        for data in framing.push(br#"data: {"choices":[{"delta":{"content":"last"}}]}"#) {
            handle_event(&data, &mut state, &tx).unwrap();
        }
        if let Some(data) = framing.flush() {
            handle_event(&data, &mut state, &tx).unwrap();
        }
        assert_eq!(drain_text(&mut rx), "last");
    }

    #[test]
    fn streams_arguments_only_for_an_opted_in_tool() {
        let mut write = snout_core::ToolDescriptor::new("write.document", "Write a document");
        write.stream_input = true;
        let ordinary = snout_core::ToolDescriptor::new("lookup", "Look up a document");
        let names = ToolNameMap::from_descriptors(&[write, ordinary]);
        let name = names.wire("write.document");
        let mut state = StreamState {
            streaming_tools: [(name.clone(), "write.document".to_owned())].into(),
            ..Default::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for delta in [
            serde_json::json!({"index":0,"function":{"arguments":r#"{"text":"#}}),
            serde_json::json!({"index":1,"id":"ordinary","function":{"name":"lookup","arguments":"{}"}}),
            serde_json::json!({"index":0,"id":"write","function":{"name":name,"arguments":r#""hello""#}}),
            serde_json::json!({"index":0,"function":{"arguments":"}"}}),
        ] {
            let frame = serde_json::json!({"choices":[{"delta":{"tool_calls":[delta]}}]});
            handle_event(&frame.to_string(), &mut state, &tx).unwrap();
        }
        assert!(matches!(rx.try_recv().unwrap().unwrap(),
            StreamChunk::ToolInputStarted { id, tool } if id == "write" && tool == "write.document"));
        for expected in [r#"{"text":"hello""#, "}"] {
            assert!(matches!(rx.try_recv().unwrap().unwrap(),
                StreamChunk::ToolInputDelta { id, partial_json } if id == "write" && partial_json == expected));
        }
        assert!(rx.try_recv().is_err());
        assert!(handle_event("[DONE]", &mut state, &tx).unwrap());
        state.finish(&tx, &names, None).unwrap();
        assert!(
            matches!(rx.try_recv().unwrap().unwrap(), StreamChunk::ToolCall(call)
            if call.id == "write" && call.args == serde_json::json!({"text":"hello"}))
        );
        assert!(
            matches!(rx.try_recv().unwrap().unwrap(), StreamChunk::ToolCall(call)
            if call.id == "ordinary" && call.args == serde_json::json!({}))
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn empty_tool_arguments_default_to_object_not_null() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tools = vec![ToolAccumulator {
            id: "call_1".to_string(),
            name: "now".to_string(),
            ..ToolAccumulator::default()
        }];
        emit_tool_calls(tools, &tx, &ToolNameMap::default(), None).unwrap();
        let Ok(StreamChunk::ToolCall(call)) = rx.try_recv().unwrap() else {
            panic!("expected a tool call");
        };
        assert_eq!(call.args, serde_json::json!({}));
    }

    #[test]
    fn streamed_tool_name_is_mapped_back_to_the_original_id() {
        // The model replies with the sanitized name; the reverse map restores
        // the original tool id so dispatch finds the real tool.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tools = vec![ToolAccumulator {
            id: "call_1".to_string(),
            name: "weather_lookup".to_string(),
            arguments: "{}".to_string(),
            ..ToolAccumulator::default()
        }];
        let names = ToolNameMap::from_descriptors(&[snout_core::ToolDescriptor::new(
            "weather.lookup",
            "w",
        )]);
        emit_tool_calls(tools, &tx, &names, None).unwrap();
        let Ok(StreamChunk::ToolCall(call)) = rx.try_recv().unwrap() else {
            panic!("expected a tool call");
        };
        assert_eq!(call.tool_id, "weather.lookup");
    }

    #[test]
    fn malformed_tool_arguments_become_a_call_the_model_can_retry_without_the_payload() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tools = vec![
            ToolAccumulator {
                id: "first".to_owned(),
                name: "now".to_owned(),
                ..ToolAccumulator::default()
            },
            ToolAccumulator {
                id: "second".to_owned(),
                name: "read".to_owned(),
                arguments: r#"{"path":"private-fixture"}{"path":"other"}"#.to_owned(),
                ..ToolAccumulator::default()
            },
        ];
        emit_tool_calls(tools, &tx, &ToolNameMap::default(), None).unwrap();
        let mut calls = Vec::new();
        while let Ok(Ok(StreamChunk::ToolCall(call))) = rx.try_recv() {
            calls.push(call);
        }
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].malformed_arguments(), None);
        let reason = calls[1].malformed_arguments().unwrap();
        assert!(reason.contains("column"), "{reason}");
        assert!(!reason.contains("private-fixture"));
        assert_eq!(calls[1].args, serde_json::json!({}));
        assert_eq!(calls[1].tool_id, "read");
    }

    #[test]
    fn retry_delay_honors_retry_after_then_falls_back_to_exponential() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "2".parse().unwrap());
        assert_eq!(retry_delay(0, &headers), Duration::from_secs(2));

        let empty = reqwest::header::HeaderMap::new();
        assert_eq!(retry_delay(0, &empty), Duration::from_millis(250));
        assert_eq!(retry_delay(1, &empty), Duration::from_millis(500));
        assert_eq!(retry_delay(2, &empty), Duration::from_millis(1000));
    }

    #[test]
    fn only_rate_limit_and_server_errors_are_retryable() {
        assert!(is_retryable_status(429));
        assert!(is_retryable_status(500));
        assert!(is_retryable_status(503));
        assert!(!is_retryable_status(400));
        assert!(!is_retryable_status(401));
    }
}
