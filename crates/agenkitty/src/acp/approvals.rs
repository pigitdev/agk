use std::{collections::HashMap, path::PathBuf, sync::Arc};

use agenkitty_core::{ApprovalDecision, ApprovalRequest};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::policy::ToolApprover;
use crate::tools::session::{redact_json, redact_text};

pub(super) const ALLOW_ONCE: &str = "allow-once";
const ALLOW_ALWAYS: &str = "allow-always";
const REJECT_ONCE: &str = "reject-once";
const REJECT_ALWAYS: &str = "reject-always";

#[derive(Default)]
pub(super) struct RememberedApprovals {
    decisions: Mutex<HashMap<String, bool>>,
}

struct Answer {
    allowed: bool,
    remember: bool,
}

pub(super) struct Approval {
    request: ApprovalRequest,
    can_remember: bool,
    reply: oneshot::Sender<Answer>,
    change: Option<agk_core::ToolFileChange>,
}

pub(super) struct ClientApprover(
    pub mpsc::Sender<Approval>,
    pub Arc<RememberedApprovals>,
    pub Option<PathBuf>,
);

fn remembered_key(request: &ApprovalRequest) -> Option<String> {
    request.call_id.as_ref()?;
    let detail = request.detail.as_ref()?;
    // A standing choice covers the whole operation the client can review,
    // including arguments such as the environment and working directory.
    if redact_json(detail) != *detail {
        return None;
    }
    let encoded = serde_json::to_vec(&(&request.tool_id, &request.reason, detail)).ok()?;
    Some(agk_primitives::sha256_hex(&encoded))
}

fn decision(allowed: bool) -> ApprovalDecision {
    if allowed {
        ApprovalDecision::Approved
    } else {
        ApprovalDecision::denied("ACP client declined or cancelled the request")
    }
}

impl ToolApprover for ClientApprover {
    fn approve<'a>(&'a self, request: ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            let recipes = self.2.as_deref().is_some_and(|root| {
                request.detail.as_ref().is_some_and(|args| {
                    let call = agk_core::ToolCall::new("", &request.tool_id, args.clone());
                    crate::recipes::recipes_after(root, &call).is_some()
                })
            });
            // Allowing a call of `test` trusts the recipes until they
            // change, and a change to them is asked about each time, as is
            // each step of a ship.
            let asks_each_time = [
                agenkitty_core::recipes::TEST_TOOL,
                agenkitty_core::ship::SHIP_TOOL,
            ]
            .contains(&request.tool_id.as_str());
            let key = (!recipes && !asks_each_time)
                .then(|| remembered_key(&request))
                .flatten();
            // Serialize approvals within a session so an identical queued call
            // observes the user's standing choice before opening another prompt.
            let mut remembered = self.1.decisions.lock().await;
            if let Some(allowed) = key.as_ref().and_then(|key| remembered.get(key)) {
                return decision(*allowed);
            }
            let (reply, receive) = oneshot::channel();
            let change = if matches!(request.tool_id.as_str(), "fs.write" | "fs.append") {
                self.2
                    .as_deref()
                    .zip(request.detail.as_ref())
                    .and_then(|(workspace, input)| {
                        crate::tools::fs::changes::preview_text_change(
                            workspace,
                            &request.tool_id,
                            input,
                        )
                    })
            } else {
                None
            };
            if self
                .0
                .send(Approval {
                    request,
                    can_remember: key.is_some(),
                    reply,
                    change,
                })
                .await
                .is_err()
            {
                return ApprovalDecision::denied("ACP client disconnected");
            }
            // It waits for as long as the person takes. Ending the turn or
            // the connection ends the wait.
            match receive.await {
                Ok(answer) => {
                    if answer.remember
                        && let Some(key) = key
                    {
                        remembered.insert(key, answer.allowed);
                    }
                    decision(answer.allowed)
                }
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
        redact_text(&format!(
            "{}: {}",
            self.request.tool_id, self.request.reason
        ))
    }

    pub fn message(&self, request_id: &str, session_id: &str, tool_call_id: &str) -> Value {
        let input = self.request.detail.as_ref().map(redact_json);
        let mut options = vec![
            json!({"optionId": ALLOW_ONCE, "name": "Allow once", "kind": "allow_once"}),
            json!({"optionId": REJECT_ONCE, "name": "Deny once", "kind": "reject_once"}),
        ];
        if self.can_remember {
            options.extend([
                json!({"optionId": ALLOW_ALWAYS, "name": "Always allow this action in this session", "kind": "allow_always"}),
                json!({"optionId": REJECT_ALWAYS, "name": "Always deny this action in this session", "kind": "reject_always"}),
            ]);
        }
        let mut frame = json!({
            "jsonrpc": "2.0", "id": request_id, "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {"toolCallId": tool_call_id, "title": self.title(), "status": "pending", "rawInput": input},
                "options": options
            }
        });
        let tool = &mut frame["params"]["toolCall"];
        if let Some(change) = &self.change {
            tool["content"] = json!([{"type":"diff", "path":change.path,"oldText":change.old_text,"newText":change.new_text}]);
        } else if matches!(self.request.tool_id.as_str(), "fs.write" | "fs.append") {
            tool["_meta"]["io.github.pigitdev.agk/previewUnavailable"] = json!(true);
        }
        frame
    }

    pub fn resolve(self, response: &Value) {
        let outcome = &response["result"]["outcome"];
        let selected = outcome["optionId"]
            .as_str()
            .filter(|_| response.get("error").is_none() && outcome["outcome"] == "selected");
        let answer = match selected {
            Some(ALLOW_ONCE) => Answer {
                allowed: true,
                remember: false,
            },
            Some(ALLOW_ALWAYS) if self.can_remember => Answer {
                allowed: true,
                remember: true,
            },
            Some(REJECT_ALWAYS) if self.can_remember => Answer {
                allowed: false,
                remember: true,
            },
            _ => Answer {
                allowed: false,
                remember: false,
            },
        };
        let _ = self.reply.send(answer);
    }
}
