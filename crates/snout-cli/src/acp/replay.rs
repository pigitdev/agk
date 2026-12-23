use std::collections::{HashMap, HashSet};

use anyhow::Result;
use serde_json::{Value, json};
use snout_agent::plan::PLAN_DRAFT_STATUS_EVENT;
use snout_agent::{SessionEvent, SessionEventKind, SessionSourceRef};
use snout_core::stream::{TURN_REPLAY_META, USER_MESSAGE_START_META};
use snout_core::{ContentPart, GoalVerdict, Message, Role, SessionUsage, ToolFileChange};
use tokio::io::AsyncWrite;

use crate::attachments::{decode_image, has_images};
use crate::tools::session::{redact_json, redact_text};

use super::rpc::{
    file_changes, message_chunk, tool_update, update, usage_frame, with_tool_input,
    with_tool_result, with_tool_text, write_frame,
};
use super::turn::goal_frame;

/// The name a client gave an attached image, kept in a block's `_meta`.
pub(super) const ATTACHMENT_NAME_META: &str = "io.github.pigitdev.snout/attachmentName";

/// Replay transcript text and tool events in each recorded turn's order.
pub(super) async fn write_replay(
    output: &mut (impl AsyncWrite + Unpin),
    session_id: &str,
    history: &[Message],
    events: &[SessionEvent],
    usage_extension: bool,
    turn_display: bool,
) -> Result<()> {
    let turns: Vec<_> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            if event.kind != SessionEventKind::Started {
                return None;
            }
            let offset = event.payload.as_ref()?.get("history_offset")?.as_u64()?;
            Some((index, usize::try_from(offset).ok()?))
        })
        .collect();
    let mut turns = turns.into_iter().peekable();
    let legacy_end = turns
        .peek()
        .map_or(history.len(), |&(_, offset)| offset.min(history.len()));
    write_legacy(output, session_id, &history[..legacy_end]).await?;
    let first_turn = turns.peek().map_or(events.len(), |&(index, _)| index);
    write_plan_drafts(output, session_id, &events[..first_turn]).await?;
    let mut consumed = legacy_end;
    let mut calls = HashSet::new();
    while let Some((event_at, start)) = turns.next() {
        let (until_event, end) = turns
            .peek()
            .copied()
            .unwrap_or((events.len(), history.len()));
        let start = start.clamp(consumed, history.len());
        let end = end.clamp(start, history.len());
        let mut messages = history[start..end].iter();
        // Only the start record with a history offset consumes the initial user message.
        write_through(output, session_id, &mut messages, Role::User).await?;
        if turn_display {
            write_frame(
                output,
                &turn_replay_frame(session_id, json!({"phase":"start"})),
            )
            .await?;
        }
        let turn_events = &events[event_at + 1..until_event];
        for event in turn_events {
            match event.kind {
                SessionEventKind::Steered => {
                    write_through(output, session_id, &mut messages, Role::User).await?;
                }
                SessionEventKind::AssistantText => {
                    write_through(output, session_id, &mut messages, Role::Assistant).await?;
                }
                SessionEventKind::GoalChecked => {
                    let verdict = event
                        .payload
                        .as_ref()
                        .and_then(|payload| payload.get("verdict"))
                        .and_then(|verdict| serde_json::from_value(verdict.clone()).ok())
                        .unwrap_or(GoalVerdict::Unchecked);
                    let reason = event
                        .message
                        .as_deref()
                        .map(redact_text)
                        .unwrap_or_default();
                    write_frame(output, &goal_frame(session_id, verdict, &reason)).await?;
                    // The turn went on with a message Snout wrote, not the
                    // person: it shows as the check, not as a prompt.
                    if verdict == GoalVerdict::NotYet
                        && messages
                            .as_slice()
                            .first()
                            .is_some_and(|message| message.role == Role::User)
                    {
                        messages.next();
                    }
                }
                _ => {
                    if let Some(tool) = replay_tool(event, &mut calls) {
                        write_frame(output, &update(session_id, tool)).await?;
                    }
                }
            }
        }
        for message in messages {
            write_text(output, session_id, message).await?;
        }
        if turn_display
            && let Some(terminal) = turn_events.iter().find(|event| {
                matches!(
                    event.kind,
                    SessionEventKind::Failed | SessionEventKind::Stopped
                )
            })
        {
            let tokens = turn_events.iter().rev().find_map(|event| {
                if event.kind != SessionEventKind::SessionUsage {
                    return None;
                }
                let usage: SessionUsage =
                    serde_json::from_value(event.payload.as_ref()?.get("usage")?.clone()).ok()?;
                let turn = usage.last_turn?;
                Some(turn.generation.merge(turn.compaction).total())
            });
            let error = if terminal.kind == SessionEventKind::Failed {
                Some(
                    terminal
                        .message
                        .as_deref()
                        .map(redact_text)
                        .unwrap_or_else(|| "The turn failed".to_owned()),
                )
            } else {
                None
            };
            let details = json!({
                "phase":"end", "elapsedSecs":terminal.timestamp_ms.saturating_sub(events[event_at].timestamp_ms) / 1000,
                "tokens":tokens, "error":error,
            });
            write_frame(output, &turn_replay_frame(session_id, details)).await?;
        }
        // A plan draft asked for during the turn, or after it, shows once
        // the turn is over.
        write_plan_drafts(output, session_id, turn_events).await?;
        consumed = end;
    }
    let latest = events
        .iter()
        .rev()
        .find(|event| event.kind == SessionEventKind::SessionUsage)
        .and_then(|event| {
            serde_json::from_value::<SessionUsage>(event.payload.as_ref()?.get("usage")?.clone())
                .ok()
        });
    if let Some(usage) = latest
        && let Some(frame) = usage_frame(session_id, &usage, usage_extension)
    {
        write_frame(output, &frame).await?;
    }
    Ok(())
}

