//! Tool arguments as labelled fields, drawn the same way in the approval dock
//! and in an opened transcript row (board 12, note 10).
//!
//! A tool leads with what it does: a verb and its subject, such as
//! `Fetch <url>` or `Move a → b`. Every other argument lines up in two
//! columns, the names in muted text and the values in one column, so a request
//! reads top to bottom as one record rather than as JSON.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use serde_json::Value;

use crate::surface;
use crate::text::{lines::line_to_static, safe_text, width::display_width, wrapping::RtOptions};

/// Cells between the text edge and the value column in the dock.
pub(crate) const DOCK_VALUE_COLUMN: usize = 10;

/// Lines a long value shows before it folds, in the dock and in a transcript row.
pub(crate) const DOCK_FOLD: usize = 2;
pub(crate) const ROW_FOLD: usize = 3;

/// A single argument: a name, and its value ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Field {
    pub name: String,
    /// The value as one or more rows; the first shares the name's row.
    pub value: Vec<Line<'static>>,
    /// A value that is read whole, such as a diff, never folds.
    pub whole: bool,
}

impl Field {
    pub(crate) fn new(name: &str, value: impl Into<Line<'static>>) -> Self {
        Self {
            name: name.to_owned(),
            value: vec![value.into()],
            whole: false,
        }
    }

    pub(crate) fn rows(name: &str, value: Vec<Line<'static>>) -> Self {
        Self {
            name: name.to_owned(),
            value,
            whole: false,
        }
    }

    pub(crate) fn whole(name: &str, value: Vec<Line<'static>>) -> Self {
        Self {
            whole: true,
            ..Self::rows(name, value)
        }
    }
}

/// What a tool does with its arguments: a verb, the subject it acts on, and
/// the remaining arguments as fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolFields {
    /// The one-line action: `Fetch <url>`, `$ cargo test`, `github › create_issue`.
    pub subject: Vec<Span<'static>>,
    /// A description of the action from the server that serves it, if any.
    pub description: Option<String>,
    pub fields: Vec<Field>,
}

/// Style a path or URL the user can go to: accent, underlined.
pub(crate) fn link(text: &str) -> Span<'static> {
    Span::styled(safe_text(text), surface::accent_plain().underlined())
}

/// The fields that name a request in one line: the short scalar values
/// first, so `repo` and `title` lead over a long `body`, and a count of how
/// many fields were left out.
pub(crate) fn summary_of(fields: Vec<&Field>) -> (String, usize) {
    let width = |field: &Field| field.value.iter().map(|line| line.width()).sum::<usize>();
    let mut ordered = fields;
    ordered.sort_by_key(|field| (field.value.len() > 1, width(field)));
    let mut parts = Vec::new();
    for field in ordered.iter().take(3) {
        let value = field
            .value
            .first()
            .map(|line| line.to_string())
            .unwrap_or_default();
        if value.chars().all(|ch| ch.is_whitespace()) {
            continue;
        }
        parts.push(format!("{} {}", field.name, one_line(&value)));
    }
    (parts.join(" · "), ordered.len().saturating_sub(parts.len()))
}

/// A line of result text with its web addresses as links: accent and
/// underlined, as paths are in the rows.
pub(crate) fn linked(text: &str, style: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("://") {
        // The address starts after the last whitespace before the scheme.
        let start = before.rfind(char::is_whitespace).map_or(0, |index| {
            index + before[index..].chars().next().map_or(1, char::len_utf8)
        });
        let (head, scheme) = before.split_at(start);
        // It ends at whitespace or a closing punctuation mark.
        let end = after
            .find(|ch: char| ch.is_whitespace() || matches!(ch, ')' | ',' | ';'))
            .unwrap_or(after.len());
        let (url, tail) = after.split_at(end);
        if !head.is_empty() {
            spans.push(Span::styled(head.to_owned(), style));
        }
        spans.push(link(&format!("{scheme}://{url}")));
        rest = tail;
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_owned(), style));
    }
    spans
}

fn one_line(text: &str) -> String {
    text.replace(['\n', '\t'], " ")
}

