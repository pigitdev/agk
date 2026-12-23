//! RFC-123 §4 — the `snout.ai.*` spans, opened **beside** (never instead
//! of) the `TraceEvent` stream. Spans carry topology and timing plus a few
//! structural fields; the stream stays the stable public schema and the
//! metering input. `snout.ai.step_id` is the join key between the two.
//!
//! Span fields carry classifications and IDs. Prompts, outputs, tool
//! arguments, and raw error messages stay out of the spans.

use super::observe::TRACE_TARGET;
use snout_core::{ModelRef, ParallelGroupId, RunId, SnoutError, StepId, TraceId, Usage};
use tracing::Span;
use tracing::field::Empty;

/// `snout.ai.run` — one flow invocation.
pub(crate) fn run_span(flow: &str, run_id: &RunId, trace_id: &TraceId) -> Span {
    tracing::info_span!(
        target: TRACE_TARGET,
        "snout.ai.run",
        otel.kind = "internal",
        snout.ai.flow = flow,
        snout.ai.run_id = run_id.as_str(),
        snout.ai.trace_id = trace_id.as_str(),
        otel.status_code = Empty,
        error.type = Empty,
    )
}

/// `snout.ai.turn` — one conversational-runtime turn.
pub(crate) fn turn_span(run_id: &RunId, trace_id: &TraceId, model: &ModelRef) -> Span {
    tracing::info_span!(
        target: TRACE_TARGET,
        "snout.ai.turn",
        otel.kind = "internal",
        snout.ai.run_id = run_id.as_str(),
        snout.ai.trace_id = trace_id.as_str(),
        gen_ai.request.model = model.as_str(),
        gen_ai.usage.input_tokens = Empty,
        gen_ai.usage.output_tokens = Empty,
        otel.status_code = Empty,
        error.type = Empty,
    )
}

/// `snout.ai.step` — custom / agent / reducer / retrieval step.
pub(crate) fn step_span(kind: &'static str, step_id: &StepId, name: &str) -> Span {
    tracing::info_span!(
        target: TRACE_TARGET,
        "snout.ai.step",
        otel.kind = "internal",
        snout.ai.step_id = step_id.as_str(),
        snout.ai.step_kind = kind,
        snout.ai.step_name = name,
        snout.ai.parallel_group_id = Empty,
        otel.status_code = Empty,
        error.type = Empty,
    )
}

/// `snout.ai.step` for a parallel group or one of its branches.
pub(crate) fn step_span_in_group(
    kind: &'static str,
    step_id: &StepId,
    name: &str,
    group: &ParallelGroupId,
) -> Span {
    let span = step_span(kind, step_id, name);
    span.record("snout.ai.parallel_group_id", group.as_str());
    span
}

/// `snout.ai.model` — one model call (`otel.kind = client`).
pub(crate) fn model_span(model: &ModelRef, provider: &str, step_id: Option<&StepId>) -> Span {
    let span = tracing::info_span!(
        target: TRACE_TARGET,
        "snout.ai.model",
        otel.kind = "client",
        gen_ai.operation.name = "chat",
        gen_ai.provider.name = provider,
        gen_ai.request.model = model.as_str(),
        snout.ai.step_id = Empty,
        gen_ai.usage.input_tokens = Empty,
        gen_ai.usage.output_tokens = Empty,
        otel.status_code = Empty,
        error.type = Empty,
    );
    if let Some(step_id) = step_id {
        span.record("snout.ai.step_id", step_id.as_str());
    }
    span
}

/// `snout.ai.tool` — one tool execution inside an agent loop.
pub(crate) fn tool_span(tool_id: &str, step_id: Option<&StepId>) -> Span {
    let span = tracing::info_span!(
        target: TRACE_TARGET,
        "snout.ai.tool",
        otel.kind = "internal",
        gen_ai.tool.name = tool_id,
        snout.ai.step_id = Empty,
        otel.status_code = Empty,
        error.type = Empty,
    );
    if let Some(step_id) = step_id {
        span.record("snout.ai.step_id", step_id.as_str());
    }
    span
}

/// Record token usage on a model or turn span.
pub(crate) fn record_usage(span: &Span, usage: &Usage) {
    span.record("gen_ai.usage.input_tokens", usage.input_tokens);
    span.record("gen_ai.usage.output_tokens", usage.output_tokens);
}

/// Close a span from an outcome: `OK`, or `ERROR` + the stable error kind.
pub(crate) fn close<T>(span: &Span, result: &Result<T, SnoutError>) {
    match result {
        Ok(_) => {
            span.record("otel.status_code", "OK");
        }
        Err(error) => {
            span.record("otel.status_code", "ERROR");
            span.record("error.type", error.kind());
        }
    }
}
