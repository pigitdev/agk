use std::collections::HashSet;

use agk_core::{SessionUsage, ToolFileChange};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Deserialize)]
pub(super) struct Request {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl Request {
    pub fn valid(&self) -> bool {
        self.jsonrpc == "2.0"
            && self
                .id
                .as_ref()
                .is_none_or(|id| id.is_string() || id.is_i64() || id.is_u64())
    }
}

pub(super) async fn read_frame(
    input: &mut (impl AsyncBufRead + Unpin),
    frame: &mut Vec<u8>,
) -> Result<bool> {
    // read_until keeps bytes already read in frame if select! handles an event
    // before this future completes. A frame has no size cap: a prompt can
    // carry images as large as the provider takes.
    let read = input.read_until(b'\n', frame).await?;
    if read == 0 && frame.is_empty() {
        return Ok(false);
    }
    ensure!(frame.ends_with(b"\n"), "ACP request ended mid-frame");
    Ok(true)
}

pub(super) async fn write_frame(
    output: &mut (impl AsyncWrite + Unpin),
    frame: &Value,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    output.write_all(&bytes).await?;
    output.flush().await?;
    Ok(())
}

pub(super) fn success(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub(super) fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

pub(super) fn update(session_id: &str, update: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": update}})
}

pub(super) fn message_chunk(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}})
}

pub(super) const USAGE_CAPABILITY: &str = "io.github.pigitdev.agk/usage";

pub(super) fn usage_frame(
    session_id: &str,
    usage: &SessionUsage,
    extension: bool,
) -> Option<Value> {
    // ACP's usage update needs a window size; a usage notification carries
    // an estimate whose window is unknown.
    if let Some(context) = usage.context
        && let Some(size) = context.size
    {
        let mut payload = json!({
            "sessionUpdate": "usage_update", "used": context.used, "size":size,
            "_meta": { (USAGE_CAPABILITY): {"turns":usage.turns,"compaction":usage.compaction} },
        });
        if let Some(turn) = &usage.last_turn {
            payload["_meta"][USAGE_CAPABILITY]["last_turn"] = json!(turn);
        }
        if let Some(cost) = &usage.cost {
            payload["cost"] = json!(cost);
        }
        return Some(update(session_id, payload));
    }
    extension.then(|| {
        json!({
            "jsonrpc":"2.0", "method":"_io.github.pigitdev.agk/session/usage",
            "params":{"sessionId":session_id,"usage":usage},
        })
    })
}

pub(super) fn file_changes(id: &str, changes: &[ToolFileChange]) -> Option<Value> {
    if changes.is_empty() {
        return None;
    }
    let content: Vec<_> = changes
        .iter()
        .map(|change| {
            json!({
                "type":"diff",
                "path":change.path,
                "oldText":change.old_text,
                "newText":change.new_text.as_deref().unwrap_or_default(),
            })
        })
        .collect();
    let locations: Vec<_> = changes
        .iter()
        .map(|change| json!({"path":change.path}))
        .collect();
    Some(
        json!({"sessionUpdate":"tool_call_update","toolCallId":id,"content":content,"locations":locations}),
    )
}

pub(super) fn tool_update(
    calls: &mut HashSet<String>,
    id: &str,
    tool: &str,
    status: &str,
) -> Value {
    if calls.insert(id.to_owned()) {
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": tool, "status": status})
    } else {
        json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status})
    }
}

pub(super) fn with_tool_input(mut update: Value, args: Value) -> Value {
    update["rawInput"] = args;
    update
}

