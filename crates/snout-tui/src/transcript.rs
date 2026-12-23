use std::time::Instant;
use std::{
    collections::{HashSet, VecDeque},
    ops::Range,
    path::PathBuf,
    sync::Arc,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use serde_json::Value;

use crate::bindings::Action;
use crate::selection::RowCopy;
use crate::surface;
use crate::text::{
    lines::{line_to_static, prefix_lines},
    safe_text,
    width::display_width,
    wrapping::{RtOptions, adaptive_wrap_line, word_wrap_line},
};
use crate::theme::Theme;

use self::diff::FileDiff;
use self::markdown::MarkdownStreamCollector;
use self::plan_card::PlanCard;
pub(crate) use self::plan_card::{ButtonAt, PlanButton};
use self::viewport::{RowBlock, Viewport};

pub(crate) mod diff;
pub(crate) mod fields;
pub(crate) mod highlight;
pub(crate) mod markdown;
pub(crate) mod pager;
mod pager_text;
mod plan_card;
mod shell;
mod ship_card;
mod test_card;
mod tool;
pub(crate) mod viewport;

const MESSAGE_INDENT: usize = 2;

const MAX_ENTRIES: usize = 512;
const MAX_ENTRY_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Transcript {
    workspace: PathBuf,
    theme: Theme,
    entries: VecDeque<Entry>,
    first_entry: usize,
    live: MarkdownStreamCollector,
    live_bytes: usize,
    live_dirty: bool,
    live_truncated: bool,
    focused: Option<String>,
    reveal: Option<String>,
    rendered: Option<TranscriptRows>,
    dirty_entry: Option<usize>,
    turn: Option<TurnActivity>,
    /// The newest user message that no longer fits in `entries`.
    evicted_prompt: Option<String>,
}

#[derive(Default)]
struct TurnActivity {
    first_entry: usize,
    calls: usize,
    files: HashSet<String>,
    added: usize,
    removed: usize,
}

impl TurnActivity {
    fn record(&mut self, entry: &mut Entry) {
        if let Entry::Tool { files, .. } = entry {
            self.calls += 1;
            for file in files {
                let (added, removed) = file.counts();
                if added + removed > 0 {
                    self.files.insert(file.path.clone());
                    self.added += added;
                    self.removed += removed;
                }
            }
        }
    }
}

pub(crate) struct TranscriptRows {
    width: u16,
    detailed: bool,
    pub lines: Vec<Line<'static>>,
    /// How to copy each row of `lines`.
    pub copies: Vec<RowCopy>,
    pub focused_row: Option<usize>,
    pub tools: Vec<ToolRow>,
    /// The buttons on plan cards, by row.
    pub plan_buttons: Vec<ButtonAt>,
    /// The first text row of each user message, with its entry.
    prompts: Vec<(usize, usize)>,
    blocks: Arc<[RowBlock]>,
    live_block: Option<RowBlock>,
    settled_rows: usize,
    settled_end_entry: usize,
}

impl TranscriptRows {
    /// The entry that drew `row`, and its first row.
    pub(crate) fn block_at(&self, row: usize) -> Option<(usize, usize)> {
        let index = self.blocks.partition_point(|block| block.end <= row);
        self.blocks
            .get(index)
            .or(self.live_block.as_ref())
            .filter(|block| (block.start..block.end).contains(&row))
            .map(|block| (block.entry, block.start))
    }

    /// Where the rows of `entry` start, if it is still shown.
    pub(crate) fn block_start(&self, entry: usize) -> Option<usize> {
        let index = self.blocks.partition_point(|block| block.entry < entry);
        self.blocks
            .get(index)
            .or(self.live_block.as_ref())
            .filter(|block| block.entry == entry)
            .map(|block| block.start)
    }

    pub fn window(&self, viewport: &mut Viewport, height: usize) -> Range<usize> {
        viewport.show_with_tail(
            self.blocks.clone(),
            self.live_block,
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
    pub disclosure: Option<usize>,
    end: usize,
    pub started: Option<Instant>,
    pub expandable: Option<String>,
}

/// The `sessionUpdate` a goal check comes as, live or replayed.
pub(crate) const GOAL_UPDATE: &str = "snout_goal";

/// What a goal check found, as the transcript says it.
fn goal_label(verdict: &str) -> (&'static str, ratatui::style::Style) {
    match verdict {
        "met" => ("Goal met", surface::ok()),
        "not_yet" => ("Not there yet", surface::accent_plain()),
        "stuck" => ("Goal needs you", surface::fault()),
        "cleared" => ("Goal cleared", surface::quiet()),
        "set" => ("Goal set", surface::accent_plain()),
        "planned" => ("Becomes a plan", surface::foreground()),
        "needs_you" => ("Goal needs you", surface::accent_plain()),
        _ => ("Goal not checked", surface::dim()),
    }
}

enum Entry {
    User {
        text: CappedText,
        /// What went with the text, in tray order, so a turn you scroll back to
        /// still says what the model saw.
        attachments: Vec<AttachmentRef>,
    },
    Summary(String),
    /// A plan's news: drafted, or waiting on the person.
    PlanDrafted {
        heading: &'static str,
        title: String,
        detail: String,
    },
    Notice {
        id: String,
        summary: String,
        detail: String,
        warning: bool,
        expanded: bool,
    },
    /// The agent was about to stop and its goal was checked.
    Goal {
        verdict: String,
        reason: String,
    },
    Assistant {
        source: String,
        truncated: bool,
        rendered: Option<(usize, AssistantRows)>,
    },
    Tool {
        id: String,
        parent: Option<String>,
        title: String,
        status: String,
        started: Option<Instant>,
        result: tool::ResultDetails,
        arguments: Option<Box<Value>>,
        command: Option<Vec<Line<'static>>>,
        text: Option<CappedText>,
        files: Vec<FileDiff>,
        expanded: bool,
    },
    /// The side pane shows the recipes: what they hold.
    Recipes(String),
    /// News of a ship: a mark, what happened, and about what.
    Ship {
        mark: &'static str,
        head: String,
        detail: String,
    },
    /// A revision of a plan draft, from `plan.write` (board 21).
    PlanCard(Box<PlanCard>),
}

/// An attachment a sent message keeps, for the row under its text.
#[derive(Clone)]
struct AttachmentRef {
    name: String,
    image: bool,
}

impl Entry {
    fn disclosure(&mut self) -> Option<(&str, &mut bool)> {
        match self {
            Self::Tool { id, expanded, .. } | Self::Notice { id, expanded, .. } => {
                Some((id, expanded))
            }
            _ => None,
        }
    }
}

impl Transcript {
    pub fn in_workspace(workspace: PathBuf) -> Self {
        Self {
            workspace,
            ..Self::default()
        }
    }

    pub fn set_theme(&mut self, theme: Theme) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        self.rendered = None;
        for entry in &mut self.entries {
            match entry {
                Entry::Assistant { rendered, .. } => *rendered = None,
                Entry::Tool { files, command, .. } => {
                    *command = None;
                    files.iter_mut().for_each(FileDiff::invalidate_render);
                }
                Entry::User { .. }
                | Entry::Notice { .. }
                | Entry::Goal { .. }
                | Entry::Summary(_)
                | Entry::PlanDrafted { .. }
                | Entry::Recipes(_)
                | Entry::Ship { .. }
                | Entry::PlanCard(_) => {}
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.live_bytes == 0
    }

    pub fn link_paths(&self) -> Vec<String> {
        let mut paths = HashSet::new();
        for entry in &self.entries {
            if let Entry::Tool {
                title,
                arguments,
                files,
                ..
            } = entry
            {
                if matches!(
                    title.as_str(),
                    "fs.read"
                        | "fs.write"
                        | "fs.edit"
                        | "fs.append"
                        | "fs.stat"
                        | "fs.exists"
                        | "fs.list"
                        | "skill.read"
                ) && let Some(path) = arguments.as_ref().and_then(|args| args["path"].as_str())
                    && path.len() <= 4096
                    && !path.is_empty()
                    && !path.chars().any(char::is_control)
                {
                    paths.insert(path.to_owned());
                }
                paths.extend(files.iter().map(|file| file.path.clone()));
            }
        }
        paths.into_iter().collect()
    }

    pub fn submit(&mut self, text: &str) {
        self.submit_with(text, &[]);
    }

    /// A sent message, with the names of the attachments that went with it.
    pub fn submit_with(&mut self, text: &str, attachments: &[String]) {
        self.finish();
        self.push(Entry::User {
            text: CappedText::new(safe_text(text)),
            attachments: attachments
                .iter()
                .map(|name| AttachmentRef {
                    name: safe_text(name),
                    image: is_image_name(name),
                })
                .collect(),
        });
    }

    pub fn begin_turn(&mut self) {
        self.turn = Some(TurnActivity {
            first_entry: self.first_entry + self.entries.len(),
            ..TurnActivity::default()
        });
    }

    pub fn summarize_turn(&mut self, elapsed: &str, tokens: Option<&str>) {
        let Some(mut turn) = self.turn.take() else {
            return;
        };
        for entry in self
            .entries
            .iter_mut()
            .skip(turn.first_entry.saturating_sub(self.first_entry))
        {
            turn.record(entry);
        }
        let mut summary = format!(
            "Worked {elapsed} · {} tool {}",
            turn.calls,
            if turn.calls == 1 { "call" } else { "calls" }
        );
        if !turn.files.is_empty() {
            let noun = if turn.files.len() == 1 {
                "file"
            } else {
                "files"
            };
            summary.push_str(&format!(
                " · {} {noun} +{} −{}",
                turn.files.len(),
                turn.added,
                turn.removed
            ));
        }
        if let Some(tokens) = tokens {
            summary.push_str(&format!(" · {tokens} tokens"));
        }
        self.push(Entry::Summary(summary));
    }

    /// The user message whose turn reaches row `top` of the last rendered
    /// rows, once that message's first line is above `top`. A message
    /// dropped to keep the transcript small still heads the rows it left.
    pub fn prompt_above(&self, top: usize) -> Option<&str> {
        let rows = self.rendered.as_ref()?;
        if top == 0 {
            return None;
        }
        let seen = rows.prompts.partition_point(|&(row, _)| row <= top);
        match rows.prompts[..seen].last() {
            Some(&(row, entry)) if row < top => {
                match self.entries.get(entry.checked_sub(self.first_entry)?) {
                    Some(Entry::User { text, .. }) => Some(text.value.as_str()),
                    _ => None,
                }
            }
            Some(_) => None,
            None => self.evicted_prompt.as_deref(),
        }
    }

    pub fn plan_drafted(
        &mut self,
        title: &str,
        task_count: usize,
        group_count: usize,
        open_question_count: usize,
    ) {
        self.finish();
        let task_word = if task_count == 1 { "task" } else { "tasks" };
        let group_word = if group_count == 1 { "group" } else { "groups" };
        let mut detail = format!("{task_count} {task_word} in {group_count} {group_word}");
        if open_question_count > 0 {
            let q_word = if open_question_count == 1 {
                "open question"
            } else {
                "open questions"
            };
            detail.push_str(&format!(" · {open_question_count} {q_word}"));
        }
        detail.push_str(" · nothing runs until you start it");
        self.push(Entry::PlanDrafted {
            heading: "Plan drafted",
            title: safe_text(title),
            detail,
        });
    }

    /// `/recipes` opened the side pane. Shown again in a row, the line is
    /// brought up to date.
    pub fn recipes_shown(&mut self, summary: String) {
        self.finish();
        if let Some(Entry::Recipes(shown)) = self.entries.back_mut() {
            *shown = summary;
            self.invalidate(self.entries.len() - 1);
        } else {
            self.push(Entry::Recipes(summary));
        }
    }

    /// One line about a ship.
    pub fn ship_line(&mut self, mark: &'static str, head: &str, detail: &str) {
        self.finish();
        self.push(Entry::Ship {
            mark,
            head: safe_text(head),
            detail: safe_text(detail),
        });
    }

    /// A running plan waits on the person: the one thing a plan writes into
    /// the conversation.
    pub fn plan_needs_you(&mut self, title: &str, asks: &str, answer_hint: &str) {
        self.finish();
        self.push(Entry::PlanDrafted {
            heading: "Plan needs you",
            title: safe_text(title),
            detail: format!("{} · {answer_hint}", safe_text(asks)),
        });
    }

    pub fn notice(&mut self, summary: &str, detail: &str, warning: bool) {
        self.finish();
        self.push(Entry::Notice {
            id: format!("notice-{}", self.first_entry + self.entries.len()),
            summary: safe_text(summary),
            detail: safe_text(detail),
            warning,
            expanded: false,
        });
    }

    pub fn remove_unsent(&mut self) {
        if self.live_bytes == 0 && matches!(self.entries.back(), Some(Entry::User { .. })) {
            self.entries.pop_back();
            self.invalidate(self.entries.len());
        }
    }

    fn user(&mut self, text: &str) {
        self.finish();
        let text = safe_text(text);
        if let Some(Entry::User { text: previous, .. }) = self.entries.back_mut() {
            previous.append(&text);
            self.invalidate(self.entries.len() - 1);
        } else {
            self.push(Entry::User {
                text: CappedText::new(text),
                attachments: Vec::new(),
            });
        }
    }

    fn push(&mut self, entry: Entry) {
        if self.entries.len() >= MAX_ENTRIES {
            if let Some(mut evicted) = self.entries.pop_front() {
                if let Entry::User { text, .. } = &evicted {
                    self.evicted_prompt = Some(text.value.clone());
                }
                if let Some(turn) = &mut self.turn
                    && self.first_entry >= turn.first_entry
                {
                    turn.record(&mut evicted);
                }
            }
            self.first_entry += 1;
            self.rendered = None;
        }
        let mut index = self.entries.len();
        if let Some(parent) = exploration_parent(&entry)
            && self.entries.back().and_then(exploration_parent) == Some(parent)
        {
            index -= 1;
        }
        self.invalidate(index);
        self.entries.push_back(entry);
    }

    fn invalidate(&mut self, index: usize) {
        let entry = self.first_entry + index;
        self.dirty_entry = Some(self.dirty_entry.map_or(entry, |earlier| earlier.min(entry)));
    }

    pub fn finish(&mut self) {
        let source = self.live.finalize_and_take_source();
        if !source.is_empty() {
            self.push(Entry::Assistant {
                source,
                truncated: self.live_truncated,
                rendered: None,
            });
        }
        self.live_bytes = 0;
        self.live_truncated = false;
    }

    pub fn end_turn(&mut self, cancelled: bool) {
        self.finish();
        let mut first_changed = None;
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if let Entry::Tool {
                status,
                started,
                result,
                ..
            } = entry
                && matches!(status.as_str(), "in_progress" | "pending")
            {
                *status = if cancelled {
                    "cancelled"
                } else {
                    "interrupted"
                }
                .to_owned();
                result.finish(started);
                first_changed.get_or_insert(index);
            }
        }
        if let Some(index) = first_changed {
            self.invalidate(index);
        }
    }

    pub fn has_live_answer(&self) -> bool {
        self.live_bytes != 0
    }

    pub fn latest_response(&self) -> Option<&str> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Assistant { source, .. } if !source.trim().is_empty() => Some(source.as_str()),
            _ => None,
        })
    }

    pub fn has_reply(&self) -> bool {
        self.entries
            .iter()
            .rev()
            .take_while(|entry| !matches!(entry, Entry::User { .. }))
            .any(|entry| matches!(entry, Entry::Assistant { source, .. } if !source.trim().is_empty()))
    }

    pub fn activity_focused(&self) -> bool {
        self.focused.is_some()
    }

    pub fn update(&mut self, update: &Value) {
        let replay = &update["_meta"][snout_core::stream::TURN_REPLAY_META];
        match replay["phase"].as_str() {
            Some("start") => {
                self.begin_turn();
                return;
            }
            Some("end") => {
                self.end_turn(false);
                if let Some(error) = replay["error"].as_str() {
                    self.notice(
                        error.lines().next().unwrap_or("The turn failed"),
                        error,
                        false,
                    );
                }
                let elapsed = crate::app::status::fmt_elapsed_compact(
                    replay["elapsedSecs"].as_u64().unwrap_or_default(),
                );
                let tokens = replay["tokens"]
                    .as_u64()
                    .filter(|tokens| *tokens > 0)
                    .map(crate::app::view::compact_count);
                self.summarize_turn(&elapsed, tokens.as_deref());
                return;
            }
            _ => {}
        }
        match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => {
                let start = update["_meta"][snout_core::stream::USER_MESSAGE_START_META] == true;
                if let Some(text) = update["content"]["text"].as_str() {
                    if start {
                        self.submit(text);
                    } else {
                        self.user(text);
                    }
                } else if update["content"]["type"] == "image" {
                    let name = update["_meta"][crate::app::attachments::NAME_META]
                        .as_str()
                        .unwrap_or("attachment");
                    let preceding = match self.entries.back() {
                        Some(Entry::User { text, .. }) if !start => &text.value,
                        _ => "",
                    };
                    let label = crate::app::attachments::image_label(name, preceding);
                    if start {
                        self.submit(&label);
                    } else {
                        self.user(&label);
                    }
                }
            }
            Some("agent_message_chunk") => {
                if let Some(text) = update["content"]["text"].as_str() {
                    let text = safe_text(text);
                    let remaining = MAX_ENTRY_BYTES - self.live_bytes;
                    let end = text.floor_char_boundary(remaining.min(text.len()));
                    if end < text.len() && !self.live_truncated {
                        self.live_truncated = true;
                        self.live_dirty = true;
                    }
                    if end > 0 {
                        self.live_dirty = true;
                        self.live_bytes += end;
                        self.live.push_delta(&text[..end]);
                    }
                }
            }
            Some("tool_call" | "tool_call_update") => self.tool(update),
            Some(GOAL_UPDATE) => {
                self.finish();
                self.push(Entry::Goal {
                    verdict: update["verdict"].as_str().unwrap_or_default().to_owned(),
                    reason: safe_text(update["reason"].as_str().unwrap_or_default()),
                });
            }
            _ => {}
        }
    }

    fn tool(&mut self, update: &Value) {
        let Some(id) = update["toolCallId"].as_str() else {
            return;
        };
        let status = update["status"].as_str().map(safe_text);
        let parent = update["_meta"][snout_core::stream::TOOL_PARENT_META].as_str();
        let title = update["title"].as_str().map(safe_text);
        let mut result = tool::ResultDetails::from_acp(
            &update["_meta"][snout_core::stream::PROCESS_RESULT_META],
        );
        result.set_ship(&update["_meta"]);
        result.set_test(&update["_meta"][snout_agent::recipes::TEST_REPORT_META]);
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
            .map(|text| CappedText::new(safe_text(text)));
        let files: Vec<_> = update["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| FileDiff::from_acp(part, &self.workspace))
            .take(snout_core::ToolFileChange::MAX_FILES)
            .collect();
        let index = self
            .entries
            .iter()
            .enumerate()
            .rev()
            .take_while(|(index, _)| {
                self.turn
                    .as_ref()
                    .is_none_or(|turn| self.first_entry + index >= turn.first_entry)
            })
            .find_map(|(index, entry)| {
                matches!(entry, Entry::Tool { id: existing, .. } if existing == id).then_some(index)
            });
        if let Some(index) = index
            && let Entry::Tool {
                title: previous_title,
                parent: previous_parent,
                status: previous_status,
                started,
                result: previous_result,
                arguments: previous_arguments,
                command: previous_command,
                text: previous_text,
                files: previous_files,
                ..
            } = &mut self.entries[index]
        {
            let grouping_changed = title.as_ref().is_some_and(|title| title != previous_title)
                || parent.is_some_and(|parent| previous_parent.as_deref() != Some(parent))
                || (!files.is_empty() && previous_files.is_empty());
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
                } else if status != "pending" {
                    result.finish(started);
                }
                if !keep_decision {
                    *previous_status = status;
                }
            }
            previous_result.merge(result);
            if let Some(arguments) = arguments
                && previous_arguments.as_deref() != Some(arguments)
            {
                *previous_arguments = Some(Box::new(arguments.clone()));
                *previous_command = None;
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
                    } else if previous_files.len() < snout_core::ToolFileChange::MAX_FILES {
                        previous_files.push(file);
                    }
                }
            }
            self.invalidate(if grouping_changed {
                index.saturating_sub(1)
            } else {
                index
            });
        } else {
            self.finish();
            self.push(Entry::Tool {
                id: id.to_owned(),
                parent: parent.map(str::to_owned),
                title: title.unwrap_or_else(|| "Tool".to_owned()),
                started: (status.as_deref() == Some("in_progress")).then(Instant::now),
                result,
                status: status.unwrap_or_default(),
                arguments: arguments.cloned().map(Box::new),
                command: None,
                text,
                files,
                expanded: false,
            });
        }
        self.plan_written(id, update);
        self.goal_planned(id, update);
    }

    /// A `goal.plan` that went through: the goal is on its way to a plan,
    /// and the call shows as the line that says why.
    fn goal_planned(&mut self, id: &str, update: &Value) {
        let planned = &update["_meta"][snout_core::stream::GOAL_PLAN_META];
        if !planned.is_object() {
            return;
        }
        let Some(index) = self.entries.iter().rposition(|entry| {
            matches!(entry, Entry::Tool { id: existing, title, status, .. }
                if existing == id
                    && title == snout_agent::plan::GOAL_PLAN_TOOL
                    && status == "completed")
        }) else {
            return;
        };
        let mut reason = safe_text(planned["reason"].as_str().unwrap_or_default());
        if planned["snapshot"] == true {
            reason.push_str(" · from a snapshot of the changes");
        }
        self.entries[index] = Entry::Goal {
            verdict: "planned".to_owned(),
            reason,
        };
        self.invalidate(index);
    }

    /// A `plan.write` that went through becomes a revision of its draft's
    /// card, and the revision before folds to a line.
    fn plan_written(&mut self, id: &str, update: &Value) {
        let written = &update["_meta"][snout_core::stream::PLAN_WRITE_META];
        if !written.is_object() {
            return;
        }
        let Some(index) = self.entries.iter().rposition(|entry| {
            matches!(entry, Entry::Tool { id: existing, title, status, .. }
                if existing == id
                    && title == snout_agent::plan::PLAN_WRITE_TOOL
                    && status == "completed")
        }) else {
            return;
        };
        let Entry::Tool { arguments, .. } = &self.entries[index] else {
            return;
        };
        let Some(plan) = arguments
            .as_deref()
            .and_then(|arguments| arguments["plan"].as_str())
            .and_then(|text| snout_agent::plan::parse(text).ok())
        else {
            return;
        };
        let slug = written["slug"]
            .as_str()
            .filter(|slug| snout_agent::plan::is_valid_slug(slug))
            .map_or_else(|| plan.front_matter.plan.clone(), str::to_owned);
        let previous = self
            .entries
            .iter()
            .take(index)
            .rposition(|entry| matches!(entry, Entry::PlanCard(card) if card.slug == slug));
        let card = match previous.map(|at| &self.entries[at]) {
            Some(Entry::PlanCard(before)) => PlanCard::new(slug, plan, Some(before)),
            _ => PlanCard::new(slug, plan, None),
        };
        if let Some(at) = previous
            && let Entry::PlanCard(before) = &mut self.entries[at]
        {
            before.latest = false;
            self.invalidate(at);
        }
        self.entries[index] = Entry::PlanCard(Box::new(card));
        self.invalidate(index);
    }

    /// The draft `slug` started: its newest card folds to a line.
    pub(crate) fn plan_started(&mut self, slug: &str) {
        if let Some(at) = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry, Entry::PlanCard(card) if card.slug == slug))
            && let Entry::PlanCard(card) = &mut self.entries[at]
        {
            card.started = true;
            self.invalidate(at);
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
        let previous = self.rendered.take();
        let dirty = self.dirty_entry.take();
        if dirty.is_none()
            && let Some(mut rows) = previous
        {
            if self.live_dirty {
                self.render_live(&mut rows, false);
            }
            return self.rendered.insert(rows);
        }
        let rows = self.render_lines(width, detailed, previous.zip(dirty));
        self.rendered.insert(rows)
    }

    fn render_live(&mut self, rows: &mut TranscriptRows, rebuild: bool) {
        self.live_dirty = false;
        if self.live_bytes == 0 {
            return;
        }
        let start = rows.settled_rows;
        if start != 0 && rows.lines.len() == start {
            rows.lines.push(Line::default());
        }
        rows.copies.resize(rows.lines.len(), RowCopy::default());
        let content_start = start + usize::from(start != 0);
        let width = usize::from(rows.width)
            .saturating_sub(MESSAGE_INDENT + 1)
            .max(1);
        self.live.update_rows(
            &mut rows.lines,
            &mut rows.copies,
            content_start,
            width,
            rebuild,
        );
        if self.live_truncated {
            rows.lines.push(truncated_row(usize::from(rows.width)));
        }
        rows.copies.resize(rows.lines.len(), RowCopy::default());
        let block = RowBlock {
            entry: self.first_entry + self.entries.len(),
            start,
            end: rows.lines.len(),
        };
        rows.live_block = (start < block.end).then_some(block);
    }

    fn render_lines(
        &mut self,
        width: u16,
        detailed: bool,
        previous: Option<(TranscriptRows, usize)>,
    ) -> TranscriptRows {
        let (
            mut out,
            mut copies,
            mut focused_row,
            mut tools,
            mut plan_buttons,
            mut prompts,
            mut blocks,
            mut index,
        ) = if let Some((mut rows, dirty)) = previous {
            let settled = &rows.blocks;
            let (keep, next, row) = if dirty >= rows.settled_end_entry {
                (settled.len(), rows.settled_end_entry, rows.settled_rows)
            } else {
                let first = settled
                    .partition_point(|block| block.entry <= dirty)
                    .saturating_sub(1);
                settled
                    .get(first)
                    .map_or((0, self.first_entry, 0), |block| {
                        (first, block.entry, block.start)
                    })
            };
            rows.lines.truncate(row);
            rows.copies.truncate(row);
            rows.tools
                .truncate(rows.tools.partition_point(|tool| tool.row < row));
            rows.plan_buttons
                .truncate(rows.plan_buttons.partition_point(|button| button.row < row));
            rows.prompts
                .truncate(rows.prompts.partition_point(|&(prompt, _)| prompt < row));
            (
                rows.lines,
                rows.copies,
                rows.focused_row.filter(|&focused| focused < row),
                rows.tools,
                rows.plan_buttons,
                rows.prompts,
                settled[..keep].to_vec(),
                next - self.first_entry,
            )
        } else {
            (
                Vec::new(),
                Vec::new(),
                None,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::with_capacity(self.entries.len() + 1),
                0,
            )
        };
        let viewport_width = width;
        let width = usize::from(width);
        let content_width = width.saturating_sub(MESSAGE_INDENT + 1).max(1);
        if out.is_empty() && self.first_entry > 0 {
            let count = self.first_entry;
            let noun = if count == 1 { "entry" } else { "entries" };
            out.push(Line::styled(
                surface::fit(
                    &format!("  … {count} earlier {noun} hidden · /export for conversation"),
                    width,
                ),
                surface::quiet(),
            ));
        }
        let entries = self.entries.make_contiguous();
        while index < entries.len() {
            let end = if detailed {
                index + 1
            } else {
                activity_end(entries, index)
            };
            let start = if index == 0 { 0 } else { out.len() };
            if !out.is_empty() {
                out.push(Line::default());
            }
            if !detailed && exploration_parent(&entries[index]).is_some() {
                let row = out.len();
                let group = &entries[index..end];
                if let Entry::Tool { id, expanded, .. } = &group[0] {
                    let focused = self.focused.as_ref() == Some(id);
                    if focused {
                        focused_row = Some(row);
                    }
                    let started = group
                        .iter()
                        .filter_map(|entry| match entry {
                            Entry::Tool { started, .. } => *started,
                            _ => None,
                        })
                        .min();
                    out.extend(exploration_rows(group, width, *expanded, focused, detailed));
                    let disclosure = out.len() - 1;
                    tools.push(ToolRow {
                        row,
                        end: out.len(),
                        started,
                        expandable: Some(id.clone()),
                        disclosure: Some(disclosure),
                    });
                }
            } else {
                match &mut entries[index] {
                    Entry::Summary(text) => out.push(Line::styled(
                        surface::fit(&format!("  {text}"), width),
                        surface::secondary(),
                    )),
                    Entry::Recipes(summary) => {
                        out.push(crate::app::plans::recipes_shown_line(summary, width));
                    }
                    Entry::Ship { mark, head, detail } => {
                        out.push(ship_card::news_line(mark, head, detail, width));
                    }
                    Entry::PlanDrafted {
                        heading,
                        title,
                        detail,
                    } => {
                        let glyph = crate::app::plans::plan_glyph_style();
                        let title_budget = width.saturating_sub(4 + heading.len()).max(1);
                        out.push(Line::from(vec![
                            Span::styled("◇ ", glyph),
                            Span::styled(
                                *heading,
                                surface::foreground().add_modifier(ratatui::style::Modifier::BOLD),
                            ),
                            Span::raw("  "),
                            Span::styled(surface::fit(title, title_budget), surface::foreground()),
                        ]));
                        let wrapped = wrap_rows(&[Line::raw(detail.clone())], content_width);
                        for line in wrapped {
                            out.push(Line::from(vec![
                                Span::raw("  "),
                                Span::styled(line.to_string(), surface::quiet()),
                            ]));
                        }
                    }
                    Entry::Goal { verdict, reason } => {
                        let (label, style) = goal_label(verdict);
                        // The goal on its way to a plan wears the plan's mark.
                        let glyph = if verdict == "planned" {
                            Span::styled("◇ ", crate::app::plans::plan_glyph_style())
                        } else {
                            Span::styled("◎ ", style)
                        };
                        let mut spans = vec![
                            glyph,
                            Span::styled(label, style.add_modifier(ratatui::style::Modifier::BOLD)),
                        ];
                        let lead = 2 + display_width(label) + 2;
                        let wrapped = if reason.is_empty() {
                            Vec::new()
                        } else {
                            wrap_rows(
                                &[Line::raw(reason.clone())],
                                content_width.saturating_sub(lead).max(1),
                            )
                        };
                        let mut rows = wrapped.into_iter();
                        if let Some(first) = rows.next() {
                            spans.push(Span::raw("  "));
                            spans.push(Span::styled(first.to_string(), surface::quiet()));
                        }
                        out.push(Line::from(spans));
                        for row in rows {
                            out.push(Line::from(vec![
                                Span::raw(" ".repeat(lead)),
                                Span::styled(row.to_string(), surface::quiet()),
                            ]));
                        }
                    }
                    Entry::Notice {
                        id,
                        summary,
                        detail,
                        warning,
                        expanded,
                    } => {
                        let row = out.len();
                        let focused = !detailed && self.focused.as_ref() == Some(id);
                        if focused {
                            focused_row = Some(row);
                        }
                        let open = detailed || *expanded;
                        let tone = if *warning {
                            surface::warning()
                        } else {
                            surface::ink(
                                ratatui::style::Color::Red,
                                ratatui::style::Color::LightRed,
                            )
                        };
                        let marker = if *warning { "! " } else { "× " };
                        out.push(Line::from(vec![
                            Span::styled(marker, tone),
                            Span::styled(
                                surface::fit(summary, width.saturating_sub(2)),
                                if focused { surface::selected() } else { tone },
                            ),
                        ]));
                        if open {
                            let details = detail
                                .lines()
                                .map(|line| Line::raw(line.to_owned()))
                                .collect::<Vec<_>>();
                            out.extend(prefix_lines(
                                wrap_rows(&details, content_width),
                                Span::raw("  "),
                                Span::raw("  "),
                            ));
                        }
                        let disclosure = (!detailed).then(|| {
                            let row = out.len();
                            out.push(details_label(open));
                            row
                        });
                        tools.push(ToolRow {
                            row,
                            end: out.len(),
                            started: None,
                            expandable: Some(id.clone()),
                            disclosure,
                        });
                    }
                    Entry::User { text, attachments } => {
                        // The rows open with a blank line above the text.
                        prompts.push((out.len() + 1, self.first_entry + index));
                        let (rows, row_copies) = user_rows(&text.value, width, content_width);
                        copies.resize(out.len(), RowCopy::default());
                        copies.extend(row_copies);
                        out.extend(rows);
                        if text.truncated {
                            out.push(truncated_row(width));
                        }
                        if !attachments.is_empty() {
                            out.push(attachments_row(attachments, width));
                        }
                    }
                    Entry::Assistant {
                        source,
                        truncated,
                        rendered,
                    } => {
                        let (cached_width, rows) = rendered.get_or_insert_with(|| {
                            (content_width, assistant_rows(source, content_width, false))
                        });
                        if *cached_width != content_width {
                            *rows = assistant_rows(source, content_width, false);
                            *cached_width = content_width;
                        }
                        copies.resize(out.len(), RowCopy::default());
                        copies.extend(rows.copies.iter().copied());
                        out.extend(rows.lines.iter().cloned());
                        if *truncated {
                            out.push(truncated_row(width));
                        }
                    }
                    Entry::PlanCard(card) => {
                        let row = out.len();
                        let (lines, buttons) = card.rows(width);
                        plan_buttons.extend(buttons.into_iter().map(|mut button| {
                            button.row += row;
                            button
                        }));
                        out.extend(lines);
                    }
                    Entry::Tool {
                        id,
                        parent,
                        title,
                        status,
                        started,
                        result,
                        arguments,
                        command,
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
                        let command: &[Line<'static>] = if title == "process.run" {
                            command.get_or_insert_with(|| {
                                arguments
                                    .as_deref()
                                    .and_then(shell::lines)
                                    .unwrap_or_default()
                            })
                        } else {
                            &[][..]
                        };
                        let activity = tool::Activity {
                            tool: title,
                            status,
                            arguments: arguments.as_deref(),
                            command,
                            text: text.as_ref().map(|text| text.value.as_str()),
                            result,
                            detailed,
                        };
                        if !detailed && !files.is_empty() {
                            out.extend(edit_rows(&activity, files, width, focused, open));
                        } else if parent.is_some() {
                            out.extend(prefix_lines(
                                activity.rows(width.saturating_sub(4), focused, open),
                                Span::styled("  ↳ ", surface::quiet()),
                                Span::raw("    "),
                            ));
                        } else {
                            out.extend(activity.rows(width, focused, open));
                        }
                        if open && (files.is_empty() || detailed) {
                            out.extend(file_rows(files, content_width));
                        }
                        if text.as_ref().is_some_and(|text| text.truncated) {
                            out.push(Line::styled(
                                surface::fit("  … Tool output truncated", width),
                                surface::quiet(),
                            ));
                        }
                        let disclosure = (!detailed && expandable).then(|| {
                            let row = out.len();
                            out.push(details_label(open));
                            row
                        });
                        tools.push(ToolRow {
                            row,
                            end: out.len(),
                            started: *started,
                            expandable: expandable.then(|| id.clone()),
                            disclosure,
                        });
                    }
                }
            }
            copies.resize(out.len(), RowCopy::default());
            if start < out.len() {
                blocks.push(RowBlock {
                    entry: self.first_entry + index,
                    start,
                    end: out.len(),
                });
            }
            index = end;
        }
        let mut rows = TranscriptRows {
            width: viewport_width,
            detailed,
            settled_rows: out.len(),
            live_block: None,
            settled_end_entry: self.first_entry + self.entries.len(),
            lines: out,
            copies,
            focused_row,
            tools,
            plan_buttons,
            prompts,
            blocks: blocks.into(),
        };
        self.render_live(&mut rows, true);
        rows
    }

    pub fn clear_activity_focus(&mut self) {
        if self.focused.take().is_some() {
            self.rendered = None;
        }
    }

    pub fn toggle_tool(&mut self, tool: &str) {
        if let Some((_, expanded)) = self
            .entries
            .iter_mut()
            .filter_map(Entry::disclosure)
            .find(|(id, _)| *id == tool)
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
            || (self.focused.is_none() && !Action::Calls.matches(key))
        {
            return false;
        }
        let entries = self.entries.make_contiguous();
        let mut activities = Vec::new();
        let mut index = 0;
        while index < entries.len() {
            if let Entry::Tool {
                id,
                arguments,
                text,
                files,
                ..
            } = &entries[index]
                && (exploration_parent(&entries[index]).is_some()
                    || arguments.is_some()
                    || text.is_some()
                    || !files.is_empty())
            {
                activities.push((index, id.clone()));
            } else if let Entry::Notice { id, .. } = &entries[index] {
                activities.push((index, id.clone()));
            }
            index = activity_end(entries, index);
        }
        let focused = activities
            .iter()
            .position(|(_, id)| Some(id) == self.focused.as_ref());
        if Action::Calls.matches(key) {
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
                if let Some((id, expanded)) = self.entries[activities[focused].0].disclosure() {
                    *expanded = match key.code {
                        KeyCode::Left => false,
                        KeyCode::Right => true,
                        _ => !*expanded,
                    };
                    if *expanded {
                        self.reveal = Some(id.to_owned());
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

fn exploration_parent(entry: &Entry) -> Option<Option<&str>> {
    match entry {
        Entry::Tool {
            title,
            parent,
            files,
            ..
        } if files.is_empty() && tool::is_exploration(title) => Some(parent.as_deref()),
        _ => None,
    }
}

fn activity_end(entries: &[Entry], index: usize) -> usize {
    let Some(parent) = exploration_parent(&entries[index]) else {
        return index + 1;
    };
    index
        + 1
        + entries[index + 1..]
            .iter()
            .take_while(|entry| exploration_parent(entry) == Some(parent))
            .count()
}

fn details_label(open: bool) -> Line<'static> {
    Line::styled(
        if open {
            "  − Hide details"
        } else {
            "  + Show details"
        },
        surface::quiet(),
    )
}

fn activity_heading(text: &str, focused: bool) -> Line<'static> {
    let style = if focused {
        surface::selected()
    } else {
        Style::new().bold()
    };
    Line::from(vec![
        Span::styled("• ", surface::quiet()),
        Span::styled(text.to_owned(), style),
    ])
}

fn exploration_rows(
    group: &[Entry],
    width: usize,
    open: bool,
    detailed: bool,
    focused: bool,
) -> Vec<Line<'static>> {
    let running = group.iter().any(|entry| matches!(entry, Entry::Tool { status, .. } if matches!(status.as_str(), "in_progress" | "pending")));
    let failed = group.iter().filter(|entry| matches!(entry, Entry::Tool { status, .. } if matches!(status.as_str(), "failed" | "denied" | "cancelled" | "interrupted"))).count();
    let verb = if running { "Exploring" } else { "Explored" };
    let heading = if failed > 0 {
        format!("{verb} · {failed} unsuccessful")
    } else {
        verb.to_owned()
    };
    let mut rows = vec![activity_heading(&heading, focused)];
    for (index, entry) in group
        .iter()
        .enumerate()
        .take(if open { group.len() } else { 3 })
    {
        if let Entry::Tool {
            title,
            status,
            arguments,
            text,
            result,
            ..
        } = entry
        {
            let activity = tool::Activity {
                tool: title,
                status,
                arguments: arguments.as_deref(),
                command: &[],
                text: text.as_ref().map(|text| text.value.as_str()),
                result,
                detailed,
            };
            rows.extend(prefix_lines(
                if open {
                    activity.rows(width.saturating_sub(4), false, true)
                } else {
                    activity.exploration_preview(width.saturating_sub(4))
                },
                Span::styled(if index == 0 { "  └ " } else { "    " }, surface::quiet()),
                Span::raw("    "),
            ));
        }
    }
    if !open && group.len() > 3 {
        let extra = group.len() - 3;
        let unit = if extra == 1 { "call" } else { "calls" };
        rows.push(Line::styled(
            format!("    … {extra} more {unit}"),
            surface::quiet(),
        ));
    }
    rows.push(details_label(open));
    rows
}

fn edit_rows(
    activity: &tool::Activity<'_>,
    files: &mut [FileDiff],
    width: usize,
    focused: bool,
    open: bool,
) -> Vec<Line<'static>> {
    let (added, removed) = files
        .iter_mut()
        .map(FileDiff::counts)
        .fold((0, 0), |(a, d), (add, remove)| (a + add, d + remove));
    let count = files.len();
    let unit = if count == 1 { "file" } else { "files" };
    let mut heading = activity_heading(&format!("Edited {count} {unit}"), focused);
    heading.spans.extend(diff_count(added, removed));
    let mut rows = vec![heading];
    if open {
        rows.extend(activity.rows(width, false, true).into_iter().skip(1));
        rows.extend(file_rows(files, width.saturating_sub(2)));
        return rows;
    }
    for file in files.iter_mut().take(3) {
        let (added, removed) = file.counts();
        let mut label = vec![
            Span::styled("  └ ", surface::quiet()),
            Span::styled(
                surface::fit(&file.path, width.saturating_sub(19)),
                surface::accent().underlined(),
            ),
        ];
        label.extend(diff_count(added, removed));
        rows.push(Line::from(label));
        let mut changes = file.lines(width.saturating_sub(2)).iter().filter(|line| {
            line.spans
                .get(1)
                .is_some_and(|span| matches!(span.content.as_ref(), "+" | "-"))
        });
        for line in changes.by_ref().take(3) {
            let mut line = line.clone();
            line.spans.insert(0, Span::raw("  "));
            rows.push(line);
        }
        if changes.next().is_some() {
            rows.push(Line::styled("     ⋮", surface::quiet()));
        }
    }
    if count > 3 {
        let extra = count - 3;
        let unit = if extra == 1 { "file" } else { "files" };
        rows.push(Line::styled(
            format!("    … {extra} more {unit}"),
            surface::quiet(),
        ));
    }
    rows
}

