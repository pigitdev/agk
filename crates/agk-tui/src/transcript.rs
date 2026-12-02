use std::time::Instant;
use std::{collections::VecDeque, ops::Range, sync::Arc};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::surface;
use crate::text::{
    lines::{line_to_static, prefix_lines},
    safe_text,
    wrapping::{RtOptions, adaptive_wrap_line, word_wrap_line},
};

use self::diff::FileDiff;
use self::markdown::MarkdownStreamCollector;
use self::viewport::{RowBlock, Viewport};

mod diff;
mod highlight;
mod markdown;
pub(crate) mod pager;
mod pager_text;
mod tool;
pub(crate) mod viewport;

const MESSAGE_INDENT: usize = 2;

const MAX_ENTRIES: usize = 512;
const MAX_ENTRY_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Transcript {
    entries: VecDeque<Entry>,
    first_entry: usize,
    live: MarkdownStreamCollector,
    live_bytes: usize,
    focused: Option<String>,
    reveal: Option<String>,
    rendered: Option<TranscriptRows>,
}

pub(crate) struct TranscriptRows {
    width: u16,
    detailed: bool,
    pub lines: Vec<Line<'static>>,
    pub focused_row: Option<usize>,
    pub tools: Vec<ToolRow>,
    blocks: Arc<[RowBlock]>,
}

impl TranscriptRows {
    pub fn window(&self, viewport: &mut Viewport, height: usize) -> Range<usize> {
        viewport.show(
            self.blocks.clone(),
            self.lines.len(),
            height,
            self.focused_row,
        )
    }

    pub fn reveal(&self, viewport: &mut Viewport, id: &str) -> Option<Range<usize>> {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.expandable.as_deref() == Some(id))?;
        Some(viewport.reveal(tool.row..tool.end, self.lines.len()))
    }
}

pub(crate) struct ToolRow {
    pub row: usize,
    end: usize,
    pub started: Option<Instant>,
    pub expandable: Option<String>,
}

enum Entry {
    User(String),
    Assistant {
        source: String,
        rendered: Option<(usize, Vec<Line<'static>>)>,
    },
    Tool {
        id: String,
        parent: Option<String>,
        title: String,
        status: String,
        started: Option<Instant>,
        arguments: Option<Value>,
        text: Option<String>,
        files: Vec<FileDiff>,
        expanded: bool,
    },
}

impl Transcript {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.live_bytes == 0
    }

    pub fn submit(&mut self, text: &str) {
        self.finish();
        self.rendered = None;
        self.push(Entry::User(bounded(safe_text(text))));
    }

    pub fn remove_unsent(&mut self) {
        if self.live_bytes == 0 && matches!(self.entries.back(), Some(Entry::User(_))) {
            self.entries.pop_back();
            self.rendered = None;
        }
    }

