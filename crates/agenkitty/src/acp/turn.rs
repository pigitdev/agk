use std::collections::{HashMap, HashSet};

use agk::server::{AgentEvent, AgentEventRedactor};
use agk_core::{AgentWireEvent, Redactor, WireStopReason};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::supervisor::LiveRun;

use super::{approvals::Approval, rpc};

pub(super) struct Turn {
    pub session_id: String,
    pub close_requests: Vec<Value>,
    run: LiveRun,
    approvals: mpsc::Receiver<Approval>,
    pending: HashMap<String, Approval>,
    permission_sequence: u64,
    request_id: Value,
    sequence: u64,
    cancelled: bool,
    terminal: Option<WireStopReason>,
    sent_text_delta: bool,
    redactor: AgentEventRedactor,
    calls: HashSet<String>,
}

pub(super) enum Update {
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
    ) -> Self {
        Self {
            session_id,
            close_requests: Vec::new(),
            run,
            approvals,
            pending: HashMap::new(),
            permission_sequence: 0,
            request_id,
            sequence,
            cancelled: false,
            terminal: None,
            sent_text_delta: false,
            redactor: AgentEventRedactor::new(
                Redactor::new().secret_classifier(agenkitty_core::looks_like_secret),
            ),
            calls: HashSet::new(),
        }
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.run.handle().abort();
        self.approvals.close();
        while self.approvals.try_recv().is_ok() {}
        self.pending.clear();
    }

    pub async fn next(&mut self) -> Update {
        tokio::select! {
            event = self.run.next_event() => event.map_or(Update::Finished, Update::Event),
            Some(approval) = self.approvals.recv() => Update::Permission(approval),
        }
    }

    pub fn permission(&mut self, approval: Approval) -> (Option<Value>, Value) {
        self.permission_sequence += 1;
        let request_id = format!(
            "agk-permission-{}-{}",
            self.sequence, self.permission_sequence
        );
        let pending = approval
            .call_id()
            .filter(|id| !self.calls.contains(*id))
            .map(|id| {
                let update = self.tool_update(id.to_owned(), approval.title(), "pending");
                rpc::update(&self.session_id, update)
            });
        let tool_call_id = approval.call_id().map_or_else(
            || request_id.clone(),
            |id| format!("{}:{id}", self.sequence),
        );
        let request = approval.message(&request_id, &self.session_id, &tool_call_id);
        self.pending.insert(request_id, approval);
        (pending, request)
    }

    pub fn permission_result(&mut self, id: &str, response: &Value) {
        if let Some(approval) = self.pending.remove(id) {
            approval.resolve(response);
        }
    }

    pub fn on_event(&mut self, event: AgentEvent) -> Option<Value> {
        if self.cancelled {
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
            AgentWireEvent::ToolStarted { id, tool, .. } => {
                self.tool_update(id, tool, "in_progress")
            }
            AgentWireEvent::ToolCompleted { id, tool, .. } => {
                self.tool_update(id, tool, "completed")
            }
            AgentWireEvent::ToolBlocked { id, tool, .. }
            | AgentWireEvent::ToolFailed { id, tool, .. } => self.tool_update(id, tool, "failed"),
            AgentWireEvent::Stopped { reason } => {
                self.terminal = Some(reason);
                return None;
            }
            _ => return None,
        };
        Some(rpc::update(&self.session_id, update))
    }

    fn tool_update(&mut self, id: String, tool: String, status: &str) -> Value {
        let call_id = format!("{}:{id}", self.sequence);
        if self.calls.insert(id) {
            json!({"sessionUpdate": "tool_call", "toolCallId": call_id, "title": tool, "status": status})
        } else {
            json!({"sessionUpdate": "tool_call_update", "toolCallId": call_id, "status": status})
        }
    }

    pub async fn finish(self) -> Value {
        let report = self.run.finish().await;
        let stop = match (report, self.cancelled, self.terminal) {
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
                        "AGK returned an unknown stop reason",
                    );
                }
            },
            _ => return rpc::error(self.request_id, -32603, "AGK turn failed"),
        };
        rpc::success(self.request_id, json!({"stopReason": stop}))
    }
}
