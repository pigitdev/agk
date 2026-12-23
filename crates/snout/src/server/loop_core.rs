//! Shared model↔tool **loop primitives** used by BOTH the single-shot typed
//! agent loop ([`run_loop`](super::agent)) and the long-lived conversational
//! runtime ([`AgentLoop`](super::runtime)).
//!
//! The two loops differ in *lifecycle* (one typed `input → output` run vs. a
//! persistent conversation) and in *termination* (structured output vs. idle /
//! steering) — but a single **step** is identical: build the request, call the
//! model (emitting the request/response trace + token usage), then dispatch the
//! tool batch (allowlist, `before_tool_call` hook, execute, feed back). Those
//! mechanics live here once, parameterized by a [`LoopObserver`] so each loop
//! projects the same step onto its own surface: the typed run emits only
//! `agk.trace` events ([`TraceObserver`]); the runtime emits the
//! [`AgentEvent`](super::runtime::AgentEvent) firehose *and* the same trace (its
//! observer wraps a [`TraceObserver`]) — which is how conversational turns get
//! cost/usage metering, closing the formerly-duplicated loops.

use std::sync::{Arc, Mutex};
use tracing::Instrument as _;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use serde_json::Value;
use snout_core::{
    AgenkitError, AgenkitResult, Content, ContentPart, Message, ModelRef, StepId, StepKind,
    StepStatus, ToolCall, ToolFileChange, Usage, events,
};

use super::agenkit::AgenkitInner;
use super::artifact::{ArtifactDispatch, Artifacts};
use super::code_mode::{CODE_MODE_TOOL_ID, CodeModeBroker};
use super::context::AiContext;
use super::provider::{
    FinishReason, GenerateRequest, GenerateResponse, Provider, ProviderContext, StreamChunk,
};
use super::run::RunState;
use super::runtime::AbortHandle;

/// A `before_tool_call` hook's decision for one tool call (L3). Mirrors the
/// (parked) WIT `hook-decision` so the extension world projects onto it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ToolDecision {
    /// Run the tool with its requested arguments.
    Proceed,
    /// Don't run the tool; feed `reason` back to the model (an approval/trust
    /// gate, or a policy block).
    Block {
        /// Why the call is blocked.
        reason: String,
    },
    /// Run the tool, but with these arguments instead (e.g. inject a sandbox
    /// path, redact a field).
    ReplaceArgs {
        /// The arguments to use.
        args: serde_json::Value,
    },
}

/// One call of a tool batch, as it ended, for an `after_tool_batch` hook.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ToolEnded {
    /// The call as it ran, with any arguments a `before_tool_call` hook put
    /// in place.
    pub call: ToolCall,
    pub outcome: ToolOutcome,
    /// The files it changed, when the session captures them
    /// ([`capture_tool_file_changes`](super::AgentSessionBuilder::capture_tool_file_changes)).
    pub files: Vec<ToolFileChange>,
}

impl ToolEnded {
    /// A call that ended as `outcome`, having changed `files`.
    #[must_use]
    pub fn new(call: ToolCall, outcome: ToolOutcome, files: Vec<ToolFileChange>) -> Self {
        Self {
            call,
            outcome,
            files,
        }
    }
}

/// How a tool call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToolOutcome {
    Completed,
    /// The tool returned an error, which the model was told.
    Failed,
    /// A `before_tool_call` hook blocked it, and the model was told why.
    Blocked,
}

/// An `after_tool_batch` hook: hears every call of a batch once the batch's
/// results are saved, and is awaited before the model is asked again.
pub(crate) type ToolBatchHook = dyn for<'a> Fn(&'a [ToolEnded]) -> BoxFuture<'a, ()> + Send + Sync;

/// How the loop reacts to a tool returning an error.
#[derive(Clone, Copy)]
pub(crate) enum ToolErrorMode {
    /// Propagate it — aborts the loop. The single-shot typed run uses this: a
    /// tool error means the run as a whole failed.
    Propagate,
    /// Feed the error back to the model as the tool result so it can recover.
    /// The conversational runtime uses this: one bad call shouldn't kill a long
    /// session (it's bounded by the per-turn step budget).
    FeedBack,
}

pub(crate) type ToolCallHook =
    dyn for<'a> Fn(&'a ToolCall) -> BoxFuture<'a, ToolDecision> + Send + Sync;
