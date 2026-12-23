use std::collections::{HashMap, HashSet, VecDeque};
use std::task::{Context, Poll};

use serde_json::{Value, json};
use snout::server::{AgentEvent, AgentEventRedactor};
use snout_core::stream::SESSION_GOAL_EVENT;
use snout_core::{AgentWireEvent, GoalVerdict, ProviderFailure, Redactor, WireStopReason};
use tokio::sync::mpsc;

use crate::attachments::UnsupportedImageModel;
use crate::supervisor::LiveRun;

use super::{approvals::Approval, rpc};

pub(super) const STEER_NOTIFICATION: &str = "_io.github.pigitdev.snout/session/steered";

pub(super) struct Turn {
    pub session_id: String,
    /// The prompts so far, when this turn should try to name the session.
    pub title_prompt: Option<Vec<String>>,
    pub close_requests: Vec<Value>,
    /// Branches that `ship` pushed in this turn.
    pub pushed: Vec<String>,
    run: LiveRun,
    approvals: mpsc::Receiver<Approval>,
    pending: HashMap<String, Approval>,
    permission_sequence: u64,
    request_id: Value,
    sequence: u64,
    cancelled: bool,
    terminal: Option<WireStopReason>,
    failure: Option<ProviderFailure>,
    failure_detail: Option<String>,
    sent_text_delta: bool,
    redactor: AgentEventRedactor,
    calls: HashSet<String>,
    steer_sequence: u64,
    pending_steers: VecDeque<u64>,
    usage_extension: bool,
    turn_details: bool,
}

pub(super) enum Update {
    Configuration(Value),
    Event(AgentEvent),
    Permission(Approval),
    Finished,
}

impl Turn {
    pub fn new(
        session_id: String,
        request_id: Value,
        sequence: u64,
        run: LiveRun,
        approvals: mpsc::Receiver<Approval>,
        usage_extension: bool,
        turn_details: bool,
    ) -> Self {
        Self {
            session_id,
            title_prompt: None,
            close_requests: Vec::new(),
            pushed: Vec::new(),
            run,
            approvals,
            pending: HashMap::new(),
            permission_sequence: 0,
            request_id,
            sequence,
            cancelled: false,
            terminal: None,
            failure: None,
            failure_detail: None,
            sent_text_delta: false,
            redactor: AgentEventRedactor::new(
                Redactor::new().secret_classifier(snout_agent::looks_like_secret),
            ),
            calls: HashSet::new(),
            steer_sequence: 0,
            pending_steers: VecDeque::new(),
            usage_extension,
            turn_details,
        }
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.run.handle().abort();
        self.approvals.close();
        while self.approvals.try_recv().is_ok() {}
        self.pending.clear();
    }

    pub fn steer(&mut self, text: String) -> Option<u64> {
        if !self.run.handle().steer(text) {
            return None;
        }
        self.steer_sequence += 1;
        self.pending_steers.push_back(self.steer_sequence);
        Some(self.steer_sequence)
    }

    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Update> {
        if let Some(configuration) = std::task::ready!(self.run.poll_configuration(cx)) {
            return Poll::Ready(Update::Configuration(configuration));
        }
        if let Poll::Ready(event) = self.run.poll_next_event(cx) {
            return Poll::Ready(event.map_or(Update::Finished, Update::Event));
        }
        if let Poll::Ready(Some(approval)) = self.approvals.poll_recv(cx) {
            return Poll::Ready(Update::Permission(approval));
        }
        Poll::Pending
    }

    pub fn permission(&mut self, approval: Approval) -> (Option<Value>, Value) {
        self.permission_sequence += 1;
        let request_id = format!(
            "snout-permission-{}-{}",
            self.sequence, self.permission_sequence
        );
        let pending = approval
            .call_id()
            .filter(|id| !self.calls.contains(*id))
            .map(|id| {
                let update = self.tool_update(id.to_owned(), approval.title(), "pending");
                rpc::update(&self.session_id, update)
            });
        let tool_call_id = approval.call_id().unwrap_or(&request_id);
        let request = approval.message(&request_id, &self.session_id, tool_call_id);
        self.pending.insert(request_id, approval);
        (pending, request)
    }

    pub fn permission_result(&mut self, id: &str, response: &Value) -> bool {
        if let Some(approval) = self.pending.remove(id) {
            approval.resolve(response);
            return true;
        }
        false
    }

