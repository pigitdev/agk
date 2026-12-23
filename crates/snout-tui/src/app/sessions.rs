//! The resume panel (`/resume`): the other sessions of this workspace, named
//! by their task and grouped by how recently they were used. Typing filters
//! on titles and on what was asked; a session is renamed or deleted in its
//! own row.

use std::{
    collections::HashSet,
    time::{SystemTime, UNIX_EPOCH},
};

use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};
use serde_json::Value;

use super::{
    App, MenuClick, PickerPanel, RequestKind, picker::Picker, search::Query, text_panel::TextPanel,
    view::model_alias,
};
use crate::{
    surface,
    text::{safe_text, width::display_width},
    ui::{
        field::field,
        keys::Keys,
        pane::Pane,
        section::{heading, pad_between},
        table::{cell, choice},
    },
};

pub(crate) const RECENT: &str = "io.github.pigitdev.agk/recentSessions";

/// The title column, wide enough for most generated titles.
const TITLE: usize = 38;
/// The model column.
const MODEL: usize = 20;
/// The prompt count column, wide enough for `999 prompts`.
const PROMPTS: usize = 12;
/// The age column on the right edge, wide enough for `10d ago`.
const AGE: usize = 8;
/// Hidden titles the overflow line names.
const NAMED_BELOW: usize = 4;

const HOUR_MS: u64 = 60 * 60 * 1000;
const DAY_MS: u64 = 24 * HOUR_MS;

#[derive(Default)]
pub(super) struct Sessions {
    pub picker: Picker,
    pub next: Option<String>,
    entries: Vec<Session>,
    pub edit: Option<SessionEdit>,
}

pub(super) enum SessionEdit {
    /// The selected row's title is a field.
    Rename { id: String, input: TextPanel },
    /// The selected row asks to be deleted; a second ^D deletes it.
    Delete { id: String },
}

#[derive(Clone)]
pub(super) struct Session {
    pub id: String,
    pub title: Option<String>,
    pub model: String,
    pub preview: Option<String>,
    latest: Option<String>,
    prompts: u64,
    last_active: u64,
}

impl Session {
    pub fn age(&self) -> Option<String> {
        if self.last_active == 0 {
            return None;
        }
        let minutes = now_ms()?.saturating_sub(self.last_active) / 60_000;
        Some(match minutes {
            0 => "Now".to_owned(),
            1..60 => format!("{minutes}m ago"),
            60..1440 => format!("{}h ago", minutes / 60),
            _ => format!("{}d ago", minutes / 1440),
        })
    }

    /// What the row is called: its title, else its first prompt, else its ID.
    fn name(&self) -> &str {
        self.title
            .as_deref()
            .or(self.preview.as_deref())
            .unwrap_or(&self.id)
    }

    fn prompt_label(&self) -> String {
        match self.prompts {
            0 => String::new(),
            1 => "1 prompt".to_owned(),
            count => format!("{count} prompts"),
        }
    }
}

fn now_ms() -> Option<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

/// How recently a session was used, for its group heading.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recency {
    Day,
    Week,
    Older,
}

impl Recency {
    fn of(last_active: u64, now: u64) -> Self {
        match now.saturating_sub(last_active) {
            age if age < DAY_MS => Self::Day,
            age if age < 7 * DAY_MS => Self::Week,
            _ => Self::Older,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Day => "last 24 hours",
            Self::Week => "last 7 days",
            Self::Older => "older",
        }
    }
}

/// One line of the list body.
enum Row {
    Heading(&'static str),
    Blank,
    Session(usize),
}

/// What a filtered row shows in place of its model: the part of a prompt
/// that matched, when the title didn't.
enum Matched<'a> {
    Title,
    Prompt(&'a str),
}

impl Sessions {
    pub fn update(&mut self, result: &Value) {
        if let Some(entries) = result["sessions"].as_array() {
            self.entries.extend(entries.iter().filter_map(|entry| {
                let meta = &entry["_meta"][RECENT];
                Some(Session {
                    id: entry["sessionId"].as_str()?.to_owned(),
                    title: entry["title"]
                        .as_str()
                        .filter(|title| !title.is_empty())
                        .map(safe_text),
                    model: meta["model"].as_str().unwrap_or_default().to_owned(),
                    preview: meta["preview"].as_str().map(safe_text),
                    latest: meta["latestPrompt"].as_str().map(safe_text),
                    prompts: meta["promptCount"].as_u64().unwrap_or_default(),
                    last_active: meta["lastActiveAtMs"].as_u64().unwrap_or_default(),
                })
            }));
        }
        self.entries.sort_by(|left, right| {
            right
                .last_active
                .cmp(&left.last_active)
                .then_with(|| left.id.cmp(&right.id))
        });
        let mut seen = HashSet::new();
        self.entries.retain(|item| seen.insert(item.id.clone()));
        self.next = result["nextCursor"].as_str().map(str::to_owned);
    }

