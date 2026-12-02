use std::borrow::Cow;
use std::collections::VecDeque;

use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use serde_json::Value;

use crate::upstream::line_utils::prefix_lines;
use crate::upstream::markdown_stream::MarkdownStreamCollector;
use crate::upstream::owned_layout::prompt_style;
use crate::upstream::sanitize::sanitize_user_text;
use crate::upstream::wrapping::word_wrap_line;
use crate::{markdown, surface};

const MESSAGE_INDENT: usize = 4;

const MAX_ENTRIES: usize = 512;
const MAX_ENTRY_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Transcript {
    entries: VecDeque<Entry>,
    live: MarkdownStreamCollector,
    live_bytes: usize,
}

enum Entry {
    User(String),
    Assistant {
        source: String,
        rendered: Option<(usize, Vec<Line<'static>>)>,
    },
    Tool {
        id: String,
        title: String,
        status: String,
        files: Vec<String>,
    },
}

impl Transcript {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.live_bytes == 0
    }

    pub fn user(&mut self, text: &str) {
        self.finish();
        let text = safe_text(text);
        if let Some(Entry::User(previous)) = self.entries.back_mut() {
            append_bounded(previous, &text);
        } else {
            self.push(Entry::User(bounded(text)));
        }
    }

    fn push(&mut self, entry: Entry) {
        if self.entries.len() >= MAX_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    pub fn finish(&mut self) {
        let source = self.live.finalize_and_take_source();
        if !source.is_empty() {
            self.push(Entry::Assistant {
                source,
                rendered: None,
            });
        }
        self.live_bytes = 0;
    }

    pub fn update(&mut self, update: &Value) {
        match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => {
                if let Some(text) = update["content"]["text"].as_str() {
                    self.user(text);
                }
            }
            Some("agent_message_chunk") => {
                if let Some(text) = update["content"]["text"].as_str() {
                    let text = safe_text(text);
                    let remaining = MAX_ENTRY_BYTES - self.live_bytes;
                    let text = &text[..text.floor_char_boundary(remaining.min(text.len()))];
                    self.live_bytes += text.len();
                    self.live.push_delta(text);
                }
            }
            Some("tool_call" | "tool_call_update") => self.tool(update),
            _ => {}
        }
    }

    fn tool(&mut self, update: &Value) {
        let Some(id) = update["toolCallId"].as_str() else {
            return;
        };
        let status = update["status"].as_str().map(safe_text);
        let title = update["title"].as_str().map(safe_text);
        let files: Vec<_> = update["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "diff")
            .filter_map(|part| part["path"].as_str().map(safe_text))
            .take(16)
            .collect();
        if let Some(Entry::Tool {
            title: previous_title,
            status: previous_status,
            files: previous_files,
            ..
        }) = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| matches!(entry, Entry::Tool { id: existing, .. } if existing == id))
        {
            if let Some(title) = title {
                *previous_title = title;
            }
            if let Some(status) = status {
                *previous_status = status;
            }
            if !files.is_empty() {
                *previous_files = files;
            }
        } else {
            self.finish();
            self.push(Entry::Tool {
                id: id.to_owned(),
                title: title.unwrap_or_else(|| "Tool".to_owned()),
                status: status.unwrap_or_default(),
                files,
            });
        }
    }