pub(crate) type ToolInvocationIds = dyn Fn() -> String + Send + Sync;

#[derive(Clone, Copy, Default)]
pub(crate) struct ToolDispatchControls<'a> {
    pub before_call: Option<&'a ToolCallHook>,
    pub abort: Option<&'a AbortHandle>,
    pub invocation_ids: Option<&'a ToolInvocationIds>,
    pub capture_file_changes: bool,
    pub code_mode_tools: Option<&'a [String]>,
    /// Tokens a Code Mode result may fill before the conversation compacts;
    /// `None` when the model's window is unknown.
    pub code_mode_room: Option<u64>,
    pub parent: Option<ToolParent<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) struct ToolParent<'a> {
    pub call_id: &'a str,
    pub step: Option<&'a StepId>,
}

/// The observable points of one model↔tool step. Each loop implements only the
/// surface it has — the default no-ops let the typed run skip the
/// firehose-specific points (it propagates tool errors and has no hooks, so
/// `tool_failed`/`tool_blocked` never fire). The [`StepId`] returned by
/// `model_request`/`tool_started` is paired back into the matching
/// `model_response`/`tool_completed` so a tracer can span the call.
pub(crate) trait LoopObserver {
    /// A model request is about to go out; returns the trace step it opened.
    fn model_request(&self, _model: &ModelRef) -> Option<StepId> {
        None
    }
    /// A user-visible fragment of the assistant's answer arrived on the model's
    /// response stream (only [`run_model_step_streamed`] reports these). The
    /// assembled text still arrives whole via the response — deltas are a live
    /// view, not a substitute.
    fn assistant_delta(&self, _delta: &str) {}
    /// A provider-generated summary of the model's progress.
    fn thought_summary(&self, _summary: &str) {}
    /// The model responded (`usage` = token accounting, if the provider gave it).
    fn model_response(
        &self,
        _step: Option<StepId>,
        _model: &ModelRef,
        _usage: Option<Usage>,
        _cost_micros: Option<u64>,
    ) {
    }
    /// The conversational turn cancelled the model request.
    fn model_cancelled(&self, _step: Option<StepId>, _model: &ModelRef) {}
    /// An opted-in tool began generating its arguments.
    fn tool_input_started(&self, _id: String, _tool: String) {}
    /// A raw JSON fragment of an opted-in tool's arguments.
    fn tool_input_delta(&self, _id: String, _partial_json: String) {}
    /// A tool is about to run; returns the trace step it opened.
    fn tool_started(&self, _call: &ToolCall, _parent: Option<ToolParent<'_>>) -> Option<StepId> {
        None
    }
    /// A tool returned successfully.
    fn tool_completed(
        &self,
        _step: Option<StepId>,
        _call: &ToolCall,
        _output: &Value,
        _parent: Option<ToolParent<'_>>,
    ) {
    }
    fn tool_file_changes(&self, _call: &ToolCall, _changes: Vec<ToolFileChange>) {}
    /// A tool failed (its error is fed back to the model under [`ToolErrorMode::FeedBack`]).
    fn tool_failed(&self, _call: &ToolCall, _error: &str) {}
    /// A `before_tool_call` hook blocked a tool (its reason replaces the result).
    fn tool_blocked(&self, _call: &ToolCall, _reason: &str) {}
}

