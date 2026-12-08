use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use serde_json::Value;

use super::{shell, wrap_rows};
use crate::surface;
use crate::text::{lines::prefix_lines, safe_text};

pub(super) struct Activity<'a> {
    pub tool: &'a str,
    pub status: &'a str,
    pub arguments: Option<&'a Value>,
    pub command: &'a [Line<'static>],
    pub text: Option<&'a str>,
    pub result: &'a ResultDetails,
}

#[derive(Default)]
pub(super) struct ResultDetails {
    duration: Option<Duration>,
    exit_code: Option<i64>,
    failure_tail: Option<String>,
}

impl ResultDetails {
    pub fn from_acp(meta: &Value) -> Self {
        Self {
            duration: meta["durationMs"].as_u64().map(Duration::from_millis),
            exit_code: meta["exitCode"].as_i64(),
            failure_tail: meta["failureTail"].as_str().map(safe_text),
        }
    }

    pub fn finish(&mut self, started: &mut Option<Instant>) {
        let measured = started.take().map(|start| start.elapsed());
        self.duration = self.duration.or(measured);
    }

    pub fn merge(&mut self, update: Self) {
        self.duration = update.duration.or(self.duration);
        self.exit_code = update.exit_code.or(self.exit_code);
        if update.failure_tail.is_some() {
            self.failure_tail = update.failure_tail;
        }
    }
}

impl Activity<'_> {
    pub fn rows(&self, width: usize, focused: bool, open: bool) -> Vec<Line<'static>> {
        let (mut icon, status, tone) = status(self.status);
        if self.tool == "process.run" && self.status == "completed" {
            icon = "•";
        }
        let (verb, subject, parameters) = self.invocation();
        let label = if focused {
            surface::selected()
        } else {
            Style::new().bold()
        };
        let mut header = vec![
            Span::styled(format!("{icon} "), tone),
            Span::styled(verb.to_owned(), label),
        ];
        let mut suffix = Vec::new();
        if let Some(code) = self.result.exit_code.filter(|code| *code != 0) {
            suffix.push(Span::raw("  "));
            suffix.push(Span::styled(
                format!(" Exit {code} "),
                surface::selected().patch(tone).bold(),
            ));
        } else if !status.is_empty() {
            suffix.push(Span::styled(format!("  {status}"), tone));
        }
        if self.tool == "process.run"
            && let Some(duration) = self.result.duration
        {
            let elapsed = if duration < Duration::from_secs(1) {
                format!("{}ms", duration.as_millis())
            } else {
                crate::app::status::fmt_elapsed_compact(duration.as_secs())
            };
            suffix.push(Span::styled(format!("  {elapsed}"), surface::quiet()));
        }
        let mut remaining =
            width.saturating_sub(header.iter().chain(&suffix).map(Span::width).sum());
        let command_clipped = self.command.first().is_some_and(|first| {
            self.command.len() > 1 || first.width() > remaining.saturating_sub(2)
        });
        if !self.command.is_empty() && remaining > 2 {
            let spans = shell::preview(self.command, remaining - 2);
            remaining -= 2 + spans.iter().map(Span::width).sum::<usize>();
            header.push(Span::raw("  "));
            header.extend(spans);
        } else if !subject.is_empty() && remaining > 2 {
            let style = if matches!(
                self.tool,
                "fs.read"
                    | "fs.write"
                    | "fs.edit"
                    | "fs.append"
                    | "fs.stat"
                    | "fs.exists"
                    | "fs.list"
                    | "skill.read"
            ) {
                surface::accent().underlined()
            } else {
                surface::accent()
            };
            let span = Span::styled(
                format!("  {}", surface::fit(&subject, remaining - 2)),
                style,
            );
            remaining = remaining.saturating_sub(span.width());
            header.push(span);
        }
        if !open && !parameters.is_empty() && remaining > 4 {
            header.push(Span::styled(
                format!("  · {}", surface::fit(&parameters, remaining - 4)),
                surface::quiet(),
            ));
        }
        header.extend(suffix);
        let mut rows = vec![Line::from(header)];
        if open {
            if command_clipped {
                rows.extend(prefix_lines(
                    wrap_rows(self.command, width.saturating_sub(4).max(1)),
                    Span::styled("  └ ", surface::quiet()),
                    Span::raw("    "),
                ));
            }
            if verb != self.tool {
                rows.push(Line::styled(format!("    {}", self.tool), surface::quiet()));
            }
            if let Some(arguments) = self.arguments {
                if self.tool == "code.run"
                    && let Some(source) = arguments["source"].as_str()
                {
                    rows.extend(detail("Source", width, surface::quiet()));
                    let script = super::highlight::code_lines(&safe_text(source), "javascript");
                    rows.extend(prefix_lines(
                        wrap_rows(&script, width.saturating_sub(4).max(1)),
                        Span::raw("    "),
                        Span::raw("    "),
                    ));
                } else {
                    let json = serde_json::to_string_pretty(arguments)
                        .unwrap_or_else(|_| arguments.to_string());
                    rows.extend(detail(
                        &format!("Arguments: {json}"),
                        width,
                        surface::quiet(),
                    ));
                }
            }
            if let Some(text) = self.text {
                let name = if matches!(self.status, "failed" | "interrupted" | "denied") {
                    "Error"
                } else {
                    "Result"
                };
                rows.extend(detail(&format!("{name}: {text}"), width, surface::quiet()));
            }
            if let Some(tail) = self.result.failure_tail.as_deref()
                && self.text.is_none_or(|text| !text.contains(tail))
            {
                rows.extend(detail(
                    &format!("Final output\n{tail}"),
                    width,
                    surface::quiet(),
                ));
            }
        } else if let Some(text) = self.result.failure_tail.as_deref().or(self.text)
            && (self.status != "completed" || !is_exploration(self.tool))
        {
            let style = if self.status == "failed" {
                tone
            } else {
                surface::quiet()
            };
            let mut lines: Vec<_> = text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            let start = if self.tool == "process.run" && self.status == "failed" {
                lines.retain(|line| line.trim() != "…(truncated)…");
                lines.len().saturating_sub(3)
            } else {
                usize::from(self.status == "completed" && text.starts_with("Exit status 0"))
            };
            rows.extend(
                lines
                    .into_iter()
                    .skip(start)
                    .take(3)
                    .enumerate()
                    .map(|(index, text)| {
                        Line::from(vec![
                            Span::styled(
                                if index == 0 { "  └ " } else { "    " },
                                surface::quiet(),
                            ),
                            Span::styled(surface::fit(text, width.saturating_sub(4)), style),
                        ])
                    }),
            );
        }
        rows
    }

    pub fn exploration_preview(&self, width: usize) -> Vec<Line<'static>> {
        let mut rows = self.rows(width.saturating_add(2), false, false);
        if let Some(summary) = rows.first_mut() {
            summary.spans.remove(0);
        }
        rows.truncate(2);
        rows
    }

    fn invocation(&self) -> (&str, String, String) {
        let input = |key: &str| {
            self.arguments
                .and_then(|args| args[key].as_str())
                .map(one_line)
        };
        let path = || input("path").unwrap_or_default();
        let (label, subject, extra) = match self.tool {
            "code.run" => ("Code Mode", "JavaScript".to_owned(), String::new()),
            "fs.read" => ("Read", path(), String::new()),
            "fs.stat" => ("Inspect", path(), String::new()),
            "fs.exists" => ("Check", path(), String::new()),
            "fs.list" => (
                "List",
                input("path").unwrap_or_else(|| ".".to_owned()),
                String::new(),
            ),
            "fs.write" => ("Write", path(), String::new()),
            "fs.append" => ("Append", path(), String::new()),
            "fs.edit" => ("Edit", path(), String::new()),
            "fs.search" => (
                "Search",
                input("query").map_or_else(String::new, |query| format!("“{query}”")),
                input("glob").map_or_else(String::new, |glob| format!("in {glob}")),
            ),
            "process.run" => {
                let verb = if matches!(self.status, "completed" | "failed") {
                    "Ran"
                } else {
                    "Run"
                };
                (verb, String::new(), input("cwd").unwrap_or_default())
            }
            "skill.use" => (
                "Use skill",
                input("name").unwrap_or_default(),
                String::new(),
            ),
            "skill.read" => ("Read skill", path(), input("name").unwrap_or_default()),
            "web.search" => (
                "Web search",
                input("query").unwrap_or_default(),
                String::new(),
            ),
            "mcp.call" => (
                "MCP",
                format!(
                    "{} › {}",
                    input("server").unwrap_or_default(),
                    input("tool").unwrap_or_default()
                ),
                compact_arguments(self.arguments.and_then(|args| args.get("arguments"))),
            ),
            "mcp.tools" => (
                "List MCP tools",
                String::new(),
                compact_arguments(self.arguments),
            ),
            "mcp.servers" => ("List MCP servers", String::new(), String::new()),
            tool => match tool
                .strip_prefix("mcp.")
                .and_then(|name| name.split_once('.'))
            {
                Some((server, name)) => (
                    "MCP",
                    format!("{server} › {name}"),
                    compact_arguments(self.arguments),
                ),
                None => (tool, String::new(), compact_arguments(self.arguments)),
            },
        };
        (label, subject, extra)
    }
}