    pub fn on_event(&mut self, event: AgentEvent) -> Option<Value> {
        if self.cancelled && !matches!(event, AgentEvent::SessionUsage { .. }) {
            return None;
        }
        let update = match self.redactor.redact(&event)? {
            AgentWireEvent::AssistantDelta { text } => {
                self.sent_text_delta = true;
                rpc::message_chunk("agent_message_chunk", &text)
            }
            AgentWireEvent::AssistantText { text } => {
                if std::mem::take(&mut self.sent_text_delta) {
                    return None;
                }
                rpc::message_chunk("agent_message_chunk", &text)
            }
            AgentWireEvent::ThoughtSummary { text } => {
                rpc::message_chunk("agent_thought_chunk", &text)
            }
            AgentWireEvent::Steered { text } => {
                let steer_id = self.pending_steers.pop_front()?;
                return Some(json!({
                    "jsonrpc": "2.0", "method": STEER_NOTIFICATION,
                    "params": {"sessionId": self.session_id, "steerId": steer_id, "text": text}
                }));
            }
            AgentWireEvent::GoalChecked { verdict, reason } => {
                return Some(goal_frame(&self.session_id, verdict, &reason));
            }
            AgentWireEvent::ToolStarted {
                id,
                tool,
                args,
                parent_call_id,
            } => {
                let update = rpc::with_tool_input(self.tool_update(id, tool, "in_progress"), args);
                rpc::with_tool_parent(update, parent_call_id.as_deref())
            }
            AgentWireEvent::ToolCompleted { id, tool, output } => {
                let update = self.tool_update(id, tool.clone(), "completed");
                rpc::with_tool_result(update, &tool, &output)
            }
            AgentWireEvent::ToolFileChanges { id, changes, .. } => {
                rpc::file_changes(&id, &changes)?
            }
            AgentWireEvent::SessionUsage { usage } => {
                return rpc::usage_frame(&self.session_id, &usage, self.usage_extension);
            }
            AgentWireEvent::ToolBlocked {
                id,
                tool,
                args,
                reason,
            } => {
                let update = rpc::with_tool_input(self.tool_update(id, tool, "failed"), args);
                rpc::with_tool_text(update, &reason)
            }
            AgentWireEvent::ToolFailed { id, tool, error } => {
                rpc::with_tool_text(self.tool_update(id, tool, "failed"), &error)
            }
            AgentWireEvent::Stopped { reason } => {
                self.terminal = Some(reason);
                return None;
            }
            AgentWireEvent::Failed { error, failure } => {
                self.failure = failure;
                if self.turn_details {
                    self.failure_detail = Some(error);
                }
                return None;
            }
            _ => return None,
        };
        Some(rpc::update(&self.session_id, update))
    }

    fn tool_update(&mut self, id: String, tool: String, status: &str) -> Value {
        rpc::tool_update(&mut self.calls, &id, &tool, status)
    }

    pub async fn finish(self) -> Value {
        let report = self.run.finish().await;
        let stop = match (report, self.cancelled, self.terminal) {
            (Err(error), _, _) if error.is::<UnsupportedImageModel>() => {
                return rpc::error(
                    self.request_id,
                    -32602,
                    "The selected model does not support image attachments",
                );
            }
            (Ok(_), true, _) => "cancelled",
            (Ok(report), false, Some(reason)) if !report.failed() => match reason {
                WireStopReason::Idle => "end_turn",
                WireStopReason::Aborted => "cancelled",
                WireStopReason::MaxSteps => "max_turn_requests",
                WireStopReason::ContextFull => "max_tokens",
                _ => {
                    return rpc::error(
                        self.request_id,
                        -32603,
                        "Snout returned an unknown stop reason",
                    );
                }
            },
            _ => {
                let mut frame = if let Some(failure) = self.failure {
                    json!({"jsonrpc":"2.0", "id":self.request_id, "error": {
                        "code":-32603, "message":failure.message(),
                        "data":{"kind":failure, "retryable":failure.retryable() && self.calls.is_empty()}
                    }})
                } else {
                    rpc::error(self.request_id, -32603, "Snout turn failed")
                };
                if let Some(detail) = self.failure_detail {
                    frame["error"]["data"]["detail"] = json!(detail);
                }
                return frame;
            }
        };
        rpc::success(self.request_id, json!({"stopReason": stop}))
    }
}

/// A goal check, for the client to show.
pub(super) fn goal_frame(session_id: &str, verdict: GoalVerdict, reason: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "method": SESSION_GOAL_EVENT,
        "params": {"sessionId": session_id, "verdict": verdict, "reason": reason}
    })
}