/// Call the model for one step: emit the request span, generate (reclassifying an
/// "input too long" provider error as `ContextOverflow`, W3), then emit the
/// response span with token usage. Returns the raw response; the *caller* decides
/// termination (structured output vs. idle/steer) and surfaces any assistant text.
pub(crate) async fn run_model_step(
    provider: &Arc<dyn Provider>,
    request: GenerateRequest,
    cx: &ProviderContext,
    model: &ModelRef,
    // `+ Sync`: the reference is held across the model `.await` inside a turn that
    // runs on a spawned (Send) task, so the observer must be shareable.
    observer: &(dyn LoopObserver + Sync),
    abort: Option<&AbortHandle>,
) -> AgenkitResult<GenerateResponse> {
    // RFC-122 §4.1 replay: persisted assistant artifact refs become text
    // placeholders before any wire sees them.
    let request = request.normalize_media_for_wire();
    request.ensure_media_support()?;
    request.ensure_tool_support()?;
    let metadata = request.model_info.clone();
    let span = super::spans::model_span(model, provider.id(), None);
    let step = span.in_scope(|| observer.model_request(model));
    if let Some(step) = &step {
        span.record("agk.ai.step_id", step.as_str());
    }
    let generation = provider.generate(request, cx).instrument(span.clone());
    let result = if let Some(abort) = abort {
        tokio::select! {
            biased;
            () = abort.cancelled() => {
                span.in_scope(|| observer.model_cancelled(step.clone(), model));
                Err(AgenkitError::Cancelled)
            }
            result = generation => result,
        }
    } else {
        generation.await
    }
    .map_err(super::generate::reclassify_overflow);
    super::spans::close(&span, &result);
    let response = result?;
    if let Some(usage) = response.usage {
        super::spans::record_usage(&span, &usage);
    }
    let cost_micros = response
        .usage
        .and_then(|usage| metadata.as_ref()?.pricing.as_ref()?.cost_micros(&usage));
    span.in_scope(|| observer.model_response(step, model, response.usage, cost_micros));
    Ok(response)
}

/// Call the model for one step, **streaming**: like [`run_model_step`], but
/// consumes the provider's incremental stream — reporting each user-visible text
/// fragment through [`LoopObserver::assistant_delta`] as it arrives — and then
/// assembles the same finished [`GenerateResponse`] (reasoning + text + tool
/// calls + usage) the one-shot path returns, so the caller's termination logic
/// is unchanged. A provider without native streaming degrades to a single delta
/// carrying the whole answer (§D13). The assembly mirrors the flow path's
/// `run_streamed` (`server/generate.rs`): reasoning rides the response content
/// server-side only — it is never reported as a delta (§D10).
pub(crate) async fn run_model_step_streamed(
    provider: &Arc<dyn Provider>,
    request: GenerateRequest,
    cx: &ProviderContext,
    model: &ModelRef,
    observer: &(dyn LoopObserver + Sync),
    cancelled: impl Future<Output = ()> + Send,
) -> AgenkitResult<GenerateResponse> {
    // RFC-122 §4.1 replay: persisted assistant artifact refs become text
    // placeholders before any wire sees them.
    let request = request.normalize_media_for_wire();
    request.ensure_media_support()?;
    request.ensure_tool_support()?;
    let metadata = request.model_info.clone();
    let span = super::spans::model_span(model, provider.id(), None);
    let step = span.in_scope(|| observer.model_request(model));
    if let Some(step) = &step {
        span.record("agk.ai.step_id", step.as_str());
    }

    let generate = async {
        // Honor the declared streaming capability: stream natively when supported,
        // else adapt a one-shot generation to the streaming contract (§D13).
        let mut stream = if provider.capabilities().streaming {
            provider.generate_stream(request, cx)
        } else {
            super::provider::fallback_stream(provider.as_ref(), request, cx)
        };

        let mut text = String::new();
        let mut thinking_parts: Vec<ContentPart> = Vec::new();
        let mut media_parts: Vec<ContentPart> = Vec::new();
        let mut tool_calls = Vec::new();
        let mut usage = None;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(StreamChunk::Text(delta)) => {
                    observer.assistant_delta(&delta);
                    text.push_str(&delta);
                }
                Ok(StreamChunk::Thinking { text, signature }) => {
                    thinking_parts.push(ContentPart::thinking(text, signature));
                }
                Ok(StreamChunk::ThoughtSummary(summary)) => observer.thought_summary(&summary),
                // Media rides the assembled content (RFC-122 §4.1): the caller's
                // capture rule sinks inline bytes before persist/stream. Never a
                // delta — model-side preview streaming is deferred (§4.2).
                Ok(StreamChunk::Media(media)) => media_parts.push(ContentPart::Media(media)),
                Ok(StreamChunk::ToolInputStarted { id, tool }) => {
                    observer.tool_input_started(id, tool)
                }
                Ok(StreamChunk::ToolInputDelta { id, partial_json }) => {
                    observer.tool_input_delta(id, partial_json)
                }
                Ok(StreamChunk::ToolCall(call)) => tool_calls.push(call),
                Ok(StreamChunk::Usage(reported)) => usage = Some(reported),
                // A mid-stream failure fails the step (partial text is discarded —
                // the caller's turn fails and nothing is persisted, so a consumer
                // never sees deltas confirmed by a final message).
                Err(error) => return Err(super::generate::reclassify_overflow(error)),
            }
        }
        drop(stream);

        let finish_reason = if tool_calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        };
        // Reasoning parts (if any) precede the answer text, media follows it —
        // parity with the non-streamed response shape, so replay/persistence see
        // one contract.
        let content = if thinking_parts.is_empty() && media_parts.is_empty() {
            Content::text(text)
        } else {
            let mut parts = thinking_parts;
            parts.push(ContentPart::text(text));
            parts.extend(media_parts);
            Content::from_parts(parts)
        };
        Ok(GenerateResponse {
            content,
            tool_calls,
            usage,
            finish_reason,
        })
    }
    .instrument(span.clone());
    let result = tokio::select! {
        biased;
        () = cancelled => {
            span.in_scope(|| observer.model_cancelled(step.clone(), model));
            Err(AgenkitError::Cancelled)
        },
        result = generate => result,
    };
    super::spans::close(&span, &result);
    let response = result?;
    if let Some(usage) = response.usage {
        super::spans::record_usage(&span, &usage);
    }
    let cost_micros = response
        .usage
        .and_then(|usage| metadata.as_ref()?.pricing.as_ref()?.cost_micros(&usage));
    span.in_scope(|| observer.model_response(step, model, response.usage, cost_micros));
    Ok(response)
}

