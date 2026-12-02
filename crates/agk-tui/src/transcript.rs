use std::borrow::Cow;
use std::collections::VecDeque;

use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use serde_json::Value;

use crate::surface;
use crate::upstream::line_utils::prefix_lines;
use crate::upstream::markdown_stream::MarkdownStreamCollector;
use crate::upstream::owned_layout::{LIVE_PREFIX_COLS, prompt_style};
use crate::upstream::sanitize::sanitize_user_text;
use crate::upstream::wrapping::word_wrap_line;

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
    Assistant(String),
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
            self.push(Entry::Assistant(source));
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
                    self.live.commit_complete_source();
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
        self.finish();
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
            self.push(Entry::Tool {
                id: id.to_owned(),
                title: title.unwrap_or_else(|| "Tool".to_owned()),
                status: status.unwrap_or_default(),
                files,
            });
        }
    }

    pub fn lines(&self, width: u16) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        let width = usize::from(width);
        for entry in &self.entries {
            match entry {
                Entry::User(text) => {
                    let style = prompt_style(true);
                    let draft = text
                        .trim_end_matches('\n')
                        .split('\n')
                        .map(|line| Line::styled(line.to_owned().replace('\t', "    "), style))
                        .collect();
                    let mut rows = message_rows(
                        draft,
                        Span::styled("› ", surface::quiet().add_modifier(Modifier::BOLD)),
                        width,
                    );
                    rows.insert(0, Line::styled("", style));
                    rows.push(Line::styled("", style));
                    for row in &mut rows {
                        row.spans.push(Span::styled(
                            " ".repeat(width.saturating_sub(row.width())),
                            style,
                        ));
                    }
                    out.extend(rows);
                }
                Entry::Assistant(text) => {
                    out.extend(message_rows(
                        markdown(text),
                        Span::styled("• ", surface::quiet()),
                        width,
                    ));
                }
                Entry::Tool {
                    title,
                    status,
                    files,
                    ..
                } => {
                    let mut rows = vec![Line::from(vec![
                        Span::raw(title.clone()),
                        Span::styled(format!("  {status}"), surface::quiet()),
                    ])];
                    rows.extend(
                        files
                            .iter()
                            .map(|path| Line::from(format!("  changed {path}"))),
                    );
                    out.extend(message_rows(
                        rows,
                        Span::styled("• ", surface::quiet()),
                        width,
                    ));
                }
            }
            out.push(Line::default());
        }
        if self.live_bytes > 0 {
            let mut lines = markdown(self.live.committed_source());
            lines.extend(
                self.live
                    .pending_source()
                    .lines()
                    .map(|line| Line::from(line.to_owned())),
            );
            out.extend(message_rows(
                lines,
                Span::styled("• ", surface::quiet()),
                width,
            ));
        }
        out
    }
}

fn message_rows(
    lines: Vec<Line<'static>>,
    first: Span<'static>,
    width: usize,
) -> Vec<Line<'static>> {
    let content_width = width
        .saturating_sub(usize::from(LIVE_PREFIX_COLS) + 1)
        .max(1);
    let rows = lines
        .iter()
        .flat_map(|line| word_wrap_line(line, content_width))
        .collect();
    prefix_lines(rows, first, Span::raw("  "))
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

fn markdown(source: &str) -> Vec<Line<'static>> {
    let mut result = Vec::new();
    let mut spans = Vec::new();
    let mut style = Style::default();
    for event in Parser::new(source) {
        match event {
            Event::Start(Tag::Heading { .. } | Tag::Strong) => {
                style = style.add_modifier(Modifier::BOLD);
            }
            Event::End(TagEnd::Strong) => style = style.remove_modifier(Modifier::BOLD),
            Event::Start(Tag::Emphasis) => style = style.add_modifier(Modifier::ITALIC),
            Event::End(TagEnd::Emphasis) => style = style.remove_modifier(Modifier::ITALIC),
            Event::Start(Tag::CodeBlock(_)) => style = style.fg(Color::Cyan),
            Event::Start(Tag::Item) => spans.push(Span::raw("• ")),
            Event::End(
                TagEnd::Heading(_) | TagEnd::Paragraph | TagEnd::CodeBlock | TagEnd::Item,
            ) => {
                if !spans.is_empty() {
                    result.push(Line::from(std::mem::take(&mut spans)));
                }
                style = Style::default();
            }
            Event::Text(text) => {
                for (index, line) in text.split('\n').enumerate() {
                    if index > 0 {
                        result.push(Line::from(std::mem::take(&mut spans)));
                    }
                    spans.push(Span::styled(safe_text(line), style));
                }
            }
            Event::Code(text) => spans.push(Span::styled(safe_text(&text), style.fg(Color::Cyan))),
            Event::SoftBreak | Event::HardBreak => {
                result.push(Line::from(std::mem::take(&mut spans)))
            }
            _ => {}
        }
    }
    if !spans.is_empty() {
        result.push(Line::from(spans));
    }
    result
}