pub(super) fn is_exploration(tool: &str) -> bool {
    matches!(
        tool,
        "fs.read" | "fs.list" | "fs.search" | "fs.exists" | "fs.stat"
    )
}

fn compact_arguments(arguments: Option<&Value>) -> String {
    let Some(arguments) = arguments else {
        return String::new();
    };
    let Some(fields) = arguments.as_object() else {
        return one_line(&arguments.to_string());
    };
    let mut values = fields
        .iter()
        .take(3)
        .map(|(key, value)| {
            let preview = if value.is_array() || value.is_object() {
                "…".to_owned()
            } else {
                surface::fit(&one_line(&value.to_string()), 48)
            };
            format!("{}={preview}", one_line(key))
        })
        .collect::<Vec<_>>();
    if fields.len() > values.len() {
        values.push("…".to_owned());
    }
    values.join("  ")
}

fn one_line(text: &str) -> String {
    safe_text(text).replace(['\n', '\t'], " ")
}

fn status(status: &str) -> (&'static str, &'static str, Style) {
    match status {
        "completed" => ("✓", "", surface::ink(Color::Green, Color::LightGreen)),
        "failed" => ("×", "Failed", surface::ink(Color::Red, Color::LightRed)),
        "in_progress" => ("◌", "Running", surface::accent()),
        "pending" => ("△", "Awaiting approval", surface::warning()),
        "cancelled" => ("·", "Cancelled", surface::quiet()),
        "denied" => ("–", "Denied", surface::warning()),
        "interrupted" => (
            "×",
            "Interrupted",
            surface::ink(Color::Red, Color::LightRed),
        ),
        _ => ("·", "", surface::quiet()),
    }
}

fn detail(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let rows: Vec<_> = text
        .lines()
        .map(|line| Line::styled(safe_text(line), style))
        .collect();
    prefix_lines(
        wrap_rows(&rows, width.saturating_sub(4).max(1)),
        Span::styled("  └ ", surface::quiet()),
        Span::raw("    "),
    )
}
use std::time::{Duration, Instant};