/// Build the fields for a tool call. `input` is the call's arguments; for an
/// MCP request it is the approval detail, which also carries the server's
/// description and transport.
pub(crate) fn tool_fields(tool: &str, input: &Value, workspace: &str) -> ToolFields {
    if let Some(rest) = tool.strip_prefix("mcp.") {
        return mcp_fields(rest, input);
    }
    match tool {
        "process.run" => return process_fields(input, workspace),
        "code.run" => return code_fields(input),
        _ => {}
    }
    let text = |key: &str| input[key].as_str().map(safe_text);
    let path = || text("path").unwrap_or_default();
    let has = |key: &str| input.get(key).is_some_and(|value| !value.is_null());
    // A unified diff is shown as itself, line by line, not as one field.
    if let Some(patch) = text("patch").filter(|patch| !patch.trim().is_empty()) {
        let diff = patch
            .lines()
            .map(|line| Line::styled(line.to_owned(), surface::diff_line(line)))
            .collect();
        return ToolFields {
            subject: vec![Span::styled(
                "Patch",
                surface::foreground().add_modifier(Modifier::BOLD),
            )],
            description: None,
            fields: vec![Field::whole("diff", diff)],
        };
    }
    let (verb, subject_spans, lead): (&str, Vec<Span<'static>>, &[&str]) = match tool {
        "fs.read" => ("Read", vec![link(&path())], &[]),
        "fs.stat" => ("Inspect", vec![link(&path())], &[]),
        "fs.exists" => ("Check", vec![link(&path())], &[]),
        "fs.list" => (
            "List",
            vec![link(text("path").as_deref().unwrap_or("."))],
            &[],
        ),
        "fs.write" => ("Write", vec![link(&path())], &[]),
        "fs.append" => ("Append", vec![link(&path())], &[]),
        "fs.edit" => ("Edit", vec![link(&path())], &[]),
        "fs.mkdir" => ("Create folder", vec![link(&path())], &[]),
        "fs.copy" => (
            "Copy",
            vec![
                link(text("source").as_deref().unwrap_or_default()),
                Span::styled(" → ", surface::quiet()),
                link(text("destination").as_deref().unwrap_or_default()),
            ],
            &["source", "destination"],
        ),
        "fs.move" => (
            "Move",
            vec![
                link(text("source").as_deref().unwrap_or_default()),
                Span::styled(" → ", surface::quiet()),
                link(text("destination").as_deref().unwrap_or_default()),
            ],
            &["source", "destination"],
        ),
        "fs.remove" => ("Remove", vec![link(&path())], &[]),
        "fs.search" => (
            "Search",
            vec![Span::styled(
                text("query").map_or_else(String::new, |query| format!("“{query}”")),
                surface::foreground(),
            )],
            &["query"],
        ),
        "web.search" => (
            "Web search",
            vec![Span::styled(
                text("query").map_or_else(String::new, |query| format!("“{query}”")),
                surface::foreground(),
            )],
            &["query"],
        ),
        "net.fetch" | "net.download" | "net.resolve" => (
            if tool == "net.fetch" {
                "Fetch"
            } else {
                "Download"
            },
            vec![link(text("url").as_deref().unwrap_or_default())],
            &["url"],
        ),
        "secret.request" => (
            "Use secret",
            vec![Span::styled(
                text("secret_ref").unwrap_or_default(),
                surface::foreground(),
            )],
            &["secret_ref"],
        ),
        "skill.use" => (
            "Use skill",
            vec![Span::styled(
                text("name").unwrap_or_default(),
                surface::foreground(),
            )],
            &["name"],
        ),
        "skill.read" => (
            "Read skill",
            vec![Span::styled(
                text("name").unwrap_or_default(),
                surface::foreground(),
            )],
            &["name"],
        ),
        "patch.edit" | "patch.apply" => ("Patch", vec![link(&path())], &[]),
        _ => (tool, Vec::new(), &[]),
    };
    let mut subject = vec![Span::styled(
        verb.to_owned(),
        surface::foreground().add_modifier(Modifier::BOLD),
    )];
    if !subject_spans.is_empty() {
        subject.push(Span::raw("  "));
    }
    subject.extend(subject_spans);
    let mut fields = Vec::new();
    if tool == "fs.search" && has("glob") {
        fields.push(Field::new(
            "in",
            safe_text(text("glob").as_deref().unwrap_or("")),
        ));
    }
    if tool == "fs.remove" && input["recursive"] == true {
        fields.push(Field::new(
            "recursive",
            Line::from(Span::styled(
                "yes, the folder and everything in it",
                surface::fault(),
            )),
        ));
    }
    if tool == "fs.copy" && input["recursive"] == true {
        fields.push(Field::new(
            "recursive",
            "yes, the folder and everything in it",
        ));
    }
    // Arguments the subject already names are left out; the rest follow in
    // the order the tool declares them.
    let hidden = |key: &str| {
        matches!(key, "path" | "query" | "url" | "name" | "secret_ref")
            || lead.contains(&key)
            || matches!(
                (tool, key),
                ("fs.remove" | "fs.copy", "recursive") | ("fs.search", "glob")
            )
    };
    fields.extend(ordered(input, tool).into_iter().filter_map(|(key, value)| {
        if hidden(&key) || value.is_null() {
            return None;
        }
        Some(Field::rows(&field_name(&key), value_rows(&key, &value)))
    }));
    ToolFields {
        subject,
        description: None,
        fields,
    }
}

/// A tool's arguments in the order the tool declares them. `serde_json` sorts
/// object keys, so the known tools name their order here; anything else is
/// alphabetical.
fn ordered(input: &Value, tool: &str) -> Vec<(String, Value)> {
    const ORDER: &[(&str, &[&str])] = &[
        (
            "net.fetch",
            &["url", "start_index", "max_length", "raw", "secret_headers"],
        ),
        ("net.download", &["url", "destination", "recursive"]),
        (
            "secret.request",
            &[
                "secret_ref",
                "purpose",
                "target_tool",
                "destination",
                "ttl_ms",
                "inheritable",
            ],
        ),
        (
            "fs.search",
            &[
                "query",
                "glob",
                "fixed_strings",
                "max_results",
                "case_sensitive",
            ],
        ),
        ("fs.read", &["path", "start_line", "end_line"]),
        ("fs.edit", &["path", "old_text", "new_text"]),
        ("fs.copy", &["source", "destination", "recursive"]),
        ("fs.remove", &["path", "recursive"]),
        ("web.search", &["query", "max_results"]),
    ];
    let Some(map) = input.as_object() else {
        return Vec::new();
    };
    let Some(preferred) = ORDER
        .iter()
        .find(|(id, _)| *id == tool)
        .map(|(_, keys)| *keys)
    else {
        return map
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
    };
    let mut rest: Vec<(String, Value)> = map
        .iter()
        .filter(|(key, _)| !preferred.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let mut head: Vec<(String, Value)> = preferred
        .iter()
        .filter_map(|key| {
            map.get(*key)
                .map(|value| ((*key).to_owned(), value.clone()))
        })
        .collect();
    head.append(&mut rest);
    head
}

/// Every argument as a field, including the ones the subject line names,
/// for an opened transcript row that reads top to bottom as one record.
pub(crate) fn all_fields(tool: &str, input: &Value, workspace: &str) -> Vec<Field> {
    if let Some(rest) = tool.strip_prefix("mcp.") {
        return mcp_fields(rest, input).fields;
    }
    if tool == "process.run" {
        return process_fields(input, workspace).fields;
    }
    if input.as_object().is_none() {
        let rows = value_rows("", input);
        return if rows.is_empty() {
            Vec::new()
        } else {
            vec![Field::rows("arguments", rows)]
        };
    }
    ordered(input, tool)
        .into_iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| Field::rows(&field_name(&key), value_rows(&key, &value)))
        .collect()
}

