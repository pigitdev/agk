use std::io::{self, Write};

use serde_json::Value;
use snout_core::{AgentWireEvent, SessionUsage};

/// Plain output for `snout run`, written while the turn runs. The answer goes
/// to `answer` as the model writes it; what the agent does goes to
/// `activity`: one line per tool call saying what it was asked to do, the
/// files it changed, why a call failed, and the turn's usage at the end. With
/// stdout as `answer` and stderr as `activity`, `snout run … > answer.txt`
/// keeps only the answer.
#[derive(Default)]
pub struct HumanStream {
    /// The answer's current line came from deltas and is not yet ended.
    in_text: bool,
    /// Deltas streamed for the current message, so its assembled text is
    /// not printed a second time.
    streamed: bool,
    usage: Option<SessionUsage>,
}

impl HumanStream {
    /// Writes one event.
    pub fn write(
        &mut self,
        answer: &mut impl Write,
        activity: &mut impl Write,
        event: &AgentWireEvent,
    ) -> io::Result<()> {
        match event {
            AgentWireEvent::AssistantDelta { text } => {
                write!(answer, "{text}")?;
                answer.flush()?;
                self.in_text = !text.ends_with('\n');
                self.streamed = true;
                return Ok(());
            }
            AgentWireEvent::AssistantText { text } => {
                if !std::mem::take(&mut self.streamed) && !text.is_empty() {
                    writeln!(answer, "{}", text.trim_end_matches('\n'))?;
                    answer.flush()?;
                }
                return self.end_text(answer);
            }
            AgentWireEvent::SessionUsage { usage } => {
                self.usage = Some(usage.clone());
                return Ok(());
            }
            _ => {}
        }
        self.end_text(answer)?;
        match event {
            AgentWireEvent::ToolStarted {
                tool,
                args,
                parent_call_id,
                ..
            } => {
                let indent = if parent_call_id.is_some() { "  " } else { "" };
                let summary = call_summary(args);
                if summary.is_empty() {
                    writeln!(activity, "{indent}→ {tool}")?;
                } else {
                    writeln!(activity, "{indent}→ {tool}  {summary}")?;
                }
            }
            AgentWireEvent::ToolFileChanges { changes, .. } => {
                for change in changes {
                    let mark = match (&change.old_text, &change.new_text) {
                        (None, _) => '+',
                        (_, None) => '-',
                        _ => '~',
                    };
                    writeln!(activity, "  {mark} {}", change.path)?;
                }
            }
            AgentWireEvent::ToolFailed { tool, error, .. } => {
                writeln!(activity, "✗ {tool}: {}", indented(error))?;
            }
            AgentWireEvent::ToolBlocked { tool, reason, .. } => {
                writeln!(activity, "✗ {tool} blocked: {}", indented(reason))?;
            }
            AgentWireEvent::Steered { text } => writeln!(activity, "steered: {text}")?,
            AgentWireEvent::Compacted { folded } => {
                writeln!(activity, "compacted {folded} messages")?;
            }
            AgentWireEvent::Failed { error, .. } => {
                writeln!(activity, "failed: {}", indented(error))?;
            }
            _ => {}
        }
        activity.flush()
    }

    /// Ends the answer's last line and writes the turn's usage.
    pub fn finish(
        &mut self,
        answer: &mut impl Write,
        activity: &mut impl Write,
        thread_id: &str,
    ) -> io::Result<()> {
        self.end_text(answer)?;
        let mut parts = Vec::new();
        if let Some(usage) = &self.usage {
            let (tokens, cost) = match &usage.last_turn {
                Some(turn) => (turn.generation.merge(turn.compaction).total(), &turn.cost),
                None => (usage.turns.merge(usage.compaction).total(), &usage.cost),
            };
            parts.push(format!("{tokens} tokens"));
            if let Some(cost) = cost {
                parts.push(format!("{:.2} {}", cost.amount, cost.currency));
            }
        }
        parts.push(format!("thread {thread_id}"));
        writeln!(activity, "{}", parts.join(" · "))?;
        activity.flush()
    }

    fn end_text(&mut self, answer: &mut impl Write) -> io::Result<()> {
        if std::mem::take(&mut self.in_text) {
            writeln!(answer)?;
            answer.flush()?;
        }
        Ok(())
    }
}