    pub fn recent(&self, current: &str) -> impl Iterator<Item = &Session> {
        self.entries
            .iter()
            .filter(move |session| session.id != current && session.title.is_some())
            .take(3)
    }

    pub fn apply_edit(&mut self, id: &str, title: Option<&str>) {
        if let Some(title) = title {
            if let Some(session) = self.entries.iter_mut().find(|session| session.id == id) {
                session.title = Some(title.to_owned());
            }
        } else {
            self.entries.retain(|item| item.id != id);
            self.picker.selected = self.picker.selected.min(self.entries.len());
            // The last row can be the pagination cursor.
            if self.next.as_deref() == Some(id) {
                self.next = self.entries.last().map(|session| session.id.clone());
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        match &mut self.edit {
            Some(SessionEdit::Rename { input, .. }) => input.paste(text),
            None => self.picker.paste(text),
            _ => {}
        }
    }

    /// The sessions the list shows, in the order Up and Down move through
    /// them. The current session is left out.
    pub fn matching(&self, current: &str) -> Vec<&Session> {
        let others = self.entries.iter().filter(|item| item.id != current);
        if self.picker.query.trim().is_empty() {
            return others.collect();
        }
        let query = Query::new(&self.picker.query);
        // Prompts are long, so the query must appear whole in a field.
        let mut matches: Vec<_> = others
            .filter_map(|item| {
                let score = [
                    (item.name(), 300),
                    (item.preview.as_deref().unwrap_or_default(), 100),
                    (item.latest.as_deref().unwrap_or_default(), 100),
                    (item.id.as_str(), 50),
                    (item.model.as_str(), 0),
                ]
                .into_iter()
                .filter_map(|(field, weight)| Some(query.find_whole(field)?.score + weight))
                .max()?;
                Some((score, item))
            })
            .collect();
        matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        matches.into_iter().map(|(_, item)| item).collect()
    }

    /// A pasted or typed session ID with no row of its own, which Enter opens.
    pub fn typed_id(&self) -> Option<&str> {
        let query = self.picker.query.trim();
        (query.starts_with("t-") && query.len() > 4 && !query.contains(char::is_whitespace))
            .then_some(query)
    }

    fn filtering(&self) -> bool {
        !self.picker.query.trim().is_empty()
    }
}

impl Sessions {
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> Vec<(Rect, MenuClick)> {
        let current = app
            .client
            .as_ref()
            .map_or("", |client| client.session.as_str());
        let matches = self.matching(current);
        let selected = self.picker.selected.min(matches.len().saturating_sub(1));
        let width = frame.area().width.saturating_sub(4);
        let filtering = self.filtering();
        let loading = app
            .request
            .is_some_and(|(_, kind)| kind == RequestKind::SessionList);

        let mut top = Vec::new();
        if filtering {
            let mut row = vec![Span::styled("Filter  ", surface::quiet())];
            let cells = usize::from(width).saturating_sub(12).min(40);
            row.extend(field(
                &safe_text(&self.picker.query),
                self.edit.is_none(),
                cells,
            ));
            top.push(Line::from(row));
            top.push(Line::default());
        }

        let mut bottom = Vec::new();
        let target = matches.get(selected).copied();
        if !app.status.is_empty() {
            bottom.push(Line::default());
            bottom.push(Line::styled(
                surface::fit(&app.status, usize::from(width)),
                surface::quiet(),
            ));
        } else if let Some(session) = target
            && self.edit.is_none()
        {
            bottom.extend(detail(session, width));
        }

        // Leave the transcript a few rows above the panel.
        let room = usize::from(frame.area().height)
            .saturating_sub(10 + top.len() + bottom.len())
            .max(3);
        let rows = self.rows(&matches);
        let (mut lines, hits) = if matches.is_empty() {
            let text = if loading {
                "Loading this workspace’s sessions…".to_owned()
            } else if let Some(id) = self.typed_id() {
                format!(
                    "No listed session has this ID. Enter opens {}.",
                    safe_text(id)
                )
            } else if filtering {
                format!(
                    "No session matches “{}”.",
                    safe_text(self.picker.query.trim())
                )
            } else {
                "No other sessions in this workspace yet.".to_owned()
            };
            (
                vec![Line::styled(
                    surface::fit(&text, usize::from(width)),
                    surface::quiet(),
                )],
                Vec::new(),
            )
        } else {
            self.lines(&rows, &matches, selected, width, room)
        };

        let count = matches.len();
        let more = if self.next.is_some() { "+" } else { "" };
        let meta = match (filtering, count) {
            (false, count) if self.edit.is_some() => format!("{count}{more} sessions"),
            (false, 1) => format!("1{more} session · type to filter"),
            (false, count) => format!("{count}{more} sessions · type to filter"),
            (true, 0) => "no match".to_owned(),
            (true, 1) => "1 match".to_owned(),
            (true, count) => format!("{count} matches"),
        };
        let keys = match &self.edit {
            Some(SessionEdit::Rename { .. }) => Keys::new(&[
                ("⏎", "save name"),
                ("^U", "clear"),
                ("esc", "keep the old name"),
            ]),
            Some(SessionEdit::Delete { .. }) => {
                Keys::new(&[("^D", "delete for good"), ("esc", "keep it")])
            }
            None if filtering => Keys::new(&[
                ("↑↓", "move"),
                ("⏎", "resume"),
                ("^U", "clear filter"),
                ("esc", "close"),
            ]),
            None if self.next.is_some() => Keys::new(&[
                ("↑↓", "move"),
                ("⏎", "resume"),
                ("^R", "rename"),
                ("^D", "delete"),
                ("PgDn", "more"),
                ("esc", "close"),
            ]),
            None => Keys::new(&[
                ("↑↓", "move"),
                ("⏎", "resume"),
                ("^R", "rename"),
                ("^D", "delete"),
                ("esc", "close"),
            ]),
        };
        let offset = top.len();
        let mut body = top;
        body.append(&mut lines);
        body.extend(bottom);
        let pane = Pane::new("Resume").meta_text(meta).keys(keys);
        let area = pane.area(frame.area(), body.len() as u16);
        let inner = pane.render(frame, area);
        frame.render_widget(Paragraph::new(body), inner);
        hits.into_iter()
            .filter_map(|(line, index)| {
                let y = u16::try_from(offset + line).ok()?;
                (y < inner.height).then(|| {
                    (
                        Rect::new(inner.x, inner.y + y, inner.width, 1),
                        MenuClick::Picker(PickerPanel::Session, index),
                    )
                })
            })
            .collect()
    }

    /// The list as headings, gaps and sessions. A filtered list is flat.
    fn rows(&self, matches: &[&Session]) -> Vec<Row> {
        if self.filtering() {
            return (0..matches.len()).map(Row::Session).collect();
        }
        let now = now_ms().unwrap_or_default();
        let mut rows = Vec::new();
        let mut group = None;
        for (index, session) in matches.iter().enumerate() {
            let recency = Recency::of(session.last_active, now);
            if group != Some(recency) {
                if group.is_some() {
                    rows.push(Row::Blank);
                }
                rows.push(Row::Heading(recency.title()));
                group = Some(recency);
            }
            rows.push(Row::Session(index));
        }
        rows
    }

    /// The rows fitted to `height`, keeping the selection in view. The
    /// second value maps each shown session line to its place in `matches`.
    fn lines(
        &self,
        rows: &[Row],
        matches: &[&Session],
        selected: usize,
        width: u16,
        height: usize,
    ) -> (Vec<Line<'static>>, Vec<(usize, usize)>) {
        let line_of = |target: usize| {
            rows.iter()
                .position(|row| matches!(row, Row::Session(index) if *index == target))
                .unwrap_or(0)
        };
        let deleting = matches!(self.edit, Some(SessionEdit::Delete { .. }));
        let height = height.saturating_sub(usize::from(deleting)).max(2);
        let total = rows.len();
        let (start, end) = if total <= height {
            (0, total)
        } else {
            // One row is kept for the line that names what is below.
            let room = height - 1;
            let target = line_of(selected);
            let mut start = target.saturating_sub(room.saturating_sub(1));
            // Show the selection's heading when it fits.
            if start > 0 && target - start < room - 1 {
                start = start.saturating_sub(1);
            }
            let mut end = (start + room).min(total);
            let start = end.saturating_sub(room);
            // A heading or gap with nothing under it goes below the fold.
            while end > start + 1 && !matches!(rows[end - 1], Row::Session(_)) {
                end -= 1;
            }
            (start, end)
        };
        let query = Query::new(&self.picker.query);
        let mut lines = Vec::new();
        let mut hits = Vec::new();
        for row in &rows[start..end] {
            match row {
                Row::Heading(title) => {
                    let mut line = heading(title);
                    line.spans.insert(0, Span::raw("  "));
                    lines.push(line);
                }
                Row::Blank => lines.push(Line::default()),
                Row::Session(index) => {
                    let session = matches[*index];
                    let chosen = *index == selected;
                    hits.push((lines.len(), *index));
                    lines.push(self.row(session, chosen, &query, width));
                    if chosen && deleting {
                        lines.push(Line::from(vec![
                            Span::styled(
                                "  × Delete this session and its transcript?",
                                surface::fault(),
                            ),
                            Span::styled("   Press ^D again.", surface::quiet()),
                        ]));
                    }
                }
            }
        }
        if end < total {
            let below: Vec<&str> = rows[end..]
                .iter()
                .filter_map(|row| match row {
                    Row::Session(index) => Some(matches[*index].name()),
                    _ => None,
                })
                .collect();
            lines.push(more_line(&below, width));
        }
        (lines, hits)
    }

    fn row(&self, session: &Session, chosen: bool, query: &Query, width: u16) -> Line<'static> {
        // The marker takes two cells; the age keeps one free on the right.
        let room = usize::from(width).saturating_sub(2);
        let show_model = room >= TITLE + MODEL + PROMPTS + AGE;
        let show_prompts = room >= TITLE + PROMPTS + AGE;
        let title_cells = if show_prompts {
            TITLE
        } else {
            room.saturating_sub(AGE)
        };
        let renaming = match &self.edit {
            Some(SessionEdit::Rename { id, input }) if chosen && *id == session.id => Some(input),
            _ => None,
        };
        let name = safe_text(session.name());
        let base = if chosen {
            surface::foreground().add_modifier(Modifier::BOLD)
        } else {
            surface::foreground()
        };
        let mut spans = if let Some(input) = renaming {
            let mut spans = field(
                &safe_text(input.draft()),
                true,
                title_cells.saturating_sub(2),
            );
            spans.push(Span::raw("  "));
            spans
        } else {
            let shown = surface::fit(&name, title_cells.saturating_sub(2));
            let mut spans = if self.filtering() && query.find_whole(&shown).is_some() {
                query.spans(&shown, base)
            } else {
                vec![Span::styled(shown.clone(), base)]
            };
            spans.push(Span::raw(
                " ".repeat(title_cells.saturating_sub(display_width(&shown))),
            ));
            spans
        };
        let detail = if chosen {
            surface::soft()
        } else {
            surface::quiet()
        };
        let middle = room.saturating_sub(title_cells + AGE);
        match self.matched(session, query) {
            Matched::Prompt(prompt) if middle > 12 => {
                spans.extend(asked(prompt, query, middle.saturating_sub(2)));
            }
            _ => {
                if show_model {
                    spans.push(Span::styled(
                        cell(&safe_text(model_alias(&session.model)), MODEL),
                        surface::quiet(),
                    ));
                }
                if show_prompts {
                    spans.push(Span::styled(cell(&session.prompt_label(), PROMPTS), detail));
                }
            }
        }
        let right = if renaming.is_some() {
            "renaming".to_owned()
        } else {
            session.age().unwrap_or_default()
        };
        if !right.is_empty() {
            pad_between(
                &mut spans,
                vec![Span::styled(right, detail), Span::raw(" ")],
                width.saturating_sub(2),
            );
        }
        choice(spans, chosen, width)
    }

    /// Whether a filtered row matched on its title or on a prompt.
    fn matched<'a>(&self, session: &'a Session, query: &Query) -> Matched<'a> {
        if !self.filtering() || query.find_whole(session.name()).is_some() {
            return Matched::Title;
        }
        [session.preview.as_deref(), session.latest.as_deref()]
            .into_iter()
            .flatten()
            .find(|prompt| query.find_whole(prompt).is_some())
            .map_or(Matched::Title, Matched::Prompt)
    }
}