    pub fn lines(&mut self, width: u16) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        let width = usize::from(width);
        let content_width = width.saturating_sub(MESSAGE_INDENT + 1).max(1);
        for entry in &mut self.entries {
            match entry {
                Entry::User(text) => out.extend(user_rows(text, width, content_width)),
                Entry::Assistant { source, rendered } => {
                    let (cached_width, rows) = rendered.get_or_insert_with(|| {
                        (content_width, assistant_rows(source, content_width))
                    });
                    if *cached_width != content_width {
                        *rows = assistant_rows(source, content_width);
                        *cached_width = content_width;
                    }
                    out.extend(rows.iter().cloned());
                }
                Entry::Tool {
                    title,
                    status,
                    files,
                    ..
                } => {
                    let (marker, status_style) = tool_indicator(status);
                    let mut rows = vec![Line::from(vec![
                        Span::styled(title.clone(), surface::quiet().bold()),
                        Span::styled(format!("  {status}"), status_style),
                    ])];
                    rows.extend(files.iter().map(|path| {
                        Line::from(vec![
                            Span::styled("changed ", surface::quiet()),
                            Span::styled(path.clone(), surface::link()),
                        ])
                    }));
                    out.extend(prefix_lines(
                        wrap_rows(&rows, content_width),
                        Span::styled(format!("  {marker} "), status_style),
                        Span::raw("    "),
                    ));
                }
            }
            out.push(Line::default());
        }
        if self.live_bytes > 0 {
            out.extend(assistant_rows(self.live.source(), content_width));
        }
        out
    }
}

fn user_rows(text: &str, width: usize, content_width: usize) -> Vec<Line<'static>> {
    let style = prompt_style(true);
    let draft: Vec<_> = text
        .trim_end_matches('\n')
        .split('\n')
        .map(|line| Line::from(line.replace('\t', "    ")))
        .collect();
    let mut rows = prefix_lines(
        wrap_rows(&draft, content_width),
        Span::styled("› ", surface::accent()),
        Span::raw("  "),
    );
    rows.insert(0, Line::default());
    rows.push(Line::default());
    for row in &mut rows {
        let mut spans = vec![Span::styled("▏", surface::accent()), Span::raw(" ")];
        spans.append(&mut row.spans);
        row.spans = spans;
        row.style = style;
        row.spans
            .push(Span::raw(" ".repeat(width.saturating_sub(row.width()))));
    }
    rows
}

fn wrap_rows(rows: &[Line<'static>], width: usize) -> Vec<Line<'static>> {
    rows.iter()
        .flat_map(|line| word_wrap_line(line, width))
        .collect()
}

fn assistant_rows(source: &str, width: usize) -> Vec<Line<'static>> {
    let rows = markdown::render(source, width);
    prefix_lines(
        rows,
        Span::styled("  • ", surface::quiet()),
        Span::raw("    "),
    )
}

fn tool_indicator(status: &str) -> (&'static str, Style) {
    match status {
        "completed" => ("✓", surface::ink(Color::Green, Color::LightGreen)),
        "failed" => ("×", surface::ink(Color::Red, Color::LightRed)),
        "in_progress" => ("◦", surface::accent()),
        _ => ("·", surface::quiet()),
    }
}

pub(crate) fn safe_text(text: &str) -> String {
    sanitize_user_text(Cow::Borrowed(text)).into_owned()
}

fn bounded(mut text: String) -> String {
    text.truncate(text.floor_char_boundary(MAX_ENTRY_BYTES.min(text.len())));
    text
}

fn append_bounded(destination: &mut String, text: &str) {
    let remaining = MAX_ENTRY_BYTES - destination.len();
    destination.push_str(&text[..text.floor_char_boundary(remaining.min(text.len()))]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn late_tool_update_does_not_split_streamed_markdown() {
        let mut transcript = Transcript::default();
        transcript.update(&json!({"sessionUpdate":"tool_call","toolCallId":"test","title":"Read"}));
        transcript
            .update(&json!({"sessionUpdate":"agent_message_chunk","content":{"text":"**Almost"}}));
        transcript.update(
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"test","status":"completed"}),
        );
        transcript
            .update(&json!({"sessionUpdate":"agent_message_chunk","content":{"text":" done.**"}}));
        let live = transcript.lines(80);
        transcript.finish();
        let saved = transcript.lines(80);
        assert_eq!(&saved[..live.len()], &live);
        assert!(live.iter().any(|row| row.to_string().contains("✓ Read")));
        assert!(live.iter().any(|row| row.spans.iter().any(|span| {
            span.content == "Almost done."
                && span
                    .style
                    .add_modifier
                    .contains(ratatui::style::Modifier::BOLD)
        })));
    }
}