/// Replay the plan drafts that `events` started and ended, as the
/// notifications that told of them, marked as replayed.
async fn write_plan_drafts(
    output: &mut (impl AsyncWrite + Unpin),
    session_id: &str,
    events: &[SessionEvent],
) -> Result<()> {
    for event in events {
        let Some(draft) = event
            .payload
            .as_ref()
            .and_then(|payload| payload.get(crate::plan::EVENT_KEY))
        else {
            continue;
        };
        let mut status = match event.kind {
            SessionEventKind::SubagentStarted => json!({
                "draftId": draft["draftId"],
                "prompt": draft["prompt"],
                "state": "started",
            }),
            SessionEventKind::SubagentFinished => draft.clone(),
            _ => continue,
        };
        status["sessionId"] = json!(session_id);
        status["replayed"] = json!(true);
        write_frame(
            output,
            &json!({"jsonrpc":"2.0","method":PLAN_DRAFT_STATUS_EVENT,"params":redact_json(&status)}),
        )
        .await?;
    }
    Ok(())
}

fn turn_replay_frame(session_id: &str, details: Value) -> Value {
    let mut chunk = message_chunk("agent_message_chunk", "");
    chunk["_meta"][TURN_REPLAY_META] = details;
    update(session_id, chunk)
}

async fn write_through(
    output: &mut (impl AsyncWrite + Unpin),
    session_id: &str,
    messages: &mut std::slice::Iter<'_, Message>,
    end: Role,
) -> Result<()> {
    for message in messages {
        if write_text(output, session_id, message).await? && message.role == end {
            break;
        }
    }
    Ok(())
}

async fn write_text(
    output: &mut (impl AsyncWrite + Unpin),
    session_id: &str,
    message: &Message,
) -> Result<bool> {
    let kind = match message.role {
        Role::User => "user_message_chunk",
        Role::Assistant => "agent_message_chunk",
        _ => return Ok(false),
    };
    if message.role == Role::User && has_images(&message.content) {
        let mut shown = false;
        for part in &message.content.parts {
            let mut chunk = match part {
                ContentPart::Text { text } if !text.is_empty() => {
                    message_chunk(kind, &redact_text(text))
                }
                ContentPart::Media(media) => {
                    let Some(data) = media
                        .data_base64
                        .as_deref()
                        .filter(|data| decode_image(&media.media_type, data).is_ok())
                    else {
                        continue;
                    };
                    let mut chunk = json!({"sessionUpdate":kind,"content":{"type":"image","mimeType":media.media_type,"data":data}});
                    if let Some(name) = &media.name {
                        chunk["_meta"][ATTACHMENT_NAME_META] = json!(redact_text(name));
                    }
                    chunk
                }
                _ => continue,
            };
            if !shown {
                chunk["_meta"][USER_MESSAGE_START_META] = json!(true);
            }
            write_frame(output, &update(session_id, chunk)).await?;
            shown = true;
        }
        return Ok(shown);
    }
    let text = redact_text(&message.text());
    if text.is_empty() {
        return Ok(false);
    }
    let mut chunk = message_chunk(kind, &text);
    if message.role == Role::User {
        chunk["_meta"][USER_MESSAGE_START_META] = json!(true);
    }
    write_frame(output, &update(session_id, chunk)).await?;
    Ok(true)
}