/// Dispatch one assistant turn's tool calls. Records the assistant tool-request
/// message (keeping the provider protocol linkage real providers require on the
/// next request), then for each call: enforce the allowlist, run the
/// `before_tool_call` hook (block / replace), and execute — appending each tool
/// result. Returns the messages to append to the transcript. A tool error follows
/// `error_mode`. `agent_label` prefixes the allowlist-violation error (e.g.
/// ``agent `weather` `` for the typed run, `agent` for the runtime).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_tool_calls(
    inner: &Arc<AgenkitInner>,
    allowlist: &[String],
    ctx: &AiContext,
    response: &GenerateResponse,
    agent_label: &str,
    error_mode: ToolErrorMode,
    observer: &(dyn LoopObserver + Sync),
    artifacts: Option<&ArtifactDispatch>,
    controls: ToolDispatchControls<'_>,
) -> AgenkitResult<Vec<Message>> {
    let mut out = Vec::with_capacity(response.tool_calls.len() + 1);
    // The assistant's tool-request turn — kept (with any text the model emitted
    // alongside the calls) so the next request carries the protocol linkage.
    out.push(Message::assistant_tool_calls(
        response.content.clone(),
        response.tool_calls.clone(),
    ));

    for provider_call in &response.tool_calls {
        // Keep provider replay state in the transcript, outside dispatch and hooks.
        let id = controls
            .invocation_ids
            .map_or_else(|| provider_call.id.clone(), |next_id| next_id());
        let invocation = ToolCall::new(id, &provider_call.tool_id, provider_call.args.clone());
        let call = &invocation;
        // Enforce the explicit tool allowlist (§D5/§D10), then that the tool
        // exists. Both refuse to run the call; what differs is whether
        // refusing should end the run.
        //
        // `Propagate` (the typed run) keeps the hard error: a typed agent's
        // allowlist is written next to its tools, so a call outside it is a
        // programming error and failing loudly is the point.
        //
        // `FeedBack` (the runtime) tells the model instead. A chat model that
        // names a tool it was not given — because the system prompt mentions
        // one, or because the profile silently lost its tools — would
        // otherwise destroy the user's entire turn over a recoverable mistake.
        // The model can answer without it or say what it would need. The call
        // is still NOT executed, so the policy guarantee is unchanged; only the
        // blast radius shrinks. Repetition is bounded by the caller's step
        // limit.
        let refusal = if allowlist.iter().any(|id| id == &call.tool_id) {
            inner
                .tools
                .get(&call.tool_id)
                .is_none()
                .then(|| format!("tool `{}` is not registered", call.tool_id))
        } else {
            Some(format!(
                "{agent_label} called non-allowlisted tool `{}`",
                call.tool_id
            ))
        };
        // Arguments that were not valid JSON: the call never runs. A chat run
        // tells the model what was wrong so it can send the call again.
        if let Some(fault) = provider_call.malformed_arguments() {
            match error_mode {
                ToolErrorMode::Propagate => {
                    return Err(AgenkitError::provider_failure(
                        snout_core::ProviderFailure::InvalidToolArguments,
                    ));
                }
                ToolErrorMode::FeedBack => {
                    let reason = format!("the arguments were not valid JSON ({fault})");
                    observer.tool_blocked(call, &reason);
                    out.push(Message::tool_result(
                        provider_call.id.clone(),
                        serde_json::json!({
                            "error": reason,
                            "hint": "Send the call again with its arguments as one JSON object.",
                        })
                        .to_string(),
                    ));
                    continue;
                }
            }
        }
        if let Some(reason) = refusal {
            match error_mode {
                ToolErrorMode::Propagate => return Err(AgenkitError::tool_policy(reason)),
                ToolErrorMode::FeedBack => {
                    // Observed, never swallowed: a call outside the allowlist
                    // can be the visible edge of a prompt injection, so it has
                    // to stay findable in logs and traces even though the run
                    // continues.
                    tracing::warn!(
                        target: "agk.log",
                        %reason,
                        "tool call refused by policy"
                    );
                    observer.tool_blocked(call, &reason);
                    out.push(Message::tool_result(
                        provider_call.id.clone(),
                        serde_json::json!({
                            "error": reason,
                            "hint": "This tool is not available in this conversation. \
                                     Continue without it.",
                        })
                        .to_string(),
                    ));
                    continue;
                }
            }
        }
        // Both checks passed above, so the registry has it.
        let Some(tool) = inner.tools.get(&call.tool_id) else {
            continue;
        };
        let tool_span = super::spans::tool_span(&call.tool_id, None);
        let step = tool_span.in_scope(|| observer.tool_started(call, controls.parent));
        let mut nested_lifecycle = controls.parent.map(|_| NestedLifecycle {
            observer,
            call,
            active: true,
        });
        if let Some(step) = &step {
            tool_span.record("agk.ai.step_id", step.as_str());
        }

        // `before_tool_call` hook (L3): block (approval/trust gate) or replace the
        // arguments before running. Receives the full [`ToolCall`] so a policy
        // layer can correlate its decision with the invocation id (the same id
        // the `ToolStarted`/`ToolBlocked` events carry), and is async so an
        // approval gate can await a human decision. Absent on the typed run
        // (`None`).
        let decide = async {
            match controls.before_call {
                Some(hook) => hook(call).await,
                None => ToolDecision::Proceed,
            }
        };
        let decision = if let Some(abort) = controls.abort {
            tokio::select! {
                biased;
                () = abort.cancelled() => ToolDecision::Block { reason: "turn cancelled".to_owned() },
                decision = decide => decision,
            }
        } else {
            decide.await
        };

        let result_text = match decision {
            ToolDecision::Block { reason } => {
                // A policy block is a terminal outcome for the span too.
                tool_span.record("otel.status_code", "ERROR");
                tool_span.record("error.type", "blocked");
                tool_span.in_scope(|| observer.tool_blocked(call, &reason));
                if let Some(lifecycle) = nested_lifecycle.as_mut() {
                    lifecycle.active = false;
                    return Err(AgenkitError::tool_policy(reason));
                }
                serde_json::json!({ "blocked": reason }).to_string()
            }
            decision => {
                let args = match decision {
                    ToolDecision::ReplaceArgs { args } => args,
                    _ => call.args.clone(),
                };
                // A runtime with an `ArtifactSink` wired hands this call its
                // per-invocation capture surface (RFC-122 §2): the tool
                // reaches it as `ctx.artifacts()`, and every capture carries
                // the call's provenance without the tool declaring anything.
                let mut call_ctx = match artifacts {
                    Some(dispatch) => ctx.clone().with_artifacts(Artifacts::for_tool_call(
                        dispatch,
                        ctx.principal().clone(),
                        call.id.clone(),
                        call.tool_id.clone(),
                    )),
                    None => ctx.clone(),
                };
                let captured = controls
                    .capture_file_changes
                    .then(|| Arc::new(Mutex::new(Vec::new())));
                call_ctx = call_ctx.with_tool_call_id(call.id.clone());
                if let Some(changes) = &captured {
                    call_ctx = call_ctx.with_file_changes(changes.clone());
                }
                let outcome = async {
                    if call.tool_id == CODE_MODE_TOOL_ID
                        && let Some(allowed) = controls.code_mode_tools
                    {
                        // Every tool of the session but Code Mode itself. A
                        // nested call runs through this same dispatch, so the
                        // policy, hooks and approvals apply to it unchanged.
                        let names = allowed
                            .iter()
                            .filter(|id| {
                                id.as_str() != CODE_MODE_TOOL_ID
                                    && allowlist.contains(id)
                                    && inner.tools.get(id).is_some()
                            })
                            .cloned()
                            .collect::<Vec<_>>();
                        let (broker, requests) =
                            CodeModeBroker::channel(names.clone(), controls.code_mode_room);
                        return run_code_mode(
                            tool.call_json(args, call_ctx.with_code_mode_broker(broker)),
                            requests,
                            names,
                            inner,
                            ctx,
                            observer,
                            ToolDispatchControls {
                                parent: Some(ToolParent {
                                    call_id: &call.id,
                                    step: step.as_ref(),
                                }),
                                code_mode_tools: None,
                                code_mode_room: None,
                                ..controls
                            },
                        )
                        .await;
                    }
                    tool.call_json(args, call_ctx).await
                }
                .instrument(tool_span.clone())
                .await;
                if let Some(lifecycle) = nested_lifecycle.as_mut() {
                    lifecycle.active = false;
                }
                super::spans::close(&tool_span, &outcome);
                match outcome {
                    Ok(output) => {
                        tool_span.in_scope(|| {
                            observer.tool_completed(step, call, &output, controls.parent)
                        });
                        if let Some(changes) = captured
                            .and_then(|changes| {
                                changes
                                    .lock()
                                    .ok()
                                    .map(|mut changes| std::mem::take(&mut *changes))
                            })
                            .filter(|changes| !changes.is_empty())
                        {
                            observer.tool_file_changes(call, changes);
                        }
                        serde_json::to_string(&output).map_err(|e| {
                            AgenkitError::internal(format!(
                                "tool `{}` output encode: {e}",
                                call.tool_id
                            ))
                        })?
                    }
                    Err(error) => match error_mode {
                        ToolErrorMode::Propagate => {
                            if controls.parent.is_some() {
                                tool_span
                                    .in_scope(|| observer.tool_failed(call, &error.to_string()));
                            }
                            return Err(error);
                        }
                        ToolErrorMode::FeedBack => {
                            let kind = error.to_string();
                            tool_span.in_scope(|| observer.tool_failed(call, &kind));
                            serde_json::json!({ "error": kind }).to_string()
                        }
                    },
                }
            }
        };
        out.push(Message::tool_result(provider_call.id.clone(), result_text));
    }
    Ok(out)
}