/// `asked “run cargo fmt and clippy, then…”`, cut to `cells` around the match.
fn asked(prompt: &str, query: &Query, cells: usize) -> Vec<Span<'static>> {
    let prompt = safe_text(prompt)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let room = cells.saturating_sub(9);
    // Start a little before the match so it stays in view.
    let start = query
        .find_whole(&prompt)
        .and_then(|found| found.start())
        .map_or(0, |start| start.saturating_sub(room / 3));
    let start = (0..=start)
        .rev()
        .find(|index| prompt.is_char_boundary(*index))
        .unwrap_or(0);
    let lead = if start > 0 { "…" } else { "" };
    let text = surface::fit(&format!("{lead}{}", &prompt[start..]), room);
    let mut spans = vec![Span::styled("asked “", surface::quiet())];
    spans.extend(query.spans(&text, surface::quiet()));
    spans.push(Span::styled("”  ", surface::quiet()));
    spans
}

/// The first and latest thing asked in the selected session.
fn detail(session: &Session, width: u16) -> Vec<Line<'static>> {
    let room = usize::from(width).saturating_sub(10);
    let line = |label: &str, text: &str| {
        Line::from(vec![
            Span::styled(format!("  {label:<8}"), surface::quiet()),
            Span::styled(
                surface::fit(&text.split_whitespace().collect::<Vec<_>>().join(" "), room),
                surface::soft(),
            ),
        ])
    };
    let mut lines = Vec::new();
    let Some(first) = session.preview.as_deref() else {
        return lines;
    };
    // An untitled row already shows its first prompt.
    if session.title.is_some() {
        lines.push(line("First", first));
    }
    if let Some(latest) = session.latest.as_deref()
        && latest != first
        && session.prompts > 1
    {
        lines.push(line("Latest", latest));
    }
    if !lines.is_empty() {
        lines.insert(0, Line::default());
    }
    lines
}