/// What a call was asked to do, on one line: a command as it would be
/// typed, otherwise each argument as `name value`. A value of several lines
/// shows its first line and how many follow.
fn call_summary(args: &Value) -> String {
    let Some(fields) = args.as_object() else {
        return one_line(&scalar(args));
    };
    let mut parts = Vec::new();
    if let Some(command) = fields.get("command") {
        parts.push(format!("$ {}", command_line(command)));
    }
    for (name, value) in fields {
        if name == "command" || value.is_null() {
            continue;
        }
        parts.push(format!("{name} {}", one_line(&scalar(value))));
    }
    parts.join(" · ")
}

fn command_line(command: &Value) -> String {
    match command {
        Value::Array(argv) => argv
            .iter()
            .map(|arg| {
                let arg = scalar(arg);
                if arg.is_empty() || arg.contains(char::is_whitespace) || arg.contains('\'') {
                    format!("'{}'", arg.replace('\'', r"'\''"))
                } else {
                    arg
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        other => one_line(&scalar(other)),
    }
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn one_line(text: &str) -> String {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default().to_owned();
    match lines.count() {
        0 => first,
        1 => format!("{first} (+1 line)"),
        more => format!("{first} (+{more} lines)"),
    }
}

/// Later lines of a message line up under its first.
fn indented(text: &str) -> String {
    text.trim_end().replace('\n', "\n  ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use snout_core::ToolFileChange;

    fn render(events: &[AgentWireEvent]) -> (String, String) {
        let (mut answer, mut activity) = (Vec::new(), Vec::new());
        let mut stream = HumanStream::default();
        for event in events {
            stream.write(&mut answer, &mut activity, event).unwrap();
        }
        stream.finish(&mut answer, &mut activity, "t-1").unwrap();
        (
            String::from_utf8(answer).unwrap(),
            String::from_utf8(activity).unwrap(),
        )
    }

    #[test]
    fn the_answer_streams_once_and_tool_calls_say_what_they_do() {
        let (answer, activity) = render(&[
            AgentWireEvent::Started,
            AgentWireEvent::AssistantDelta {
                text: "Let me ".into(),
            },
            AgentWireEvent::AssistantDelta {
                text: "check.".into(),
            },
            AgentWireEvent::AssistantText {
                text: "Let me check.".into(),
            },
            AgentWireEvent::ToolStarted {
                id: "c1".into(),
                tool: "process.run".into(),
                args: json!({"command": ["cargo", "test", "-p", "snout-tui", "a b"], "cwd": "crates"}),
                parent_call_id: None,
            },
            AgentWireEvent::ToolStarted {
                id: "c2".into(),
                tool: "patch.apply".into(),
                args: json!({"patch": "*** Begin Patch\n*** Update File: a.rs\n+x\n*** End Patch"}),
                parent_call_id: Some("c0".into()),
            },
            AgentWireEvent::ToolFileChanges {
                id: "c2".into(),
                tool: "patch.apply".into(),
                changes: vec![ToolFileChange {
                    path: "/w/a.rs".into(),
                    old_text: Some("a".into()),
                    new_text: Some("b".into()),
                }],
            },
            AgentWireEvent::ToolFailed {
                id: "c3".into(),
                tool: "fs.read".into(),
                error: "not found\nhint".into(),
            },
            AgentWireEvent::AssistantText {
                text: "Done.".into(),
            },
        ]);
        assert_eq!(answer, "Let me check.\nDone.\n");
        assert_eq!(
            activity,
            "→ process.run  $ cargo test -p snout-tui 'a b' · cwd crates\n\
             \x20 → patch.apply  patch *** Begin Patch (+3 lines)\n\
             \x20 ~ /w/a.rs\n\
             ✗ fs.read: not found\n  hint\n\
             thread t-1\n"
        );
    }

    #[test]
    fn the_last_line_ends_and_usage_closes_the_run() {
        let usage: SessionUsage = serde_json::from_value(json!({
            "turns": {"input_tokens": 0, "output_tokens": 0},
            "compaction": {"input_tokens": 0, "output_tokens": 0},
            "last_turn": {
                "generation": {"input_tokens": 1000, "output_tokens": 234},
                "compaction": {"input_tokens": 0, "output_tokens": 0},
                "cost": {"currency": "USD", "amount": 0.126}
            }
        }))
        .unwrap();
        let (answer, activity) = render(&[
            AgentWireEvent::AssistantDelta {
                text: "partial".into(),
            },
            AgentWireEvent::SessionUsage { usage },
            AgentWireEvent::Failed {
                error: "provider error".into(),
                failure: None,
            },
        ]);
        assert_eq!(answer, "partial\n");
        assert_eq!(
            activity,
            "failed: provider error\n1234 tokens · 0.13 USD · thread t-1\n"
        );
    }
}