fn diff_count(added: usize, removed: usize) -> [Span<'static>; 4] {
    use ratatui::style::Color;
    [
        Span::raw(" ("),
        Span::styled(
            format!("+{added}"),
            surface::ink(Color::Green, Color::LightGreen),
        ),
        Span::styled(
            format!(" -{removed}"),
            surface::ink(Color::Red, Color::LightRed),
        ),
        Span::raw(")"),
    ]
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

fn user_rows(text: &str, width: usize, content_width: usize) -> (Vec<Line<'static>>, Vec<RowCopy>) {
    let style = surface::prompt_style(true);
    // Codex's history_cell/messages.rs wraps the prompt body before adding
    // the gutter and background padding. Snout user turns are ACP text blocks.
    let wrap_options =
        RtOptions::new(content_width).wrap_algorithm(textwrap::WrapAlgorithm::FirstFit);
    let draft = text
        .trim_end_matches(['\r', '\n'])
        .split('\n')
        .enumerate()
        .flat_map(|(index, line)| {
            let expanded = line.replace('\t', "    ");
            let logical = if index == 0 && (expanded == "/plan" || expanded.starts_with("/plan ")) {
                let rest = expanded.strip_prefix("/plan").unwrap_or_default();
                Line::from(vec![
                    Span::styled("/plan", surface::accent_plain()),
                    Span::raw(rest.to_owned()),
                ])
            } else {
                Line::from(expanded)
            };
            let rows: Vec<_> = adaptive_wrap_line(&logical, wrap_options.clone())
                .iter()
                .map(line_to_static)
                .collect();
            let joins = crate::selection::wrap_joins(&logical, &rows, [0, 0]);
            rows.into_iter().zip(joins).collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let (draft, joins): (Vec<_>, Vec<_>) = draft.into_iter().unzip();
    let mut copies = vec![RowCopy::default()];
    copies.extend(markdown::gutter_copies(&joins));
    copies.push(RowCopy::default());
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
    (rows, copies)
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

/// The attachments that went with a message, muted, under its text: an image
/// with a beam icon, a file with a muted one.
fn attachments_row(attachments: &[AttachmentRef], width: usize) -> Line<'static> {
    let style = surface::prompt_style(true);
    let mut line = Line::default().style(style);
    line.spans.push(Span::raw("  "));
    for (index, attachment) in attachments.iter().enumerate() {
        if index > 0 {
            line.spans.push(Span::raw("   "));
        }
        let icon = if attachment.image { "▣ " } else { "▤ " };
        line.spans.push(Span::styled(
            icon,
            if attachment.image {
                surface::secondary()
            } else {
                surface::quiet()
            },
        ));
        line.spans
            .push(Span::styled(attachment.name.clone(), surface::quiet()));
    }
    if line.width() > width {
        line = Line::styled(surface::fit(&line.to_string(), width), style);
    } else {
        line.spans
            .push(Span::raw(" ".repeat(width.saturating_sub(line.width()))));
    }
    line
}

/// Whether a sent attachment was an image, from its name.
fn is_image_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        matches!(
            extension.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp"
        )
    })
}