    fn user(&mut self, text: &str) {
        self.finish();
        self.rendered = None;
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
            self.first_entry += 1;
        }
        self.entries.push_back(entry);
    }

    pub fn finish(&mut self) {
        let source = self.live.finalize_and_take_source();
        if !source.is_empty() {
            self.rendered = None;
            self.push(Entry::Assistant {
                source,
                rendered: None,
            });
        }
        self.live_bytes = 0;
    }

    pub fn end_turn(&mut self, cancelled: bool) {
        self.finish();
        for entry in &mut self.entries {
            if let Entry::Tool {
                status, started, ..
            } = entry
                && matches!(status.as_str(), "in_progress" | "pending")
            {
                *status = if cancelled {
                    "cancelled"
                } else {
                    "interrupted"
                }
                .to_owned();
                *started = None;
                self.rendered = None;
            }
        }
    }

    pub fn has_live_answer(&self) -> bool {
        self.live_bytes != 0
    }

    pub fn activity_focused(&self) -> bool {
        self.focused.is_some()
    }

    pub fn update(&mut self, update: &Value) {
        match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => {
                if let Some(text) = update["content"]["text"].as_str() {
                    self.user(text);
                } else if update["content"]["type"] == "image" {
                    let name = update["_meta"][crate::app::attachments::NAME_META]
                        .as_str()
                        .unwrap_or("attachment");
                    self.user(&format!("\n[Image: {name}]"));
                }
            }
            Some("agent_message_chunk") => {
                if let Some(text) = update["content"]["text"].as_str() {
                    let text = safe_text(text);
                    let remaining = MAX_ENTRY_BYTES - self.live_bytes;
                    let text = &text[..text.floor_char_boundary(remaining.min(text.len()))];
                    if !text.is_empty() {
                        self.rendered = None;
                        self.live_bytes += text.len();
                        self.live.push_delta(text);
                    }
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
        self.rendered = None;
        let status = update["status"].as_str().map(safe_text);
        let parent = update["_meta"][agk_core::stream::TOOL_PARENT_META].as_str();
        let title = update["title"].as_str().map(safe_text);
        let arguments = update.get("rawInput").filter(|value| {
            !value.is_null() && !value.as_object().is_some_and(serde_json::Map::is_empty)
        });
        let text = update["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "content" && block["content"]["type"] == "text")
            .filter_map(|block| block["content"]["text"].as_str())
            .next()
            .map(|text| bounded(safe_text(text)));
        let files: Vec<_> = update["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(FileDiff::from_acp)
            .take(agk_core::ToolFileChange::MAX_FILES)
            .collect();
        if let Some(Entry::Tool {
            title: previous_title,
            parent: previous_parent,
            status: previous_status,
            started,
            arguments: previous_arguments,
            text: previous_text,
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
            if let Some(parent) = parent {
                *previous_parent = Some(parent.to_owned());
            }
            if let Some(status) = status {
                let keep_decision = status == "failed"
                    && matches!(previous_status.as_str(), "cancelled" | "denied");
                if status == "in_progress" {
                    started.get_or_insert_with(Instant::now);
                } else {
                    *started = None;
                }
                if !keep_decision {
                    *previous_status = status;
                }
            }
            if let Some(arguments) = arguments {
                *previous_arguments = Some(arguments.clone());
            }
            if let Some(text) = text {
                *previous_text = Some(text);
            }
            if !files.is_empty() {
                for file in files {
                    if let Some(existing) = previous_files
                        .iter_mut()
                        .find(|existing| existing.path == file.path)
                    {
                        *existing = file;
                    } else if previous_files.len() < agk_core::ToolFileChange::MAX_FILES {
                        previous_files.push(file);
                    }
                }
            }
        } else {
            self.finish();
            self.push(Entry::Tool {
                id: id.to_owned(),
                parent: parent.map(str::to_owned),
                title: title.unwrap_or_else(|| "Tool".to_owned()),
                started: (status.as_deref() == Some("in_progress")).then(Instant::now),
                status: status.unwrap_or_default(),
                arguments: arguments.cloned(),
                text,
                files,
                expanded: false,
            });
        }
    }

    pub fn viewport(&mut self, width: u16, detailed: bool) -> &TranscriptRows {
        if self
            .rendered
            .as_ref()
            .is_some_and(|rows| rows.width != width || rows.detailed != detailed)
        {
            self.rendered = None;
        }
        if let Some(ref rows) = self.rendered {
            return rows;
        }
        let rows = self.render_lines(width, detailed);
        self.rendered.insert(rows)
    }

    fn render_lines(&mut self, width: u16, detailed: bool) -> TranscriptRows {
        let mut out = Vec::new();
        let mut focused_row = None;
        let mut tools = Vec::new();
        let mut blocks = Vec::with_capacity(self.entries.len() + 1);
        let viewport_width = width;
        let width = usize::from(width);
        let content_width = width.saturating_sub(MESSAGE_INDENT + 1).max(1);
        let mut previous_was_tool = false;
        for (index, entry) in self.entries.iter_mut().enumerate() {
            let start = out.len();
            let is_tool = matches!(entry, Entry::Tool { .. });
            if !(out.is_empty() || previous_was_tool && is_tool) {
                out.push(Line::default());
            }
            previous_was_tool = is_tool;
            match entry {
                Entry::User(text) => out.extend(user_rows(text, width, content_width)),
                Entry::Assistant { source, rendered } => {
                    let (cached_width, rows) = rendered.get_or_insert_with(|| {
                        (content_width, assistant_rows(source, content_width, false))
                    });
                    if *cached_width != content_width {
                        *rows = assistant_rows(source, content_width, false);
                        *cached_width = content_width;
                    }
                    out.extend(rows.iter().cloned());
                }
                Entry::Tool {
                    id,
                    parent,
                    title,
                    status,
                    started,
                    arguments,
                    text,
                    files,
                    expanded,
                } => {
                    let focused = !detailed && self.focused.as_ref() == Some(id);
                    if focused {
                        focused_row = Some(out.len());
                    }
                    let open = detailed || *expanded;
                    let expandable = arguments.is_some() || text.is_some() || !files.is_empty();
                    let row = out.len();
                    let activity = tool::Activity {
                        tool: title,
                        status,
                        arguments: arguments.as_ref(),
                        text: text.as_deref(),
                        changed_files: files.len(),
                    };
                    if parent.is_some() {
                        out.extend(prefix_lines(
                            activity.rows(width.saturating_sub(4), focused, open),
                            Span::styled("  ↳ ", surface::quiet()),
                            Span::raw("    "),
                        ));
                    } else {
                        out.extend(activity.rows(width, focused, open));
                    }
                    if open {
                        out.extend(file_rows(files, content_width));
                    }
                    tools.push(ToolRow {
                        row,
                        end: out.len(),
                        started: *started,
                        expandable: expandable.then(|| id.clone()),
                    });
                }
            }
            if start < out.len() {
                blocks.push(RowBlock {
                    entry: self.first_entry + index,
                    start,
                    end: out.len(),
                });
            }
        }
        if self.live_bytes > 0 {
            let start = out.len();
            if !out.is_empty() {
                out.push(Line::default());
            }
            out.extend(assistant_rows(self.live.source(), content_width, true));
            if start < out.len() {
                blocks.push(RowBlock {
                    entry: self.first_entry + self.entries.len(),
                    start,
                    end: out.len(),
                });
            }
        }
        TranscriptRows {
            width: viewport_width,
            detailed,
            lines: out,
            focused_row,
            tools,
            blocks: blocks.into(),
        }
    }

    pub fn clear_activity_focus(&mut self) {
        if self.focused.take().is_some() {
            self.rendered = None;
        }
    }

    pub fn toggle_tool(&mut self, tool: &str) {
        if let Some(Entry::Tool { expanded, .. }) = self
            .entries
            .iter_mut()
            .find(|entry| matches!(entry, Entry::Tool { id, .. } if id == tool))
        {
            *expanded = !*expanded;
            if *expanded {
                self.reveal = Some(tool.to_owned());
            }
            self.clear_activity_focus();
            self.rendered = None;
        }
    }

    pub fn take_disclosure(&mut self) -> Option<String> {
        self.reveal.take()
    }

    pub fn diff_lines(&mut self, width: u16) -> Vec<Line<'static>> {
        let mut lines: Vec<_> = self
            .entries
            .iter_mut()
            .flat_map(|entry| match entry {
                Entry::Tool { files, .. } => file_rows(files, usize::from(width).saturating_sub(2)),
                _ => Vec::new(),
            })
            .collect();
        if lines.is_empty() {
            lines.push(Line::styled(
                "No file changes in this session",
                surface::quiet(),
            ));
        }
        lines
    }

    pub fn activity_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers != KeyModifiers::NONE
            || (self.focused.is_none() && key.code != KeyCode::F(4))
        {
            return false;
        }
        let activities: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match entry {
                Entry::Tool {
                    id,
                    arguments,
                    text,
                    files,
                    ..
                } if arguments.is_some() || text.is_some() || !files.is_empty() => {
                    Some((index, id.clone()))
                }
                _ => None,
            })
            .collect();
        let focused = activities
            .iter()
            .position(|(_, id)| Some(id) == self.focused.as_ref());
        if key.code == KeyCode::F(4) {
            self.rendered = None;
            self.focused = if focused.is_some() {
                None
            } else {
                activities.last().map(|(_, id)| id.clone())
            };
            return true;
        }
        let Some(focused) = focused else {
            self.focused = None;
            return false;
        };
        self.rendered = None;
        match key.code {
            KeyCode::Esc => self.focused = None,
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                let index = match key.code {
                    KeyCode::Up => focused.saturating_sub(1),
                    KeyCode::Down => (focused + 1).min(activities.len() - 1),
                    KeyCode::Home => 0,
                    KeyCode::End => activities.len() - 1,
                    _ => focused,
                };
                self.focused = Some(activities[index].1.clone());
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Enter => {
                if let Entry::Tool { id, expanded, .. } = &mut self.entries[activities[focused].0] {
                    *expanded = match key.code {
                        KeyCode::Left => false,
                        KeyCode::Right => true,
                        _ => !*expanded,
                    };
                    if *expanded {
                        self.reveal = Some(id.clone());
                    }
                }
            }
            _ => {
                self.focused = None;
                return false;
            }
        }
        true
    }
}

fn file_rows(files: &mut [FileDiff], width: usize) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for file in files {
        rows.push(Line::default());
        rows.extend(prefix_lines(
            file.lines(width).to_vec(),
            Span::raw("  "),
            Span::raw("  "),
        ));
    }
    rows
}