pub(super) fn with_tool_result(mut update: Value, tool: &str, output: &Value) -> Value {
    if tool == agk::server::CODE_MODE_TOOL_ID {
        let text = output
            .as_str()
            .map_or_else(|| output.to_string(), str::to_owned);
        return with_tool_text(update, &text);
    }
    let count = match tool {
        "fs.search" => output["hits"]
            .as_array()
            .map(|items| (items.len(), "match", "matches")),
        "fs.read" => output["lines"]
            .as_array()
            .map(|items| (items.len(), "line", "lines")),
        "fs.list" => output["entries"]
            .as_array()
            .map(|items| (items.len(), "entry", "entries")),
        _ => None,
    };
    if let Some((count, singular, plural)) = count {
        let unit = if count == 1 { singular } else { plural };
        let tail = if output["truncated"] == true {
            " (truncated)"
        } else {
            ""
        };
        return with_tool_text(update, &format!("{count} {unit}{tail}"));
    }
    if tool == "process.run" || tool == "machine.run" {
        update["_meta"][agk_core::stream::PROCESS_RESULT_META] = json!({
            "exitCode": output["exit_code"],
            "durationMs": output["duration_ms"],
            "failureTail": output["failure_tail"],
        });
        let status = if output["timed_out"] == true {
            Some(("Command timed out".to_owned(), true))
        } else if let Some(signal) = output["signal"].as_i64() {
            Some((format!("Terminated by signal {signal}"), true))
        } else {
            output["exit_code"].as_i64().map(|code| {
                let on = output["machine"]
                    .as_str()
                    .map(|machine| format!(" on {machine}"))
                    .unwrap_or_default();
                (format!("Exit status {code}{on}"), code != 0)
            })
        };
        if let Some((mut text, failed)) = status {
            if failed {
                update["status"] = json!("failed");
            }
            for stream in ["stderr", "stdout"] {
                if let Some(value) = output[stream]["text"]
                    .as_str()
                    .filter(|value| !value.trim().is_empty())
                {
                    text.push('\n');
                    text.push_str(value);
                }
            }
            return with_tool_text(update, &text);
        }
    }
    // The client draws each command's result from the report.
    if tool == agenkitty_core::recipes::TEST_TOOL && output["runs"].is_array() {
        if output["passed"] == false {
            update["status"] = json!("failed");
        }
        update["_meta"][agenkitty_core::recipes::TEST_REPORT_META] =
            crate::tools::session::redact_json(output);
        return update;
    }
    if tool == agenkitty_core::ship::SHIP_TOOL && output["action"].is_string() {
        if output["passed"] == false {
            update["status"] = json!("failed");
        }
        update["_meta"][agenkitty_core::ship::SHIP_REPORT_META] =
            crate::tools::session::redact_json(output);
        return update;
    }
    // The goal is on its way to a plan, and the session plans now.
    if tool == agenkitty_core::plan::GOAL_PLAN_TOOL && output.is_object() {
        update["_meta"][agk_core::stream::GOAL_PLAN_META] = json!({
            "reason": crate::tools::session::redact_text(output["reason"].as_str().unwrap_or_default()),
            "snapshot": output["snapshot"].as_bool().unwrap_or(false),
        });
        return update;
    }
    // The client draws the draft as a card from the call's input.
    if tool == agenkitty_core::plan::PLAN_WRITE_TOOL && output.is_object() {
        update["_meta"][agk_core::stream::PLAN_WRITE_META] =
            crate::tools::session::redact_json(output);
        return update;
    }
    if tool == "mcp.call"
        || tool
            .strip_prefix("mcp.")
            .is_some_and(|name| name.contains('.'))
    {
        if output["isError"] == true {
            update["status"] = json!("failed");
        }
        if let Some(blocks) = output["content"].as_array() {
            let text: Vec<_> = blocks
                .iter()
                .filter_map(|block| block["text"].as_str())
                .take(8)
                .collect();
            if !text.is_empty() {
                update = with_tool_text(update, &text.join("\n"));
            }
        }
    }
    update
}

pub(super) fn with_tool_parent(mut update: Value, parent: Option<&str>) -> Value {
    if let Some(parent) = parent {
        update["_meta"][agk_core::stream::TOOL_PARENT_META] = json!(parent);
    }
    update
}

pub(super) fn with_tool_text(mut update: Value, text: &str) -> Value {
    let text = crate::tools::session::redact_text(text);
    update["content"] = json!([{"type":"content","content":{"type":"text","text":text}}]);
    update
}
