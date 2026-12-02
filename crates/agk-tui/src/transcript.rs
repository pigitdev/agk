use std::collections::VecDeque;

use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use serde_json::Value;

use crate::upstream::markdown_stream::MarkdownStreamCollector;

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

    pub fn lines(&self) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        for entry in &self.entries {
            match entry {
                Entry::User(text) => {
                    out.push(label("You", Style::new().add_modifier(Modifier::BOLD)));
                    out.extend(text.lines().map(|line| Line::from(line.to_owned())));
                }
                Entry::Assistant(text) => {
                    out.push(label("AGK", crate::surface::accent()));
                    out.extend(markdown(text));
                }
                Entry::Tool {
                    title,
                    status,
                    files,
                    ..
                } => {
                    out.push(Line::from(vec![
                        Span::styled(format!("  {status}  "), Style::default().fg(Color::Yellow)),
                        Span::raw(title.clone()),
                    ]));
                    for path in files {
                        out.push(Line::from(format!("    changed {path}")));
                    }
                }
            }
            out.push(Line::default());
        }
        if self.live_bytes > 0 {
            out.push(label("AGK", crate::surface::accent()));
            out.extend(markdown(self.live.committed_source()));
            for line in self.live.pending_source().lines() {
                out.push(Line::from(line.to_owned()));
            }
        }
        out
    }
}

fn label(text: &'static str, style: Style) -> Line<'static> {
    Line::styled(text, style)
}

pub(crate) fn safe_text(text: &str) -> String {
    text.chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        .collect()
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