/// `↓ 11 more · Codebase layout · Kitty mascot pixels · …`, cut to the width.
fn more_line(below: &[&str], width: u16) -> Line<'static> {
    let mut text = format!("  ↓ {} more", below.len());
    let limit = usize::from(width).saturating_sub(2);
    for (index, name) in below.iter().enumerate() {
        let next = format!(" · {}", safe_text(name));
        let rest = below.len() - index - 1;
        let reserve = if rest > 0 { 4 } else { 0 };
        if index == NAMED_BELOW || display_width(&text) + display_width(&next) + reserve > limit {
            text.push_str(" · …");
            break;
        }
        text.push_str(&next);
    }
    Line::styled(text, surface::quiet())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn listing(now: u64) -> Value {
        let entry = |id: &str, title: &str, age: u64, prompts: u64, first: &str, latest: &str| {
            json!({"sessionId": id, "title": title, "_meta": {RECENT: {
                "model": "qwen/glm-5.4", "lastActiveAtMs": now - age,
                "promptCount": prompts, "preview": first, "latestPrompt": latest,
            }}})
        };
        json!({"sessions": [
            entry("t-current", "This session", 0, 4, "now", "now"),
            entry("t-sandbox", "Sandbox blocks cargo builds", 2 * HOUR_MS, 5,
                "why does cargo test say permission denied inside agk",
                "make the proper fix in agenkitty"),
            entry("t-review", "Review ACP agent turns", 2 * DAY_MS, 1,
                "review the acp and the code for the agent turns", ""),
            entry("t-checks", "Workspace checks before commit", 9 * DAY_MS, 2,
                "hello", "run cargo fmt and clippy, then commit"),
        ]})
    }

    fn sessions() -> Sessions {
        let mut sessions = Sessions::default();
        sessions.update(&listing(now_ms().unwrap()));
        sessions
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect()
    }

    #[test]
    fn the_list_leaves_out_this_session_and_groups_the_rest_by_recency() {
        let sessions = sessions();
        let matches = sessions.matching("t-current");
        let rows = sessions.rows(&matches);
        let (lines, hits) = sessions.lines(&rows, &matches, 0, 100, 20);
        let shown = text(&lines);
        assert_eq!(shown[0], "  LAST 24 HOURS");
        assert!(shown[1].starts_with("› Sandbox blocks cargo builds"));
        assert!(shown[1].contains("glm-5.4") && shown[1].contains("5 prompts"));
        assert!(shown[1].ends_with("2h ago"));
        assert_eq!(shown[2], "");
        assert_eq!(shown[3], "  LAST 7 DAYS");
        assert!(shown[4].contains("Review ACP agent turns") && shown[4].contains("1 prompt "));
        assert_eq!(shown[6], "  OLDER");
        assert!(!shown.iter().any(|line| line.contains("This session")));
        assert_eq!(hits, [(1, 0), (4, 1), (7, 2)]);
    }

    #[test]
    fn typing_filters_to_a_flat_list_and_shows_a_matching_prompt() {
        let mut sessions = sessions();
        sessions.picker.query = "cargo".to_owned();
        let matches = sessions.matching("t-current");
        // Scattered letters in a long prompt don't count as a match.
        assert_eq!(matches.len(), 2);
        sessions.picker.query = "rvw".to_owned();
        assert!(sessions.matching("t-current").is_empty());
        sessions.picker.query = "cargo".to_owned();
        let matches = sessions.matching("t-current");
        let rows = sessions.rows(&matches);
        let (lines, _) = sessions.lines(&rows, &matches, 0, 100, 20);
        let shown = text(&lines);
        assert!(shown[0].starts_with("› Sandbox blocks cargo builds"));
        assert!(
            shown[1].contains("asked “run cargo fmt and clippy, then commit”"),
            "{}",
            shown[1]
        );
        assert!(!shown[1].contains("glm-5.4"));
    }

    #[test]
    fn the_selected_session_shows_its_first_and_latest_prompt() {
        let sessions = sessions();
        let matches = sessions.matching("t-current");
        let shown = text(&detail(matches[0], 100));
        assert_eq!(
            shown,
            [
                "",
                "  First   why does cargo test say permission denied inside agk",
                "  Latest  make the proper fix in agenkitty",
            ]
        );
        // One prompt has no separate latest line.
        assert_eq!(text(&detail(matches[1], 100)).len(), 2);
        // An untitled row already shows its first prompt.
        let untitled = Session {
            title: None,
            ..matches[1].clone()
        };
        assert!(detail(&untitled, 100).is_empty());
    }

    #[test]
    fn renaming_turns_the_title_into_a_field_and_delete_asks_in_the_row() {
        let mut sessions = sessions();
        sessions.edit = Some(SessionEdit::Rename {
            id: "t-sandbox".to_owned(),
            input: TextPanel::with_text("Background jobs".to_owned()),
        });
        let matches = sessions.matching("t-current");
        let rows = sessions.rows(&matches);
        let (lines, _) = sessions.lines(&rows, &matches, 0, 100, 20);
        let shown = text(&lines);
        assert!(shown[1].starts_with("› Background jobs▌"));
        assert!(shown[1].ends_with("renaming"));

        sessions.edit = Some(SessionEdit::Delete {
            id: "t-sandbox".to_owned(),
        });
        let matches = sessions.matching("t-current");
        let rows = sessions.rows(&matches);
        let (lines, _) = sessions.lines(&rows, &matches, 0, 100, 20);
        assert_eq!(
            text(&lines)[2],
            "  × Delete this session and its transcript?   Press ^D again."
        );
    }

    #[test]
    fn a_short_panel_names_what_is_below() {
        let sessions = sessions();
        let matches = sessions.matching("t-current");
        let rows = sessions.rows(&matches);
        let (lines, _) = sessions.lines(&rows, &matches, 0, 100, 4);
        let shown = text(&lines);
        assert_eq!(shown.len(), 3);
        assert_eq!(
            shown.last().unwrap(),
            "  ↓ 2 more · Review ACP agent turns · Workspace checks before commit"
        );
    }

    #[test]
    fn a_typed_session_id_can_be_opened_directly() {
        let mut sessions = sessions();
        sessions.picker.query = "t-7a3eVQy70Pb0l_v2".to_owned();
        assert!(sessions.matching("t-current").is_empty());
        assert_eq!(sessions.typed_id(), Some("t-7a3eVQy70Pb0l_v2"));
        sessions.picker.query = "cargo".to_owned();
        assert_eq!(sessions.typed_id(), None);
    }
}