fn user_rows(text: &str, width: usize, content_width: usize) -> Vec<Line<'static>> {
    let style = surface::prompt_style(true);
    // Codex's history_cell/messages.rs wraps the prompt body before adding
    // the gutter and background padding. AGK user turns are ACP text blocks.
    let wrap_options =
        RtOptions::new(content_width).wrap_algorithm(textwrap::WrapAlgorithm::FirstFit);
    let draft = text
        .trim_end_matches(['\r', '\n'])
        .split('\n')
        .flat_map(|line| {
            let logical = Line::from(line.replace('\t', "    "));
            adaptive_wrap_line(&logical, wrap_options.clone())
                .iter()
                .map(line_to_static)
                .collect::<Vec<_>>()
        })
        .collect();
    let mut rows = prefix_lines(
        draft,
        Span::styled("› ", surface::quiet().bold()),
        Span::raw("  "),
    );
    rows.insert(0, Line::default());
    rows.push(Line::default());
    for row in &mut rows {
        row.style = style;
        row.spans
            .push(Span::raw(" ".repeat(width.saturating_sub(row.width()))));
    }
    rows
}

fn wrap_rows(rows: &[Line<'static>], width: usize) -> Vec<Line<'static>> {
    rows.iter()
        .flat_map(|line| {
            word_wrap_line(line, width)
                .iter()
                .map(line_to_static)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn assistant_rows(source: &str, width: usize, streaming: bool) -> Vec<Line<'static>> {
    let rows = markdown::render(source, width, streaming);
    prefix_lines(rows, Span::styled("• ", surface::quiet()), Span::raw("  "))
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
    fn failed_tool_retains_arguments_in_the_preview_and_expanded_transcript() {
        let mut transcript = Transcript::default();
        transcript.update(&json!({
            "sessionUpdate":"tool_call", "toolCallId":"search","title":"fs.search",
            "rawInput":{"glob":"src/**/*.rs","query":"kitty"}
        }));
        transcript.update(&json!({
            "sessionUpdate":"tool_call_update","toolCallId":"search","status":"failed",
            "content":[{"type":"content","content":{"type":"text","text":"Search pattern is invalid"}}]
        }));
        let row = transcript.viewport(80, false).lines[0].to_string();
        assert!(row.contains("Search  “kitty”"));
        assert!(row.contains("in src/**/*.rs"));
        assert!(row.contains("Failed"));
        assert!(
            transcript.viewport(80, false).lines[1]
                .to_string()
                .contains("Search pattern is invalid")
        );
        assert!(transcript.activity_key(KeyCode::F(4).into()));
        assert!(transcript.activity_key(KeyCode::Enter.into()));
        let has_arguments = |rows: &TranscriptRows| {
            rows.lines
                .iter()
                .any(|line| line.to_string().contains(r#""query": "kitty""#))
        };
        assert!(has_arguments(transcript.viewport(80, false)));
        assert!(has_arguments(transcript.viewport(80, true)));
    }

    #[test]
    fn late_diffs_expand_on_the_original_activity_and_appear_in_the_pager() {
        let mut transcript = Transcript::default();
        transcript.update(&json!({"sessionUpdate":"tool_call","toolCallId":"edit","title":"Edit"}));
        transcript.update(&json!({
            "sessionUpdate":"tool_call_update", "toolCallId":"edit", "status":"completed",
            "content": [{"type":"diff","path":"src/main.rs","oldText":"fn before() {}","newText":"fn after() {}"}]
        }));
        let display = |lines: Vec<Line<'_>>| {
            lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let compact = display(transcript.viewport(80, false).lines.clone());
        assert!(compact.contains("▸ 1 changed"));
        assert!(!compact.contains("fn after()"));
        assert!(transcript.activity_key(KeyCode::F(4).into()));
        assert!(transcript.activity_key(KeyCode::Enter.into()));
        let expanded = display(transcript.viewport(80, false).lines.clone());
        assert!(expanded.contains("1 -fn before()"));
        assert!(expanded.contains("1 +fn after()"));
        assert!(transcript.activity_key(KeyCode::Left.into()));
        assert!(!display(transcript.viewport(80, false).lines.clone()).contains("fn after()"));
        assert!(display(transcript.viewport(80, true).lines.clone()).contains("fn after()"));
        assert!(display(transcript.diff_lines(80)).contains("src/main.rs"));
    }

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
        let live = transcript.viewport(80, false).lines.clone();
        transcript.finish();
        let saved = transcript.viewport(80, false).lines.clone();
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
