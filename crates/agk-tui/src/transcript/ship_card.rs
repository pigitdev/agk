//! A call of `ship`: the branch, its checks, the commit and the pull
//! request (RFC-131, board 16), and a ship's news in the conversation.

use agenkitty_core::recipes::TestOutcome;
use agenkitty_core::ship::{ShipAction, ShipReport};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use serde_json::Value;

use crate::app::plans::ship_glyph_style;
use crate::surface;
use crate::text::{safe_text, width::display_width};

/// Rows of a failed check's output shown before the call is opened.
const FAILURE_ROWS: usize = 4;

pub(super) struct ShipRows<'a> {
    pub arguments: Option<&'a Value>,
    pub report: Option<&'a ShipReport>,
    pub icon: &'static str,
    /// Its state in words, while it has no result.
    pub status: &'static str,
    pub tone: Style,
    pub focused: bool,
    pub open: bool,
}

impl ShipRows<'_> {
    pub fn rows(&self, width: usize) -> Vec<Line<'static>> {
        let name = if self.focused {
            surface::selected()
        } else {
            Style::new().bold()
        };
        let mut head = vec![
            Span::styled(format!("{} ", self.icon), self.tone),
            Span::styled("⇡ ", ship_glyph_style()),
            Span::styled("ship", name),
        ];
        let room = width.saturating_sub(10);
        let Some(report) = self.report else {
            let push = self
                .arguments
                .is_some_and(|arguments| arguments["action"] == "push");
            let what = if push {
                "push, then a pull request"
            } else {
                "check and commit"
            };
            head.push(Span::styled(
                format!(
                    "  {}",
                    surface::fit(what, room.saturating_sub(self.status.len() + 2))
                ),
                surface::foreground(),
            ));
            head.push(Span::styled(format!("  {}", self.status), self.tone));
            return vec![Line::from(head)];
        };
        head.push(Span::styled(
            format!("  {}", surface::fit(&safe_text(&summary(report)), room)),
            if report.passed {
                surface::foreground()
            } else {
                surface::fault()
            },
        ));
        let mut rows = vec![Line::from(head)];
        let mut detail = |text: &str, style: Style| {
            let lead = if rows.len() == 1 { "  └ " } else { "    " };
            rows.push(Line::from(vec![
                Span::styled(lead, surface::quiet()),
                Span::styled(
                    surface::fit(&safe_text(text), width.saturating_sub(4)),
                    style,
                ),
            ]));
        };
        if report.action == ShipAction::Commit
            && let Some(commit) = &report.commit
        {
            detail(
                &format!("{} {}", commit.short(), commit.subject),
                surface::foreground(),
            );
        }
        if let Some(pull) = &report.pull_request {
            detail(&pull.url, surface::secondary());
        }
        for check in &report.checks {
            if check.outcome == TestOutcome::Failed {
                detail(
                    &format!("{}  {}", check.command, check.ending),
                    surface::fault(),
                );
                let lines: Vec<&str> = check
                    .output
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .collect();
                let from = if self.open {
                    0
                } else {
                    lines.len().saturating_sub(FAILURE_ROWS)
                };
                for line in &lines[from..] {
                    detail(&format!("  {line}"), surface::quiet());
                }
            } else if self.open {
                detail(
                    &format!("{}  {}", check.command, check.ending),
                    surface::quiet(),
                );
            }
        }
        if self.open {
            for file in &report.files {
                detail(file, surface::quiet());
            }
        }
        // What stayed out is worth a line each: it may be the person's.
        for file in &report.left_out {
            detail(
                &format!("- {} left out · {}", file.path, file.why),
                surface::quiet(),
            );
        }
        if let Some(note) = &report.note {
            detail(note, surface::warning());
        }
        rows
    }
}

fn summary(report: &ShipReport) -> String {
    let mut parts = Vec::new();
    let branch = &report.branch;
    match report.action {
        ShipAction::Commit => {
            if report.new_branch {
                parts.push(format!("branch {branch}"));
            }
            match report.checks.len() {
                0 => {}
                _ if !report.passed => parts.push("checks failed · nothing committed".to_owned()),
                1 => parts.push(format!("{} ✓", report.checks[0].command)),
                count => parts.push(format!("{count} checks ✓")),
            }
            if report.commit.is_some() {
                let count = report.files.len();
                let unit = if count == 1 { "file" } else { "files" };
                parts.push(format!("committed {count} {unit}"));
            }
        }
        ShipAction::Push => {
            parts.push(format!("pushed {branch}"));
            if let Some(pull) = &report.pull_request {
                let kind = if pull.draft { "draft " } else { "" };
                let number = pull.number;
                parts.push(if report.already_open {
                    format!("#{number} was open")
                } else {
                    format!("{kind}#{number} opened")
                });
            }
        }
    }
    parts.join(" · ")
}

/// `⇡ #212 needs you  about this`, fitted to `width`.
pub(super) fn news_line(mark: &str, head: &str, detail: &str, width: usize) -> Line<'static> {
    let tone = if mark == "✓" {
        surface::ok()
    } else {
        ship_glyph_style()
    };
    let head = surface::fit(head, width.saturating_sub(2));
    let room = width.saturating_sub(display_width(&head) + 4);
    let mut spans = vec![
        Span::styled(format!("{mark} "), tone),
        Span::styled(head, surface::foreground().bold()),
    ];
    if room > 0 {
        spans.push(Span::styled(
            format!("  {}", surface::fit(detail, room)),
            surface::quiet(),
        ));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn drawn(report: serde_json::Value) -> Vec<String> {
        let report: ShipReport = serde_json::from_value(report).expect("a report");
        ShipRows {
            arguments: None,
            report: Some(&report),
            icon: "✓",
            status: "",
            tone: Style::new(),
            focused: false,
            open: false,
        }
        .rows(90)
        .iter()
        .map(ToString::to_string)
        .collect()
    }

    #[test]
    fn a_commit_names_what_it_left_out_and_a_failed_check_says_why() {
        let check = |outcome: &str| {
            json!({"scope": "ship", "command": "just check", "outcome": outcome,
                "ending": "exit 1", "output": "a\nb\nc\nd\nerror: e\n", "duration_ms": 9})
        };
        assert_eq!(
            drawn(
                json!({"action": "commit", "branch": "fix/a", "new_branch": true,
                "passed": true, "checks": [check("passed")], "files": ["a.rs"],
                "commit": {"id": "b7d01f3aa", "subject": "Fix a"},
                "left_out": [{"path": ".env", "why": "looks like a key"}]})
            ),
            [
                "✓ ⇡ ship  branch fix/a · just check ✓ · committed 1 file",
                "  └ b7d01f3 Fix a",
                "    - .env left out · looks like a key",
            ]
        );
        assert_eq!(
            drawn(
                json!({"action": "commit", "branch": "main", "passed": false,
                "checks": [check("failed")]})
            ),
            [
                "✓ ⇡ ship  checks failed · nothing committed",
                "  └ just check  exit 1",
                "      b",
                "      c",
                "      d",
                "      error: e",
            ]
        );
    }
}