/// An MCP request names the server, the tool, and what the server says it does.
fn mcp_fields(rest: &str, input: &Value) -> ToolFields {
    let (server, tool_name) = match rest.split_once('.') {
        Some((server, name)) => (server.to_owned(), name.to_owned()),
        None => (
            input["server"].as_str().unwrap_or_default().to_owned(),
            input["tool"].as_str().unwrap_or(rest).to_owned(),
        ),
    };
    let prefix = format!("{server} › ");
    let description = input["description"]
        .as_str()
        .map(safe_text)
        .filter(|text| !text.trim().is_empty());
    let subject = vec![
        Span::styled(prefix, surface::foreground()),
        Span::styled(
            tool_name,
            surface::foreground().add_modifier(Modifier::BOLD),
        ),
    ];
    let mut fields = Vec::new();
    // An approval detail carries the call's arguments under `arguments`; a
    // transcript row hands them over directly.
    let call = input
        .get("arguments")
        .filter(|value| value.is_object())
        .unwrap_or(input);
    if let Some(arguments) = call.as_object() {
        for (key, value) in arguments {
            fields.push(Field::rows(&field_name(key), value_rows(key, value)));
        }
    }
    if let Some(via) = input["transport"].as_str().map(safe_text) {
        fields.push(Field::rows("via", vec![Line::from(via_spans(&via))]));
    }
    ToolFields {
        subject,
        description,
        fields,
    }
}

/// The transport summary the frame carries, `stdio: <command> (n arg(s)) (cwd: <dir>)`
/// or `http: <origin>`, as `stdio  ·  <command>  ·  n args  ·  in <dir>`.
fn via_spans(via: &str) -> Vec<Span<'static>> {
    let Some((kind, rest)) = via.split_once(": ") else {
        return vec![Span::styled(via.to_owned(), surface::foreground())];
    };
    let mut spans = vec![
        Span::styled(kind.to_owned(), surface::foreground()),
        Span::styled("  ·  ", surface::quiet()),
    ];
    // The summary is `<command> (n arg(s)) (cwd: <dir>)` with the command first;
    // the two suffixes are peeled from the end so a command containing
    // parentheses stays whole.
    let mut rest = rest;
    let mut cwd = None;
    let mut args = None;
    if let Some(head) = rest
        .strip_suffix(')')
        .and_then(|head| head.rsplit_once("(cwd: "))
    {
        cwd = Some(head.1.trim().to_owned());
        rest = head.0.trim_end();
    }
    if let Some(head) = rest
        .strip_suffix(" arg(s))")
        .and_then(|head| head.rsplit_once(" ("))
    {
        args = head.1.parse::<usize>().ok();
        rest = head.0;
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_owned(), surface::foreground()));
    }
    if let Some(count) = args {
        spans.push(Span::styled("  ·  ", surface::quiet()));
        spans.push(Span::styled(
            if count == 1 {
                "1 arg".to_owned()
            } else {
                format!("{count} args")
            },
            surface::foreground(),
        ));
    }
    if let Some(dir) = cwd {
        spans.push(Span::styled("  ·  ", surface::quiet()));
        spans.push(Span::styled(
            format!("in {}", safe_text(&dir)),
            surface::quiet(),
        ));
    }
    spans
}