/// An answer's rows, with how to copy each.
struct AssistantRows {
    lines: Vec<Line<'static>>,
    copies: Vec<RowCopy>,
}

fn assistant_rows(source: &str, width: usize, streaming: bool) -> AssistantRows {
    let rendered = markdown::render_rows(source, width, streaming);
    AssistantRows {
        copies: markdown::gutter_copies(&rendered.joins).collect(),
        lines: prefix_lines(
            rendered.lines,
            Span::styled("• ", surface::quiet()),
            Span::raw("  "),
        ),
    }
}

fn truncated_row(width: usize) -> Line<'static> {
    Line::styled(
        surface::fit("  … Text truncated · /export for full text", width),
        surface::quiet(),
    )
}

struct CappedText {
    value: String,
    truncated: bool,
}

impl CappedText {
    fn new(mut value: String) -> Self {
        let limit = value.floor_char_boundary(value.len().min(MAX_ENTRY_BYTES));
        let truncated = limit < value.len();
        value.truncate(limit);
        Self { value, truncated }
    }

    fn append(&mut self, text: &str) {
        let remaining = MAX_ENTRY_BYTES - self.value.len();
        let end = text.floor_char_boundary(remaining.min(text.len()));
        self.truncated |= end < text.len();
        self.value.push_str(&text[..end]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn live_updates_keep_settled_line_storage_and_mark_truncated_text() {
        let mut transcript = Transcript::default();
        transcript.submit("Retain this prompt");
        let prompt_ptr = |rows: &TranscriptRows| {
            rows.lines
                .iter()
                .flat_map(|row| &row.spans)
                .find(|span| span.content == "Retain this prompt")
                .unwrap()
                .content
                .as_ptr()
        };
        let settled = prompt_ptr(transcript.viewport(80, false));
        let chunk = |text: &str| json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}});
        transcript.update(&chunk("Start.\n\nNext paragraph."));
        assert_eq!(prompt_ptr(transcript.viewport(80, false)), settled);
        transcript.update(&chunk(&"Mixed text.\n\n".repeat(MAX_ENTRY_BYTES / 10)));
        let live = transcript.viewport(80, false);
        assert_eq!(prompt_ptr(live), settled);
        assert!(
            live.lines
                .last()
                .unwrap()
                .to_string()
                .contains("Text truncated · /export")
        );
        transcript.finish();
        assert!(
            transcript
                .viewport(80, false)
                .lines
                .last()
                .unwrap()
                .to_string()
                .contains("Text truncated · /export")
        );
    }

    #[test]
    fn the_message_that_started_the_rows_on_screen_is_found_once_it_scrolls_away() {
        let chunk = |text: &str| json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}});
        let mut transcript = Transcript::default();
        transcript.submit("first question");
        transcript.update(&chunk(&"An answer paragraph.\n\n".repeat(12)));
        transcript.finish();
        transcript.submit("second\nquestion");
        transcript.update(&chunk("A short answer."));
        transcript.finish();
        let rows = transcript.viewport(80, false);
        let [(first, _), (second, _)] = rows.prompts[..] else {
            panic!("two prompts: {:?}", rows.prompts);
        };
        assert!(rows.lines[first].to_string().contains("first question"));
        assert!(rows.lines[second].to_string().contains("second"));
        assert_eq!(transcript.prompt_above(0), None);
        assert_eq!(transcript.prompt_above(first), None);
        assert_eq!(transcript.prompt_above(first + 1), Some("first question"));
        assert_eq!(transcript.prompt_above(second - 1), Some("first question"));
        assert_eq!(transcript.prompt_above(second), None);
        assert_eq!(
            transcript.prompt_above(second + 1),
            Some("second\nquestion")
        );

        let mut transcript = Transcript::default();
        transcript.submit("a long task");
        for index in 0..MAX_ENTRIES {
            transcript.notice(&format!("step {index}"), "", false);
        }
        transcript.viewport(80, false);
        assert_eq!(transcript.prompt_above(0), None);
        assert_eq!(transcript.prompt_above(4), Some("a long task"));
    }

    #[test]
    fn transcript_marks_eviction_at_the_beginning_of_the_retained_history() {
        let mut transcript = Transcript::default();
        for index in 0..MAX_ENTRIES + 2 {
            transcript.submit(&format!("Prompt {index}"));
        }
        let rows = transcript.viewport(100, false);
        assert!(
            rows.lines[0]
                .to_string()
                .contains("2 earlier entries hidden")
        );
        let mut viewport = Viewport::default();
        rows.window(&mut viewport, 8);
        viewport.first();
        assert_eq!(rows.window(&mut viewport, 8).start, 0);
    }

    #[test]
    fn replay_keeps_adjacent_user_messages_separate_but_combines_attachment_chunks() {
        use snout_core::stream::USER_MESSAGE_START_META;

        let mut transcript = Transcript::default();
        for text in ["original request", "steering instruction"] {
            transcript.update(&json!({
                "sessionUpdate":"user_message_chunk",
                "_meta":{(USER_MESSAGE_START_META):true},
                "content":{"type":"text","text":text}
            }));
        }
        transcript.update(&json!({
            "sessionUpdate":"user_message_chunk",
            "_meta":{(crate::app::attachments::NAME_META):"fixture.png"},
            "content":{"type":"image"}
        }));
        let rows: Vec<_> = transcript
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::User { text, .. } => Some(text.value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            [
                "original request",
                "steering instruction [Image: fixture.png]"
            ]
        );
    }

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
        let collapsed = &transcript.viewport(80, false).lines;
        let row = collapsed[1].to_string();
        assert!(row.contains("Search  “kitty”"));
        assert!(row.contains("in src/**/*.rs"));
        assert!(row.contains("Failed"));
        assert!(
            collapsed[2]
                .to_string()
                .contains("Search pattern is invalid")
        );
        assert!(transcript.activity_key(KeyCode::F(4).into()));
        assert!(transcript.activity_key(KeyCode::Enter.into()));
        let has_arguments = |rows: &TranscriptRows| {
            rows.lines
                .iter()
                .any(|line| line.to_string().contains("query  kitty"))
        };
        assert!(has_arguments(transcript.viewport(80, false)));
        assert!(has_arguments(transcript.viewport(80, true)));
    }

    #[test]
    fn an_opened_row_reads_its_arguments_and_result_as_fields() {
        let mut transcript = Transcript::default();
        transcript.update(&json!({
            "sessionUpdate":"tool_call", "toolCallId":"fetch", "title":"net.fetch", "status":"completed",
            "rawInput":{"url": "https://docs.rs/ratatui/latest/ratatui/", "max_length": 8000, "raw": true},
            "content":[{"type":"content","content":{"type":"text","text":"8,000 chars"}}]
        }));
        let rows = |transcript: &mut Transcript, detailed: bool| -> Vec<String> {
            transcript
                .viewport(120, detailed)
                .lines
                .iter()
                .map(|line| line.to_string())
                .collect()
        };
        // The closed row keeps its one-line summary.
        let closed = rows(&mut transcript, false);
        assert!(
            closed[0].contains("Fetch  https://docs.rs/ratatui/latest/ratatui/"),
            "{closed:?}"
        );
        assert!(transcript.activity_key(KeyCode::F(4).into()));
        assert!(transcript.activity_key(KeyCode::Enter.into()));
        // The opened row draws the tool's ID under the └, then its arguments
        // and result in two columns, as the dock does; no JSON reaches the screen.
        let opened = rows(&mut transcript, false);
        assert_eq!(
            opened,
            [
                "✓ Fetch  https://docs.rs/ratatui/latest/ratatui/",
                "  └ net.fetch",
                "    url         https://docs.rs/ratatui/latest/ratatui/",
                "    max length  8,000",
                "    raw         yes",
                "    result      8,000 chars",
                "  − Hide details",
            ]
        );
        // Field names are muted and values are in the foreground colour.
        let line = transcript
            .viewport(120, false)
            .lines
            .iter()
            .find(|line| line.to_string().contains("max length"))
            .cloned()
            .expect("the max length row");
        let name = line
            .spans
            .iter()
            .find(|span| span.content == "max length")
            .expect("name");
        let value = line
            .spans
            .iter()
            .find(|span| span.content == "8,000")
            .expect("value");
        assert_eq!(name.style, surface::quiet());
        assert_eq!(value.style, surface::foreground());
        // The detailed transcript shows the same record, without the disclosure.
        assert!(
            rows(&mut transcript, true)
                .iter()
                .any(|row| row == "    result      8,000 chars")
        );
    }

    #[test]
    fn a_failed_call_reports_its_error_in_red_in_the_same_column() {
        let mut transcript = Transcript::default();
        transcript.update(&json!({
            "sessionUpdate":"tool_call", "toolCallId":"fetch", "title":"net.fetch", "status":"failed",
            "rawInput":{"url": "https://example.invalid/", "max_length": 8000},
            "content":[{"type":"content","content":{"type":"text","text":"dns: unreachable"}}]
        }));
        assert!(transcript.activity_key(KeyCode::F(4).into()));
        assert!(transcript.activity_key(KeyCode::Enter.into()));
        let rows = transcript.viewport(100, false);
        let text: Vec<_> = rows.lines.iter().map(|line| line.to_string()).collect();
        assert!(
            text.contains(&"× Fetch  https://example.invalid/  Failed".to_owned()),
            "{text:?}"
        );
        assert!(
            text.contains(&"    max length  8,000".to_owned()),
            "{text:?}"
        );
        let error = rows
            .lines
            .iter()
            .find(|line| line.to_string().contains("    error"))
            .cloned()
            .expect("the error row");
        let value = error
            .spans
            .iter()
            .find(|span| span.content == "dns: unreachable")
            .unwrap();
        assert_eq!(value.style, surface::fault());
        // A successful call calls the same field "result" in the foreground.
        assert!(!text.iter().any(|row| row.contains("Error:")), "{text:?}");
    }

    #[test]
    fn a_long_value_folds_in_the_row_and_the_detailed_transcript_shows_it_all() {
        let body = "The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early. Under load the jitter rounds to zero and the first retry fires before the mock server is listening. The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early. Under load the jitter rounds to zero and the first retry fires before the mock server is listening. The retry test sleeps for exactly the backoff delay, so a busy scheduler can wake it early.";
        let mut transcript = Transcript::default();
        transcript.update(&json!({
            "sessionUpdate":"tool_call", "toolCallId":"issue", "title":"mcp.github.create_issue", "status":"completed",
            "rawInput":{"repo": "pigitdev/snout", "title": "Retry test is flaky under load", "body": body, "labels": ["bug", "tests"]},
            "content":[{"type":"content","content":{"type":"text","text":"Created issue #418  https://github.com/pigitdev/snout/issues/418"}}]
        }));
        // The closed row summarises with the same field names as the opened one.
        let header = transcript.viewport(120, false).lines[0].to_string();
        assert!(header.contains("✓ MCP  github › create_issue"), "{header}");
        assert!(header.contains("· repo pigitdev/snout"), "{header}");
        assert!(
            header.contains("· title Retry test is flaky under load"),
            "{header}"
        );
        assert!(header.contains("…"), "{header}");
        assert!(!header.contains("="), "{header}");
        assert!(transcript.activity_key(KeyCode::F(4).into()));
        assert!(transcript.activity_key(KeyCode::Enter.into()));
        let opened: Vec<_> = transcript
            .viewport(120, false)
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect();
        let text = opened.join("\n");
        assert!(text.contains("  └ mcp.github.create_issue"), "{text}");
        assert!(text.contains("    labels  bug, tests"), "{text}");
        // Three lines of the body, then how many are hidden and the way to see them.
        let body_rows: Vec<_> = opened
            .iter()
            .filter(|row| row.starts_with("    body") || row.starts_with("            "))
            .collect();
        assert_eq!(body_rows.len(), 3, "{text}");
        assert!(text.contains("more lines  ^T shows all"), "{text}");
        assert!(
            text.contains(
                "    result  Created issue #418  https://github.com/pigitdev/snout/issues/418"
            ),
            "{text}"
        );
        // The address in the result is a link: accent and underlined.
        let link = transcript
            .viewport(120, false)
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content == "https://github.com/pigitdev/snout/issues/418")
            .cloned()
            .expect("the issue link");
        assert_eq!(link.style, surface::accent_plain().underlined());
        // ^T shows every line.
        let detailed: Vec<_> = transcript
            .viewport(120, true)
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect();
        let all = detailed.join("\n");
        assert!(!all.contains("more lines"), "{all}");
        assert!(!all.contains("^T shows all"), "{all}");
        assert_eq!(all.matches("wake it early").count(), 3, "{all}");
    }

    #[test]

    fn late_diffs_expand_on_the_original_activity_and_appear_in_the_pager() {
        let workspace = std::env::temp_dir().join("snout-diff-fixture");
        let path = workspace.join("src/main.rs");
        let mut transcript = Transcript::in_workspace(workspace);
        transcript.update(&json!({"sessionUpdate":"tool_call","toolCallId":"edit","title":"Edit"}));
        transcript.update(&json!({
            "sessionUpdate":"tool_call_update", "toolCallId":"edit", "status":"completed",
            "content": [{"type":"diff","path":path,"oldText":"fn before() {}","newText":"fn after() {}"}]
        }));
        let display = |lines: Vec<Line<'_>>| {
            lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let compact = display(transcript.viewport(80, false).lines.clone());
        assert!(compact.contains("Edited 1 file (+1 -1)"));
        assert!(compact.contains("src/main.rs (+1 -1)"));
        assert!(compact.contains("fn after()"));
        assert!(compact.contains("Show details"));
        assert!(transcript.activity_key(KeyCode::F(4).into()));
        assert!(transcript.activity_key(KeyCode::Enter.into()));
        let expanded = display(transcript.viewport(80, false).lines.clone());
        assert!(expanded.contains("1 -fn before()"));
        assert!(expanded.contains("1 +fn after()"));
        assert!(transcript.activity_key(KeyCode::Left.into()));
        assert!(display(transcript.viewport(80, false).lines.clone()).contains("Show details"));
        assert!(display(transcript.viewport(80, true).lines.clone()).contains("fn after()"));
        assert!(display(transcript.diff_lines(80)).contains("src/main.rs"));
    }

    #[test]
    fn adjacent_workspace_reads_share_one_disclosure_and_keep_command_boundaries() {
        let mut transcript = Transcript::default();
        for (id, tool) in [
            ("a", "fs.search"),
            ("b", "fs.read"),
            ("c", "fs.list"),
            ("d", "fs.stat"),
            ("e", "process.run"),
            ("f", "fs.read"),
        ] {
            transcript.update(&json!({
                "sessionUpdate":"tool_call","toolCallId":id,"title":tool,"status":"completed",
                "rawInput":{"path":"fixture.rs","query":"fixture","command":["pwd"]}
            }));
        }
        let collapsed = transcript.viewport(100, false);
        assert_eq!(collapsed.tools.len(), 3);
        assert!(
            collapsed
                .lines
                .iter()
                .any(|line| line.to_string() == "• Explored")
        );
        assert!(
            collapsed
                .lines
                .iter()
                .any(|line| line.to_string().contains("1 more call"))
        );
        assert_eq!(collapsed.tools[0].expandable.as_deref(), Some("a"));
        transcript.toggle_tool("a");
        let expanded = transcript.viewport(100, false);
        assert_eq!(expanded.tools.len(), 3);
        assert!(
            expanded
                .lines
                .iter()
                .any(|line| line.to_string().contains("fs.stat"))
        );
        assert!(
            expanded
                .lines
                .iter()
                .any(|line| line.to_string().contains("Hide details"))
        );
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
