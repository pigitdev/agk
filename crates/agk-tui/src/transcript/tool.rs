use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use serde_json::Value;

use super::wrap_rows;
use crate::surface;
use crate::text::{lines::prefix_lines, safe_text};

pub(super) struct Activity<'a> {
    pub tool: &'a str,
    pub status: &'a str,
    pub arguments: Option<&'a Value>,
    pub text: Option<&'a str>,
    pub changed_files: usize,
}

impl Activity<'_> {
    pub fn rows(&self, width: usize, focused: bool, open: bool) -> Vec<Line<'static>> {
        let (icon, status, tone) = status(self.status);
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
        const STATUS_LANE: usize = 21;
        let wide = width >= 64;
        if !status.is_empty() {
            suffix.push(Span::styled(format!("  {status}"), tone));
        }
        if wide {
            let pad = STATUS_LANE.saturating_sub(suffix.iter().map(Span::width).sum());
            suffix.push(Span::raw(" ".repeat(pad)));
        }
        if self.changed_files > 0 {
            let caret = if open { '▾' } else { '▸' };
            suffix.push(Span::styled(
                format!("  {caret} {} changed", self.changed_files),
                surface::quiet(),
            ));
        } else if self.arguments.is_some() || self.text.is_some() {
            suffix.push(Span::styled(
                if open { "  ▾" } else { "  ▸" },
                surface::quiet(),
            ));
        }
        let mut remaining =
            width.saturating_sub(header.iter().chain(&suffix).map(Span::width).sum());
        if !subject.is_empty() && remaining > 2 {
            let span = Span::styled(
                format!("  {}", surface::fit(&subject, remaining - 2)),
                surface::accent(),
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
        if wide {
            let used = header.iter().chain(&suffix).map(Span::width).sum::<usize>();
            header.push(Span::raw(" ".repeat(width.saturating_sub(used))));
        }
        header.extend(suffix);
        let mut rows = vec![Line::from(header)];
        if open {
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
        } else if !(self.status == "completed"
            && matches!(
                self.tool,
                "fs.search" | "fs.read" | "fs.list" | "process.run"
            ))
            && let Some(text) = self
                .text
                .and_then(|text| text.lines().find(|line| !line.trim().is_empty()))
        {
            let style = if self.status == "failed" {
                tone
            } else {
                surface::quiet()
            };
            rows.push(Line::from(vec![
                Span::styled("  └ ", surface::quiet()),
                Span::styled(surface::fit(text, width.saturating_sub(4)), style),
            ]));
        }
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
            "fs.list" => (
                "List",
                input("path").unwrap_or_else(|| ".".to_owned()),
                String::new(),
            ),
            "fs.write" => ("Write", path(), String::new()),
            "fs.edit" => ("Edit", path(), String::new()),
            "fs.search" => (
                "Search",
                input("query").map_or_else(String::new, |query| format!("“{query}”")),
                input("glob").map_or_else(String::new, |glob| format!("in {glob}")),
            ),
            "process.run" => {
                let command = self
                    .arguments
                    .and_then(|args| args["command"].as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|argument| {
                        if argument.contains(char::is_whitespace) {
                            one_line(&Value::from(argument).to_string())
                        } else {
                            one_line(argument)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                ("Run", command, input("cwd").unwrap_or_default())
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