struct NestedLifecycle<'a> {
    observer: &'a (dyn LoopObserver + Sync),
    call: &'a ToolCall,
    active: bool,
}

impl Drop for NestedLifecycle<'_> {
    fn drop(&mut self) {
        if self.active {
            self.observer
                .tool_failed(self.call, "Code Mode ended before this call completed");
        }
    }
}

async fn run_code_mode(
    cell: BoxFuture<'_, AgenkitResult<Value>>,
    mut requests: tokio::sync::mpsc::UnboundedReceiver<super::code_mode::NestedCall>,
    names: Vec<String>,
    inner: &Arc<AgenkitInner>,
    ctx: &AiContext,
    observer: &(dyn LoopObserver + Sync),
    controls: ToolDispatchControls<'_>,
) -> AgenkitResult<Value> {
    let mut pending = FuturesUnordered::new();
    let mut next = 0_u32;
    let mut accepting = true;
    tokio::pin!(cell);
    loop {
        tokio::select! {
            biased;
            result = &mut cell => return result,
            request = requests.recv(), if accepting => {
                if let Some(request) = request {
                    let id = controls.parent.map_or_else(String::new, |parent| format!("{}-{}", parent.call_id, next));
                    next += 1;
                    pending.push(dispatch_nested(inner, &names, ctx, observer, controls, id, request));
                } else {
                    accepting = false;
                }
            }
            _ = pending.next(), if !pending.is_empty() => {}
        }
    }
}