/// `process.run`: the command line, then `in <dir>`, the environment as
/// `NAME = value` rows, and the timeout in minutes or seconds.
fn process_fields(input: &Value, workspace: &str) -> ToolFields {
    let argv: Vec<_> = input["command"]
        .as_array()
        .map(|argv| {
            argv.iter()
                .map(|arg| {
                    arg.as_str()
                        .filter(|text| {
                            !text.is_empty()
                                && text
                                    .chars()
                                    .all(|ch| ch.is_ascii_alphanumeric() || "-_/.:=@".contains(ch))
                        })
                        .map_or_else(|| arg.to_string(), str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    let command = argv.join(" ");
    let mut subject = vec![Span::styled("$ ", surface::accent_plain())];
    subject.extend(
        crate::transcript::highlight::code_lines(&safe_text(&command), "bash")
            .into_iter()
            .next()
            .map(|line| line.spans)
            .unwrap_or_default()
            .into_iter()
            .map(|span| span.patch_style(Style::new().add_modifier(Modifier::BOLD))),
    );
    let cwd = input["cwd"]
        .as_str()
        .filter(|cwd| !matches!(*cwd, "" | "." | "./"))
        .unwrap_or(workspace);
    let mut fields = Vec::new();
    let mut in_line = vec![Span::styled(safe_text(cwd), surface::foreground())];
    if input["shell"] == true {
        in_line.push(Span::styled("  ·  ", surface::quiet()));
        in_line.push(Span::styled(
            "runs through the shell",
            surface::accent_plain(),
        ));
    }
    fields.push(Field::new("in", Line::from(in_line)));
    for (key, value) in input.as_object().into_iter().flatten() {
        if matches!(key.as_str(), "command" | "cwd" | "shell") || value.is_null() {
            continue;
        }
        fields.push(Field::rows(&field_name(key), value_rows(key, value)));
    }
    ToolFields {
        subject,
        description: None,
        fields,
    }
}

/// `code.run`: the script's other arguments as fields; the source itself is
/// drawn as code by the transcript.
fn code_fields(input: &Value) -> ToolFields {
    let mut fields = Vec::new();
    for (key, value) in input.as_object().into_iter().flatten() {
        if key == "source" {
            continue;
        }
        fields.push(Field::rows(&field_name(key), value_rows(key, value)));
    }
    ToolFields {
        subject: vec![
            Span::styled(
                "Code Mode",
                surface::foreground().add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled("JavaScript", surface::foreground()),
        ],
        description: None,
        fields,
    }
}

/// `timeout_ms` → `timeout`, `fixed_strings` → `fixed strings`, `ttl_ms` → `ttl`.
/// The key comes from the model, so it is made safe for the terminal like a
/// value.
pub(crate) fn field_name(key: &str) -> String {
    let trimmed = key.strip_suffix("_ms").unwrap_or(key);
    safe_text(trimmed).replace('_', " ")
}

/// A value read as a value (board note 7): booleans as yes and no, large
/// numbers with separators, durations in minutes and seconds, an environment
/// map as `NAME = value` rows, arrays joined with commas.
pub(crate) fn value_rows(key: &str, value: &Value) -> Vec<Line<'static>> {
    let text = |text: &str| {
        safe_text(text)
            .lines()
            .map(|line| Line::styled(line.to_owned(), surface::foreground()))
            .collect::<Vec<_>>()
    };
    match value {
        Value::Null => Vec::new(),
        Value::Bool(flag) => vec![Line::styled(
            if *flag { "yes" } else { "no" },
            surface::foreground(),
        )],
        Value::Number(number) => vec![Line::styled(
            number_text(key, number.as_f64()),
            surface::foreground(),
        )],
        Value::String(value) => text(value),
        Value::Array(items) => {
            let joined = items
                .iter()
                .map(|item| match item {
                    Value::String(item) => one_line(&safe_text(item)),
                    Value::Null => String::new(),
                    other => one_line(&other.to_string()),
                })
                .collect::<Vec<_>>()
                .join(", ");
            text(&joined)
        }
        Value::Object(map) => {
            let mut rows = Vec::new();
            for (name, item) in map {
                let value = match item {
                    Value::String(text) => safe_text(text),
                    Value::Null => String::new(),
                    other => one_line(&other.to_string()),
                };
                rows.push(Line::from(vec![
                    Span::styled(safe_text(name), surface::foreground()),
                    Span::styled(" = ", surface::quiet()),
                    Span::styled(value, surface::foreground()),
                ]));
            }
            rows
        }
    }
}

/// A number with thousands separators; a `*_ms` field reads as a duration.
fn number_text(key: &str, number: Option<f64>) -> String {
    if let Some(millis) = number
        .filter(|_| key.ends_with("_ms"))
        .map(|millis| millis.max(0.0))
    {
        return if millis >= 60_000.0 && millis % 60_000.0 == 0.0 {
            format!("{}m", millis as u64 / 60_000)
        } else if millis >= 1_000.0 && millis % 1_000.0 == 0.0 {
            format!("{}s", millis as u64 / 1_000)
        } else if millis >= 1_000.0 {
            format!("{:.1}s", millis / 1_000.0)
        } else {
            format!("{}ms", millis as u64)
        };
    }
    match number {
        Some(number) if number.fract() == 0.0 && number.abs() < 9.007_199_254_740_992e15 => {
            with_separators(number as i64)
        }
        Some(number) => number.to_string(),
        None => String::new(),
    }
}

/// `12000` → `12,000`.
pub(crate) fn with_separators(number: i64) -> String {
    let digits = number.unsigned_abs().to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    if number < 0 {
        grouped.push('-');
    }
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}
/// Where the values start: the indent, the longest name, a gap of two cells,
/// and never nearer than `least`. A long name never takes more than half the
/// width, so the value keeps room of its own.
pub(crate) fn value_column(fields: &[Field], width: usize, indent: usize, least: usize) -> usize {
    let longest = fields
        .iter()
        .map(|field| display_width(&field.name))
        .max()
        .unwrap_or(0);
    (indent + longest + 2)
        .max(least)
        .min(width / 2)
        .max(least.min(width))
        .max(1)
}

/// Draw the fields in two columns: the names muted on the left, the values
/// from the value column in, each wrapped under itself. A value longer than
/// `fold` rows stops there and says how much is left; `None` shows it all.
/// The last row shown is wrapped narrower so the note fits on it.
pub(crate) fn field_lines(
    fields: &[Field],
    width: usize,
    indent: usize,
    least_column: usize,
    fold: Option<usize>,
    note: &str,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let column = value_column(fields, width, indent, least_column);
    for field in fields {
        if field.value.is_empty() {
            continue;
        }
        let name_width = display_width(&field.name);
        // The name shares the value's first row when it fits before the column
        // with a gap of two cells; on a narrow screen it stands on a row of its own.
        let inline = indent + name_width + 2 <= column;
        let fold = if field.whole { None } else { fold };
        let (rows, hidden, note_inline) = wrap_field(field, column, width, fold, note);
        let mut rows = rows;
        if hidden > 0 {
            rows.truncate(rows.len() - hidden);
            let note_spans = {
                let mut spans = vec![Span::styled(
                    format!("  {}", more_lines(hidden)),
                    surface::quiet(),
                )];
                if !note.is_empty() {
                    spans.push(Span::styled(format!("  {note}"), surface::quiet()));
                }
                spans
            };
            match (note_inline, rows.last_mut()) {
                (true, Some(last)) => last.spans.extend(note_spans),
                _ => {
                    let mut line = vec![Span::raw(" ".repeat(column))];
                    line.extend(note_spans);
                    rows.push(Line::from(line));
                }
            }
        }
        if !inline {
            lines.push(Line::from(vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(field.name.clone(), surface::quiet()),
            ]));
        }
        for (index, row) in rows.into_iter().enumerate() {
            // Every row starts with the value column's indent; on the first
            // row of an inline field the name and its padding take its place.
            let name = vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(field.name.clone(), surface::quiet()),
                Span::raw(" ".repeat(column.saturating_sub(indent + name_width).max(1))),
            ];
            let spans = if index == 0 && inline {
                name.into_iter()
                    .chain(row.spans.into_iter().skip(1))
                    .collect()
            } else {
                row.spans
            };
            lines.push(Line::from(spans));
        }
    }
    lines
}

/// `… 4 more lines`.
fn more_lines(hidden: usize) -> String {
    format!(
        "… {hidden} more {}",
        if hidden == 1 { "line" } else { "lines" }
    )
}

/// A value's rows, each wrapped at the full width and indented to the value
/// column, and when it folds, the number of rows hidden. The value row that
/// holds the last shown line is wrapped narrower by the width of the note, so
/// the note sits on that line; the count is taken again once the row is
/// narrower, since narrowing can add a line.
fn wrap_field(
    field: &Field,
    column: usize,
    width: usize,
    fold: Option<usize>,
    note: &str,
) -> (Vec<Line<'static>>, usize, bool) {
    let indent = || Line::raw(" ".repeat(column));
    let wrap = |narrowed: Option<usize>, sized: usize| {
        let mut rows: Vec<Line<'static>> = Vec::new();
        let mut starts: Vec<usize> = Vec::new();
        for (index, row) in field.value.iter().enumerate() {
            starts.push(rows.len());
            let width = if narrowed == Some(index) {
                width.saturating_sub(note_width(note, sized))
            } else {
                width
            }
            .max(1);
            let options = RtOptions::new(width)
                .initial_indent(indent())
                .subsequent_indent(indent());
            rows.extend(
                crate::text::wrapping::word_wrap_line(row, options)
                    .into_iter()
                    .map(|line| line_to_static(&line))
                    .collect::<Vec<_>>(),
            );
        }
        (rows, starts)
    };
    let (rows, starts) = wrap(None, 0);
    let Some(fold) = fold else {
        return (rows, 0, true);
    };
    let hidden = rows.len().saturating_sub(fold);
    if hidden == 0 {
        return (rows, 0, true);
    }
    // The value row whose lines span the last shown line.
    let last_shown = fold - 1;
    let holds = starts
        .iter()
        .rposition(|start| *start <= last_shown)
        .unwrap_or(0);
    // The note shares the last shown line while it leaves the value a few
    // words of room; on a screen too narrow for both it takes a line of its own.
    let value_width = width.saturating_sub(column);
    let inline = value_width.saturating_sub(note_width(note, hidden)) >= value_width / 4;
    if !inline {
        return (rows, hidden, false);
    }
    // A narrower row can hold one line fewer, which lengthens the note; wrap
    // again until the count the note reports is the count it was sized for.
    let mut sized = hidden;
    loop {
        let (rows, _) = wrap(Some(holds), sized);
        let hidden = rows.len().saturating_sub(fold);
        if hidden <= sized {
            return (rows, hidden, true);
        }
        sized = hidden;
    }
}

/// Cells the note takes after the value on the last shown line.
fn note_width(note: &str, hidden: usize) -> usize {
    2 + display_width(&more_lines(hidden))
        + if note.is_empty() {
            0
        } else {
            2 + display_width(note)
        }
}

/// The subject line, with the description after it: for MCP, the server, the
/// tool (bold), and what the server says it does.
pub(crate) fn subject_line(fields: &ToolFields, width: usize) -> Vec<Line<'static>> {
    let mut subject = fields.subject.clone();
    if let Some(description) = &fields.description {
        let used: usize = subject.iter().map(Span::width).sum();
        if used + 3 < width {
            subject.push(Span::raw("   "));
            subject.push(Span::styled(description.clone(), surface::foreground()));
        }
    }
    let line = Line::from(subject);
    crate::text::wrapping::word_wrap_line(&line, width)
        .into_iter()
        .map(|line| line_to_static(&line))
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::text::width::line_width;
    use serde_json::json;

    use super::*;

    fn plain(line: &Line<'_>) -> String {
        line.to_string()
    }

    fn subject(fields: &ToolFields) -> String {
        subject_line(fields, 80)
            .iter()
            .map(plain)
            .collect::<Vec<_>>()
            .join(" / ")
    }

    fn rows(fields: &[Field], width: usize, fold: Option<usize>, note: &str) -> Vec<String> {
        field_lines(fields, width, 2, DOCK_VALUE_COLUMN, fold, note)
            .iter()
            .map(plain)
            .collect()
    }

    #[test]
    fn a_fetch_leads_with_the_url_and_lines_up_its_window() {
        let fields = tool_fields(
            "net.fetch",
            &json!({"url": "https://docs.rs/ratatui/latest/ratatui/", "start_index": 12000, "max_length": 8000, "raw": true}),
            "workspace",
        );
        assert_eq!(
            subject(&fields),
            "Fetch  https://docs.rs/ratatui/latest/ratatui/"
        );
        assert_eq!(fields.fields.len(), 3);
        assert_eq!(
            rows(&fields.fields, 60, Some(DOCK_FOLD), ""),
            [
                "  start index  12,000",
                "  max length   8,000",
                "  raw          yes",
            ]
        );
        // The URL is a link: accent and underlined.
        let url = &fields.subject[2];
        assert_eq!(url.style, surface::accent_plain().underlined());
    }

    #[test]
    fn a_recursive_remove_says_so_in_red() {
        let fields = tool_fields(
            "fs.remove",
            &json!({"path": "target/sandbox", "recursive": true}),
            "workspace",
        );
        assert_eq!(subject(&fields), "Remove  target/sandbox");
        assert_eq!(fields.fields.len(), 1);
        assert_eq!(fields.fields[0].name, "recursive");
        let value = &fields.fields[0].value[0].spans[0];
        assert_eq!(value.content, "yes, the folder and everything in it");
        assert_eq!(value.style, surface::fault());
        assert_eq!(
            rows(&fields.fields, 60, None, ""),
            ["  recursive  yes, the folder and everything in it"]
        );
        // A plain remove has no recursive row at all.
        let plain_remove = tool_fields("fs.remove", &json!({"path": "a.txt"}), "workspace");
        assert!(plain_remove.fields.is_empty());
    }

    #[test]
    fn a_move_shows_both_paths_and_a_search_quotes_its_query() {
        let r#move = tool_fields(
            "fs.move",
            &json!({"source": "src/retry.rs", "destination": "src/backoff/retry.rs"}),
            "workspace",
        );
        assert_eq!(
            subject(&r#move),
            "Move  src/retry.rs → src/backoff/retry.rs"
        );
        assert!(r#move.fields.is_empty());
        let search = tool_fields(
            "fs.search",
            &json!({"query": "max_steps_per_turn", "fixed_strings": true, "max_results": 100}),
            "workspace",
        );
        assert_eq!(subject(&search), "Search  “max_steps_per_turn”");
        assert_eq!(
            rows(&search.fields, 60, None, ""),
            ["  fixed strings  yes", "  max results    100",]
        );
        assert_eq!(
            summary_of(search.fields.iter().collect()).0,
            "fixed strings yes · max results 100"
        );
    }

    #[test]
    fn a_command_reads_its_timeout_env_and_directory() {
        let fields = tool_fields(
            "process.run",
            &json!({"command": ["cargo", "test", "-p", "snout-tui", "--locked", "viewport"], "cwd": "~/RustProjects/snout", "env": {"CARGO_TARGET_DIR": "target/sandbox"}, "timeout_ms": 900000}),
            "workspace",
        );
        assert_eq!(
            rows(&fields.fields, 60, None, ""),
            [
                "  in       ~/RustProjects/snout",
                "  env      CARGO_TARGET_DIR = target/sandbox",
                "  timeout  15m",
            ]
        );
        assert!(subject(&fields).contains("cargo test -p snout-tui --locked viewport"));
    }

    #[test]
    fn a_secret_request_and_a_web_search() {
        let secret = tool_fields(
            "secret.request",
            &json!({"secret_ref": "github-token", "purpose": "open the release pull request", "target_tool": "process.run", "destination": "api.github.com", "ttl_ms": 600000, "inheritable": false}),
            "workspace",
        );
        assert_eq!(subject(&secret), "Use secret  github-token");
        assert_eq!(
            rows(&secret.fields, 60, None, ""),
            [
                "  purpose      open the release pull request",
                "  target tool  process.run",
                "  destination  api.github.com",
                "  ttl          10m",
                "  inheritable  no",
            ]
        );
        let web = tool_fields(
            "web.search",
            &json!({"query": "background jobs in coding agents"}),
            "workspace",
        );
        assert_eq!(
            subject(&web),
            "Web search  “background jobs in coding agents”"
        );
    }

    #[test]
    fn an_mcp_request_names_the_server_tool_description_and_route() {
        let fields = tool_fields(
            "mcp.github.create_issue",
            &json!({
                "server": "github", "tool": "create_issue",
                "description": "Open an issue in a repository",
                "params_schema": {"type": "object"},
                "transport": "stdio: github-mcp (1 arg(s)) (cwd: repo)",
                "arguments": {"repo": "pigitdev/snout", "title": "Retry test is flaky under load", "labels": ["bug", "tests"],
                    "body": "The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early. Under load the jitter rounds to zero and the first retry fires before the mock server is listening. The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early. Under load the jitter rounds to zero and the first retry fires before the mock server is listening."}
            }),
            "workspace",
        );
        assert_eq!(
            subject(&fields),
            "github › create_issue   Open an issue in a repository"
        );
        assert_eq!(
            fields.description.as_deref(),
            Some("Open an issue in a repository")
        );
        // Only the tool name is bold.
        let name = &fields.subject[1];
        assert_eq!(name.content, "create_issue");
        assert!(name.style.add_modifier.contains(Modifier::BOLD));
        assert!(
            !fields.subject[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        // The schema stays out of the dock.
        assert!(
            fields
                .fields
                .iter()
                .all(|field| field.name != "params schema")
        );
        // A server's arguments arrive sorted by name; the route comes last.
        let mut names: Vec<_> = fields
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect();
        names.sort();
        assert_eq!(names, ["body", "labels", "repo", "title", "via"]);
        assert_eq!(
            fields.fields.last().map(|field| field.name.as_str()),
            Some("via")
        );
        let rows = rows(&fields.fields, 120, Some(DOCK_FOLD), "");
        assert!(
            rows.contains(&"  repo    pigitdev/snout".to_owned()),
            "{rows:?}"
        );
        assert!(
            rows.contains(&"  labels  bug, tests".to_owned()),
            "{rows:?}"
        );
        assert!(
            rows.contains(&"  via     stdio  ·  github-mcp  ·  1 arg  ·  in repo".to_owned()),
            "{rows:?}"
        );
        // The body folds after two lines and says how much is left.
        assert!(
            rows.iter().any(|row| row.contains("… 3 more lines")),
            "{rows:?}"
        );
        let via = &fields.fields[4].value[0];
        let texts: Vec<_> = via
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect();
        assert_eq!(
            texts,
            [
                "stdio",
                "  ·  ",
                "github-mcp",
                "  ·  ",
                "1 arg",
                "  ·  ",
                "in repo"
            ]
        );
    }

    #[test]
    fn an_http_server_and_a_verbose_transport_summary() {
        let fields = tool_fields(
            "mcp.linear.list_issues",
            &json!({"server": "linear", "tool": "list_issues", "transport": "http: mcp.linear.app", "arguments": {"team": "SNOUT", "state": "open", "limit": 20}}),
            "workspace",
        );
        assert_eq!(
            rows(&fields.fields, 60, None, "").last().unwrap(),
            "  via     http  ·  mcp.linear.app"
        );
        let odd = via_spans("custom: something else");
        assert_eq!(
            odd.iter()
                .map(|span| span.content.to_string())
                .collect::<String>(),
            "custom  ·  something else"
        );
        let raw = via_spans("plain text");
        assert_eq!(raw[0].content, "plain text");
    }

    #[test]
    fn long_values_fold_with_a_count_and_unfold_on_request() {
        let fields = tool_fields(
            "mcp.github.create_issue",
            &json!({"server": "github", "tool": "create_issue", "transport": "stdio: x", "arguments": {"body": "one\ntwo\nthree\nfour\nfive\nsix"}}),
            "workspace",
        );
        assert_eq!(
            rows(&fields.fields, 60, Some(DOCK_FOLD), "^T shows all"),
            [
                "  body    one",
                "          two  … 4 more lines  ^T shows all",
                "  via     stdio  ·  x",
            ]
        );
        let all = rows(&fields.fields, 60, None, "");
        assert_eq!(all.len(), 7);
        assert!(all.iter().any(|row| row == "          six"));
    }

    #[test]
    fn the_note_stays_on_the_last_shown_line_within_the_width() {
        let fields = tool_fields(
            "mcp.github.create_issue",
            &json!({"server": "github", "tool": "create_issue", "transport": "stdio: x",
                "arguments": {"body": "The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early. Under load the jitter rounds to zero and the first retry fires before the mock server is listening. The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early."}}),
            "workspace",
        );
        for width in [40, 72, 110] {
            for note in ["", "^T shows all"] {
                let lines = field_lines(
                    &fields.fields[..1],
                    width,
                    2,
                    DOCK_VALUE_COLUMN,
                    Some(DOCK_FOLD),
                    note,
                );
                let text: Vec<_> = lines.iter().map(plain).collect();
                // The note sits on the last shown line, or on a line of its own
                // when the screen is too narrow for both.
                assert!(
                    text.len() == 2 || text.len() == 3,
                    "{width} {note:?}: {text:?}"
                );
                let last = text.last().unwrap();
                assert!(
                    last.contains("… ") && last.contains(" more line"),
                    "{width} {note:?}: {text:?}"
                );
                let tail = if note.is_empty() {
                    "line"
                } else {
                    "^T shows all"
                };
                assert!(last.ends_with(tail) || last.ends_with("lines"), "{text:?}");
                assert!(
                    lines.iter().all(|line| line_width(line) <= width),
                    "{width}: {text:?}"
                );
            }
        }
        // Without a fold, the same text wraps to three lines and carries no note.
        let lines = field_lines(&fields.fields[..1], 72, 2, DOCK_VALUE_COLUMN, None, "");
        assert!(lines.len() > 2);
        assert!(lines.iter().all(|line| !line.to_string().contains("…")));
    }

    #[test]
    fn values_wrap_under_the_value_column() {
        let fields = tool_fields(
            "mcp.github.create_issue",
            &json!({"server": "github", "tool": "create_issue", "arguments": {"body": "The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early."}}),
            "workspace",
        );
        let text = rows(&fields.fields, 72, Some(DOCK_FOLD), "");
        assert_eq!(
            text,
            [
                "  body    The retry test sleeps for exactly the backoff delay, so a busy",
                "          scheduler can wake it early.",
            ]
        );
        assert!(text.iter().all(|row| display_width(row) <= 72), "{text:?}");
    }

    #[test]
    fn numbers_get_separators_and_durations_read_as_minutes() {
        assert_eq!(with_separators(12_000), "12,000");
        assert_eq!(with_separators(-1_234_567), "-1,234,567");
        assert_eq!(with_separators(999), "999");
        assert_eq!(number_text("timeout_ms", Some(900_000.0)), "15m");
        assert_eq!(number_text("ttl_ms", Some(90_000.0)), "90s");
        assert_eq!(number_text("ttl_ms", Some(1_500.0)), "1.5s");
        assert_eq!(number_text("ttl_ms", Some(400.0)), "400ms");
        assert_eq!(number_text("max_results", Some(100.0)), "100");
        assert_eq!(number_text("ratio", Some(0.5)), "0.5");
        assert_eq!(field_name("fixed_strings"), "fixed strings");
        assert_eq!(field_name("timeout_ms"), "timeout");
        assert_eq!(field_name("target_tool"), "target tool");
        assert!(!field_name("evil\u{1b}]0;title\u{7}_key").contains('\u{1b}'));
    }

    #[test]
    fn an_unknown_tool_shows_its_name_and_every_argument() {
        let fields = tool_fields(
            "custom.tool",
            &json!({"a": 1, "b": [1, 2], "c": null}),
            "workspace",
        );
        assert_eq!(subject(&fields), "custom.tool");
        // Values never start nearer than the dock's column, even for short names.
        assert_eq!(
            rows(&fields.fields, 60, None, ""),
            ["  a       1", "  b       1, 2"]
        );
        // Control characters never reach the screen.
        let unsafe_value = value_rows("note", &json!("\u{1b}[31mred\u{1b}[0m"));
        assert!(
            unsafe_value[0]
                .to_string()
                .chars()
                .all(|ch| !ch.is_control())
        );
    }

    #[test]
    fn a_diff_is_shown_whole() {
        let fields = tool_fields(
            "patch.apply",
            &json!({"path": "src/main.rs", "patch": "@@\n-fn before() {}\n+fn after() {}"}),
            "workspace",
        );
        assert_eq!(subject(&fields), "Patch");
        assert_eq!(fields.fields.len(), 1);
        assert!(fields.fields[0].whole);
        assert_eq!(rows(&fields.fields, 60, Some(DOCK_FOLD), "").len(), 3);
    }

    #[test]
    fn line_widths_match_the_column_they_were_given() {
        let fields = tool_fields(
            "secret.request",
            &json!({"secret_ref": "t", "purpose": "a purpose that is quite long and goes on for a while to wrap", "target_tool": "process.run"}),
            "workspace",
        );
        for width in [20, 30, 41] {
            for line in field_lines(&fields.fields, width, 2, DOCK_VALUE_COLUMN, None, "") {
                assert!(line_width(&line) <= width, "{width}: {line:?}");
            }
        }
        // A name too long for the column stands on a row of its own.
        let narrow = field_lines(&fields.fields, 20, 2, DOCK_VALUE_COLUMN, None, "");
        let text: Vec<_> = narrow.iter().map(plain).collect();
        assert!(text.contains(&"  target tool".to_owned()), "{text:?}");
        assert!(
            text.iter()
                .any(|row| row.starts_with("          process.ru")),
            "{text:?}"
        );
    }

    #[test]
    fn the_summary_reads_as_fields_after_the_tool_name() {
        let fields = tool_fields(
            "mcp.linear.list_issues",
            &json!({"server": "linear", "tool": "list_issues", "transport": "http: mcp.linear.app", "arguments": {"team": "PIG", "state": "open", "limit": 20}}),
            "workspace",
        );
        // The route is a dock detail, not part of the row's summary; a server's
        // arguments arrive sorted by name.
        let mut parts = fields.clone();
        parts.fields.retain(|field| field.name != "via");
        assert_eq!(
            summary_of(parts.fields.iter().collect()).0,
            "limit 20 · team PIG · state open"
        );
        parts.fields.push(Field::new("more", "x"));
        assert_eq!(
            summary_of(parts.fields.iter().collect()),
            ("more x · limit 20 · team PIG".to_owned(), 1)
        );
        assert_eq!(summary_of(vec![]), (String::new(), 0));
    }

    #[test]
    fn result_text_links_its_addresses_and_keeps_the_rest() {
        let spans = linked(
            "Created issue #418  https://github.com/pigitdev/snout/issues/418 (ok), done",
            surface::foreground(),
        );
        let texts: Vec<_> = spans.iter().map(|span| span.content.to_string()).collect();
        assert_eq!(
            texts,
            [
                "Created issue #418  ".to_owned(),
                "https://github.com/pigitdev/snout/issues/418".to_owned(),
                " (ok), done".to_owned(),
            ]
        );
        assert_eq!(spans[1].style, surface::accent_plain().underlined());
        assert_eq!(spans[0].style, surface::foreground());
        // Plain text stays as it was.
        assert_eq!(
            linked("no address here", surface::foreground())[0].content,
            "no address here"
        );
        assert_eq!(linked("", surface::foreground()).len(), 0);
    }
}