/// Whether Snout gave a tool call its id. Sessions saved while Snout was
/// called AGK have the older prefix.
fn is_our_call(call_id: &str) -> bool {
    call_id.starts_with("snout-") || call_id.starts_with("agk-")
}

fn replay_tool(event: &SessionEvent, calls: &mut HashSet<String>) -> Option<Value> {
    let (id, title) = event.source_refs.iter().find_map(|source| match source {
        SessionSourceRef::ToolCall { call_id, tool_id } if is_our_call(call_id) => {
            Some((call_id, tool_id))
        }
        _ => None,
    })?;
    let status = match event.kind {
        SessionEventKind::ToolStarted => "in_progress",
        SessionEventKind::ToolCompleted => "completed",
        SessionEventKind::ToolFailed | SessionEventKind::ToolBlocked => "failed",
        SessionEventKind::ToolFileChanges => {
            let changes: Vec<ToolFileChange> =
                serde_json::from_value(event.payload.as_ref()?.get("changes")?.clone()).ok()?;
            return file_changes(id, &changes);
        }
        _ => return None,
    };
    let mut update = tool_update(calls, id, title, status);
    if event.kind == SessionEventKind::ToolStarted {
        let parent = event
            .payload
            .as_ref()
            .and_then(|payload| payload["parent_call_id"].as_str());
        update = super::rpc::with_tool_parent(update, parent);
    }
    if matches!(
        event.kind,
        SessionEventKind::ToolStarted | SessionEventKind::ToolBlocked
    ) && let Some(args) = event
        .payload
        .as_ref()
        .and_then(|payload| payload.get("args"))
    {
        update = with_tool_input(update, redact_json(args));
    }
    if status == "failed"
        && let Some(message) = &event.message
    {
        update = with_tool_text(update, message);
    }
    if event.kind == SessionEventKind::ToolCompleted
        && let Some(output) = event
            .payload
            .as_ref()
            .and_then(|payload| payload.get("output"))
    {
        update = with_tool_result(update, title, output);
    }
    Some(update)
}

async fn write_legacy(
    output: &mut (impl AsyncWrite + Unpin),
    session_id: &str,
    history: &[Message],
) -> Result<()> {
    let mut pending = HashMap::new();
    for (position, message) in history.iter().enumerate() {
        write_text(output, session_id, message).await?;
        for (index, call) in message.tool_calls.iter().enumerate() {
            let id = format!("legacy-{session_id}-{position}-{index}");
            pending.insert(call.id.as_str(), id.clone());
            let started = json!({
                "sessionUpdate":"tool_call", "toolCallId":id, "title":call.tool_id, "status":"in_progress"
            });
            let started = with_tool_input(started, redact_json(&call.args));
            write_frame(output, &update(session_id, started)).await?;
        }
        if let Some(id) = message
            .tool_call_id
            .as_deref()
            .and_then(|id| pending.remove(id))
        {
            let failed = serde_json::from_str::<Value>(&message.text()).is_ok_and(|result| {
                result.get("blocked").is_some() || result.get("error").is_some()
            });
            write_frame(output, &update(session_id, json!({
                "sessionUpdate":"tool_call_update", "toolCallId":id, "status":if failed { "failed" } else { "completed" }
            }))).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_calls_replay_under_the_ids_of_both_names() {
        let replayed = |call_id: &str| {
            let mut event = SessionEvent::new(SessionEventKind::ToolCompleted, 1);
            event.source_refs = vec![SessionSourceRef::ToolCall {
                call_id: call_id.to_owned(),
                tool_id: "fs.read".to_owned(),
            }];
            replay_tool(&event, &mut HashSet::new())
        };
        for ours in ["snout-1", "agk-1"] {
            assert_eq!(replayed(ours).unwrap()["toolCallId"], ours);
        }
        assert!(replayed("call_1").is_none());
    }
}