async fn dispatch_nested(
    inner: &Arc<AgenkitInner>,
    names: &[String],
    ctx: &AiContext,
    observer: &(dyn LoopObserver + Sync),
    controls: ToolDispatchControls<'_>,
    id: String,
    request: super::code_mode::NestedCall,
) {
    let response = GenerateResponse {
        tool_calls: vec![ToolCall::new(id, request.tool, request.args)],
        ..GenerateResponse::text("")
    };
    let result = Box::pin(dispatch_tool_calls(
        inner,
        names,
        ctx,
        &response,
        "Code Mode",
        ToolErrorMode::Propagate,
        observer,
        None,
        controls,
    ))
    .await
    .and_then(|messages| {
        let output = messages
            .get(1)
            .ok_or_else(|| AgenkitError::internal("Missing Code Mode tool result"))?;
        serde_json::from_str(&output.text()).map_err(AgenkitError::from)
    })
    // The same text the model would see for this call made directly.
    .map_err(|error| error.to_string());
    let _ = request.reply.send(result);
}

/// A [`LoopObserver`] that emits the `agk.trace` step events for one agent
/// step — the model request/response (with token usage) and tool start/complete
/// spans, all parented to the enclosing agent step. Shared by the typed run and
/// (wrapped) the runtime, so trace emission lives in exactly one place.
pub(crate) struct TraceObserver<'a> {
    pub(crate) run: &'a Arc<RunState>,
    pub(crate) agent_step: StepId,
}

