//! Structured tracing for agent runs. Only public fields reach subscribers.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;
use snout_core::{StepKind, StepStatus, TraceEvent};

pub(crate) const TRACE_TARGET: &str = "agk.trace";

/// Public projection of a runtime trace event.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ObservedEvent {
    pub name: String,
    pub trace_id: String,
    pub fields: BTreeMap<String, Value>,
}

fn step_kind_str(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Generation => "generation",
        StepKind::Tool => "tool",
        StepKind::Retrieval => "retrieval",
        StepKind::Embedding => "embedding",
        StepKind::Reducer => "reducer",
        StepKind::Agent => "agent",
        StepKind::Parallel => "parallel",
        StepKind::Custom => "custom",
    }
}

fn step_status_str(status: StepStatus) -> &'static str {
    match status {
        StepStatus::Started => "started",
        StepStatus::Completed => "completed",
        StepStatus::Failed => "failed",
        StepStatus::Cancelled => "cancelled",
    }
}

/// Project a trace event onto its public fields. Unknown fields and provider
/// error messages are excluded before any tracing subscriber sees them.
pub fn to_observed_event(event: &TraceEvent) -> ObservedEvent {
    let mut fields = BTreeMap::from([
        ("run_id".into(), event.run_id.as_str().into()),
        ("kind".into(), step_kind_str(event.kind).into()),
        ("status".into(), step_status_str(event.status).into()),
    ]);
    for (key, value) in [
        (
            "step_id",
            event.step_id.as_ref().map(|value| value.as_str()),
        ),
        (
            "parent_step_id",
            event.parent_step_id.as_ref().map(|value| value.as_str()),
        ),
        (
            "parallel_group_id",
            event.parallel_group_id.as_ref().map(|value| value.as_str()),
        ),
        ("model", event.model.as_ref().map(|value| value.as_str())),
        ("error_kind", event.error.as_ref().map(|error| error.kind())),
        ("manifest_version", event.manifest_version.as_deref()),
    ] {
        if let Some(value) = value {
            fields.insert(key.into(), value.into());
        }
    }
    if let Some(usage) = &event.usage {
        fields.extend([
            ("input_tokens".into(), usage.input_tokens.into()),
            ("output_tokens".into(), usage.output_tokens.into()),
            ("cache_read_tokens".into(), usage.cache_read_tokens.into()),
            (
                "cache_creation_tokens".into(),
                usage.cache_creation_tokens.into(),
            ),
            (
                "cache_write_1h_tokens".into(),
                usage.cache_write_1h_tokens.into(),
            ),
            (
                "web_search_requests".into(),
                usage.web_search_requests.into(),
            ),
            ("total_tokens".into(), usage.total().into()),
        ]);
    }
    if let Some(cost) = &event.cost {
        fields.insert("cost_amount".into(), cost.amount.into());
        fields.insert("cost_currency".into(), cost.currency.as_str().into());
    }
    for (key, value) in &event.fields {
        if PUBLIC_FIELD_KEYS.contains(&key.as_str()) {
            fields.insert(key.clone(), value.clone());
        }
    }
    ObservedEvent {
        name: event.name.clone(),
        trace_id: event.trace_id.as_str().into(),
        fields,
    }
}

// Structural identifiers, counts, and flags allowed in freeform trace fields.
const PUBLIC_FIELD_KEYS: &[&str] = &[
    "accepted",
    "agent_id",
    "branch",
    "branch_count",
    "candidates",
    "flow_id",
    "group",
    "hit_count",
    "name",
    "reducer_kind",
    "resource_id",
    "retriever_id",
    "streaming",
    "success_count",
    "thread_id",
    "tool_id",
];

/// Emit a trace event with its redacted public fields and a typed cost amount.
pub fn emit_trace_event(event: &TraceEvent) {
    if !tracing::enabled!(target: TRACE_TARGET, tracing::Level::INFO) {
        return;
    }
    let public = to_observed_event(event);
    tracing::info!(
        target: TRACE_TARGET,
        event_name = public.name.as_str(),
        trace_id = public.trace_id.as_str(),
        cost_amount = event.cost.as_ref().map(|cost| cost.amount),
        fields = %serde_json::json!(public.fields),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use snout_core::{AgenkitError, ParallelGroupId, RunId, StepId, TraceId, Usage};

    fn sample_event() -> TraceEvent {
        TraceEvent::new(
            snout_core::events::AI_STEP_FAILED,
            RunId::new("run-1"),
            TraceId::new("trace-1"),
            StepKind::Agent,
            StepStatus::Failed,
        )
        .with_step(StepId::new("b1"))
        .with_parent(StepId::new("p"))
        .with_parallel_group(ParallelGroupId::new("candidate_answers"))
        .with_usage(Usage::new(10, 5))
        .with_error(AgenkitError::provider("upstream 503 from secret-host"))
    }

    #[test]
    fn maps_structural_fields_and_keeps_only_the_error_kind() {
        let observed = to_observed_event(&sample_event());
        assert_eq!(observed.trace_id, "trace-1");
        assert_eq!(observed.fields["step_id"], "b1");
        assert_eq!(observed.fields["parent_step_id"], "p");
        assert_eq!(observed.fields["parallel_group_id"], "candidate_answers");
        assert_eq!(observed.fields["total_tokens"], 15);
        assert_eq!(observed.fields["error_kind"], "provider");
        assert!(!observed.fields.contains_key("error_message"));
    }

    #[test]
    fn unlisted_freeform_fields_are_excluded() {
        let event = sample_event()
            .with_field("message", "advisory text")
            .with_field("x_provider_debug", "private provider details")
            .with_field("flow_id", "summarize");
        let public = to_observed_event(&event);
        assert!(!public.fields.contains_key("message"));
        assert!(!public.fields.contains_key("x_provider_debug"));
        assert_eq!(public.fields["flow_id"], "summarize");
    }
}
