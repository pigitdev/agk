use std::time::Duration;

use agenkitty_core::{ApprovalDecision, ApprovalRequest};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::policy::ToolApprover;
use crate::tools::session::{redact_json_value, redact_text_to_limit};

pub(super) const ALLOW_ONCE: &str = "allow-once";

pub(super) struct Approval {
    request: ApprovalRequest,
    reply: oneshot::Sender<ApprovalDecision>,
}

pub(super) struct ClientApprover(pub mpsc::Sender<Approval>);

impl ToolApprover for ClientApprover {
    fn approve<'a>(&'a self, request: ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            let (reply, decision) = oneshot::channel();
            if self.0.send(Approval { request, reply }).await.is_err() {
                return ApprovalDecision::denied("ACP client disconnected");
            }
            match tokio::time::timeout(Duration::from_secs(120), decision).await {
                Ok(Ok(decision)) => decision,
                _ => ApprovalDecision::denied("ACP client approval was unavailable"),
            }
        })
    }
}

impl Approval {
    pub fn call_id(&self) -> Option<&str> {
        self.request.call_id.as_deref()
    }

    pub fn title(&self) -> String {
        redact_text_to_limit(
            &format!("{}: {}", self.request.tool_id, self.request.reason),
            512,
        )
    }

    pub fn message(&self, request_id: &str, session_id: &str, tool_call_id: &str) -> Value {
        let input = self
            .request
            .detail
            .as_ref()
            .map(|value| redact_json_value(value, 1024));
        json!({
            "jsonrpc": "2.0", "id": request_id, "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {"toolCallId": tool_call_id, "title": self.title(), "status": "pending", "rawInput": input},
                "options": [
                    {"optionId": ALLOW_ONCE, "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-once", "name": "Deny", "kind": "reject_once"}
                ]
            }
        })
    }

    pub fn resolve(self, response: &Value) {
        let outcome = &response["result"]["outcome"];
        let decision = if response.get("error").is_none()
            && outcome["outcome"] == "selected"
            && outcome["optionId"] == ALLOW_ONCE
        {
            ApprovalDecision::Approved
        } else {
            ApprovalDecision::denied("ACP client declined or cancelled the request")
        };
        let _ = self.reply.send(decision);
    }
}