impl LoopObserver for TraceObserver<'_> {
    fn model_request(&self, model: &ModelRef) -> Option<StepId> {
        let step = self.run.next_step_id();
        self.run.emit(
            self.run
                .event(
                    events::AI_MODEL_REQUEST,
                    StepKind::Generation,
                    StepStatus::Started,
                )
                .with_step(step.clone())
                .with_parent(self.agent_step.clone())
                .with_model(model.clone()),
        );
        Some(step)
    }

    fn model_cancelled(&self, step: Option<StepId>, model: &ModelRef) {
        let mut cancelled = self
            .run
            .event(
                events::AI_MODEL_FAILED,
                StepKind::Generation,
                StepStatus::Cancelled,
            )
            .with_parent(self.agent_step.clone())
            .with_model(model.clone());
        if let Some(step) = step {
            cancelled = cancelled.with_step(step);
        }
        self.run.emit(cancelled);
    }

    fn model_response(
        &self,
        step: Option<StepId>,
        model: &ModelRef,
        usage: Option<Usage>,
        cost_micros: Option<u64>,
    ) {
        let mut completed = self
            .run
            .event(
                events::AI_MODEL_RESPONSE,
                StepKind::Generation,
                StepStatus::Completed,
            )
            .with_parent(self.agent_step.clone())
            .with_model(model.clone());
        if let Some(step) = step {
            completed = completed.with_step(step);
        }
        if let Some(usage) = usage {
            completed = completed.with_usage(usage);
        }
        if let Some(micros) = cost_micros {
            completed = completed.with_cost(snout_core::CostEstimate::new(
                "USD",
                micros as f64 / 1_000_000.0,
            ));
        }
        self.run.emit(completed);
    }

    fn tool_started(&self, call: &ToolCall, parent: Option<ToolParent<'_>>) -> Option<StepId> {
        let step = self.run.next_step_id();
        self.run.emit(
            self.run
                .event(events::AI_TOOL_STARTED, StepKind::Tool, StepStatus::Started)
                .with_step(step.clone())
                .with_parent(
                    parent
                        .and_then(|parent| parent.step)
                        .unwrap_or(&self.agent_step)
                        .clone(),
                )
                .with_field("tool_id", call.tool_id.clone()),
        );
        Some(step)
    }

    fn tool_completed(
        &self,
        step: Option<StepId>,
        call: &ToolCall,
        _output: &Value,
        parent: Option<ToolParent<'_>>,
    ) {
        let mut completed = self
            .run
            .event(
                events::AI_TOOL_COMPLETED,
                StepKind::Tool,
                StepStatus::Completed,
            )
            .with_parent(
                parent
                    .and_then(|parent| parent.step)
                    .unwrap_or(&self.agent_step)
                    .clone(),
            )
            .with_field("tool_id", call.tool_id.clone());
        if let Some(step) = step {
            completed = completed.with_step(step);
        }
        self.run.emit(completed);
    }
}
