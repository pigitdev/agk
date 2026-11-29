use super::{FrameworkEvent, FrameworkEventKind};

pub fn render_human(events: &[FrameworkEvent]) {
    for event in events {
        match &event.kind {
            FrameworkEventKind::Started => {
                if let Some(message) = &event.message {
                    println!("{message}");
                }
            }
            FrameworkEventKind::AssistantText => {
                if let Some(message) = &event.message {
                    println!("{message}");
                }
            }
            FrameworkEventKind::ToolStarted => {
                println!(
                    "tool started: {}",
                    event.tool.as_deref().unwrap_or("<unknown>")
                );
            }
            FrameworkEventKind::ToolCompleted => {
                println!(
                    "tool completed: {}",
                    event.tool.as_deref().unwrap_or("<unknown>")
                );
            }
            FrameworkEventKind::ToolFileChanges => {
                let count = event
                    .payload
                    .as_ref()
                    .and_then(|value| value["changes"].as_array())
                    .map_or(0, Vec::len);
                println!(
                    "{} changed {count} file(s)",
                    event.tool.as_deref().unwrap_or("tool")
                );
            }
            FrameworkEventKind::ToolFailed | FrameworkEventKind::ToolBlocked => {
                println!(
                    "tool issue: {} {}",
                    event.tool.as_deref().unwrap_or("<unknown>"),
                    event.message.as_deref().unwrap_or("")
                );
            }
            FrameworkEventKind::Steered => {
                println!("steered: {}", event.message.as_deref().unwrap_or(""))
            }
            FrameworkEventKind::Compacted => println!("session compacted"),
            FrameworkEventKind::SessionUsage => {
                if let Some(usage) = event.payload.as_ref().and_then(|payload| {
                    serde_json::from_value::<agk_core::SessionUsage>(payload["usage"].clone()).ok()
                }) {
                    println!(
                        "{} tokens processed",
                        usage.turns.merge(usage.compaction).total()
                    );
                }
            }
            FrameworkEventKind::Stopped { status } => println!("stopped: {status:?}"),
            FrameworkEventKind::Failed => {
                println!("failed: {}", event.message.as_deref().unwrap_or("unknown"))
            }
            FrameworkEventKind::Unknown => {
                println!("{}", event.message.as_deref().unwrap_or("unknown event"))
            }
        }
    }
}
