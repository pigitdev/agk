use std::{
    collections::HashSet,
    time::{SystemTime, UNIX_EPOCH},
};

use super::{
    App, RequestKind,
    picker::{ListRows, list},
    view::{dialog, model_alias, panel_at_bottom},
};
use super::{picker::Picker, search::Query, text_panel::TextPanel, view::message};
use crate::{surface, text::safe_text};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::Style,
    text::Line,
    widgets::{ListItem, Paragraph},
};
use serde_json::Value;

pub(crate) const RECENT: &str = "io.github.pigitdev.agk/recentSessions";

#[derive(Default)]
pub(super) struct Sessions {
    pub picker: Picker,
    pub next: Option<String>,
    entries: Vec<Session>,
    pub edit: Option<SessionEdit>,
}

pub(super) enum SessionEdit {
    Rename { id: String, input: TextPanel },
    Delete { id: String, title: String },
}

pub(super) struct Session {
    pub id: String,
    pub title: Option<String>,
    pub model: String,
    pub preview: Option<String>,
    last_active: u64,
}

impl Session {
    pub fn age(&self) -> Option<String> {
        if self.last_active == 0 {
            return None;
        }
        let now = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis(),
        )
        .ok()?;
        let minutes = now.saturating_sub(self.last_active) / 60_000;
        Some(match minutes {
            0 => "Now".to_owned(),
            1..60 => format!("{minutes}m ago"),
            60..1440 => format!("{}h ago", minutes / 60),
            _ => format!("{}d ago", minutes / 1440),
        })
    }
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
                        .map(str::to_owned),
                    model: meta["model"].as_str().unwrap_or_default().to_owned(),
                    preview: meta["preview"].as_str().map(safe_text),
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

    pub fn matching(&self) -> Vec<&Session> {
        if self.picker.query.trim().is_empty() {
            return self.entries.iter().collect();
        }
        let query = Query::new(&self.picker.query);
        let mut matches: Vec<_> = self
            .entries
            .iter()
            .filter_map(|item| {
                Some((
                    query.score(&[
                        (item.title.as_deref().unwrap_or_default(), 300),
                        (&item.id, 100),
                        (&item.model, 0),
                    ])?,
                    item,
                ))
            })
            .collect();
        matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        matches.into_iter().map(|(_, item)| item).collect()
    }
}

impl Sessions {
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> ListRows {
        if let Some(edit) = &self.edit {
            match edit {
                SessionEdit::Rename { input, .. } => message(
                    frame,
                    "Rename session",
                    &format!("› {}", safe_text(input.draft())),
                    "Enter Save · Ctrl+U Clear · Esc Cancel",
                    6,
                ),
                SessionEdit::Delete { title, .. } => message(
                    frame,
                    "Delete saved session",
                    &safe_text(title),
                    "Enter Delete from history · Esc Cancel",
                    7,
                ),
            }
            return ListRows::default();
        }
        let matches = self.matching();
        let area = panel_at_bottom(frame.area(), (matches.len() + 7).clamp(9, 18) as u16);
        let hint = if self.next.is_some() {
            "Enter Open · F2 Rename · Del Delete · PgDn More · Esc Close"
        } else {
            "↑↓ Move · Enter Open · F2 Rename · Del Delete · Esc Close"
        };
        let inner = dialog(frame, area, "Resume session", hint);
        let [search, body, detail] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(inner);
        self.picker
            .search_field(frame, search, "Filter by title, model, or session ID");
        let matcher = Query::new(&self.picker.query);
        let mut items: Vec<_> = matches
            .iter()
            .map(|session| {
                let title = session.title.as_deref().unwrap_or(&session.id);
                let prefer_id =
                    matcher.find(title).is_none() && matcher.find(&session.id).is_some();
                let title = safe_text(if prefer_id { &session.id } else { title });
                let label = surface::fit(&title, usize::from(body.width.saturating_sub(4)));
                let mut row = Line::from(matcher.spans(&label, Style::new().bold()));
                let description = if prefer_id {
                    safe_text(session.title.as_deref().unwrap_or_default())
                } else {
                    match (session.model.is_empty(), session.age()) {
                        (true, Some(age)) => age,
                        (false, Some(age)) => {
                            format!("{} · {age}", safe_text(model_alias(&session.model)))
                        }
                        (false, None) => safe_text(model_alias(&session.model)),
                        _ => String::new(),
                    }
                };
                let room = usize::from(body.width).saturating_sub(row.width() + 6);
                if room > 6 && !description.is_empty() {
                    row.spans.extend(matcher.spans(
                        &format!("  {}", surface::fit(&description, room)),
                        surface::quiet(),
                    ));
                }
                ListItem::new(row)
            })
            .collect();
        items.push(ListItem::new(Line::styled(
            "Open by ID…",
            surface::accent(),
        )));
        let rows = list(frame, body, items, self.picker.selected.min(matches.len()));
        let text = if app
            .request
            .is_some_and(|(_, kind)| kind == RequestKind::SessionList)
        {
            "Loading workspace sessions…"
        } else if !app.status.is_empty() {
            &app.status
        } else if matches.is_empty() && !self.picker.query.is_empty() {
            "No matching sessions"
        } else if matches.is_empty() {
            "No saved sessions in this workspace"
        } else {
            matches
                .get(self.picker.selected)
                .and_then(|session| session.preview.as_deref())
                .unwrap_or_default()
        };
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        frame.render_widget(
            Paragraph::new(text)
                .wrap(ratatui::widgets::Wrap { trim: true })
                .style(surface::quiet()),
            detail,
        );
        rows
    }
}
