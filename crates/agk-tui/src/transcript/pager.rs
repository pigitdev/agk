// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
//! Adapted from Codex's PagerView in pager_overlay.rs.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Stylize,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

use super::{TranscriptRows, pager_text, viewport::Viewport};
use crate::{
    bindings::Action,
    surface,
    text::{safe_text, width::display_width},
};

const MAX_QUERY_BYTES: usize = 256;
const MAX_COPY_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct Find {
    query: String,
    index: usize,
    total: usize,
    reveal: bool,
}

impl Find {
    fn append(&mut self, input: &str) {
        let part = safe_text(input);
        let text = part.lines().next().unwrap_or_default().trim_matches('\t');
        let end = text.floor_char_boundary((MAX_QUERY_BYTES - self.query.len()).min(text.len()));
        self.query.push_str(&text[..end]);
        self.edit();
    }

    fn edit(&mut self) {
        self.index = 0;
        self.reveal = true;
    }

    fn next(&mut self, backwards: bool) {
        if self.total > 0 {
            self.index = if backwards {
                (self.index + self.total - 1) % self.total
            } else {
                (self.index + 1) % self.total
            };
            self.reveal = true;
        }
    }
}

struct Selection {
    start: (u16, u16),
    end: (u16, u16),
    text: String,
}

pub(crate) struct PagerView {
    scroll: Viewport,
    content: Rect,
    first_visible: usize,
    find: Option<Find>,
    selection: Option<Selection>,
}

impl PagerView {
    pub fn new(latest: bool) -> Self {
        let mut scroll = Viewport::default();
        if !latest {
            scroll.first();
        }
        Self {
            scroll,
            content: Rect::ZERO,
            first_visible: 0,
            find: None,
            selection: None,
        }
    }

    pub fn render_transcript(&mut self, frame: &mut Frame<'_>, rows: &TranscriptRows) {
        self.render(frame, "Transcript", &rows.lines, Some(rows));
    }

    pub fn render_diff(&mut self, frame: &mut Frame<'_>, lines: &[Line<'static>]) {
        self.render(frame, "Session changes", lines, None);
    }

    pub fn visible<'a>(&self, lines: &'a [Line<'static>]) -> (Rect, &'a [Line<'static>]) {
        let start = self.first_visible.min(lines.len());
        let end = (start + usize::from(self.content.height)).min(lines.len());
        (self.content, &lines[start..end])
    }

    pub fn render_help(&mut self, frame: &mut Frame<'_>) {
        let template = crate::bindings::help_lines();
        let lines = super::wrap_rows(&template, usize::from(frame.area().width));
        self.render(frame, "Keyboard shortcuts", &lines, None);
    }

    fn render(
        &mut self,
        frame: &mut Frame<'_>,
        title: &str,
        lines: &[Line<'static>],
        rows: Option<&TranscriptRows>,
    ) {
        let area = frame.area();
        let [header, content, bottom, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(Clear, area);
        frame.buffer_mut().set_style(area, surface::screen_style());
        Self::render_header(frame, title, header);
        let height = usize::from(content.height);
        let mut window = match rows {
            Some(rows) => rows.window(&mut self.scroll, height),
            None => self
                .scroll
                .show(Default::default(), lines.len(), height, None),
        };
        let hit = self.find.as_mut().and_then(|find| {
            let (total, hit) = pager_text::find(lines, &find.query, find.index);
            find.total = total;
            if find.index >= total {
                find.index = 0;
            }
            if std::mem::take(&mut find.reveal)
                && let Some(hit) = &hit
            {
                window = self.scroll.reveal(hit.row..hit.row + 1, lines.len());
            }
            hit
        });
        if self.content != content || self.first_visible != window.start {
            self.selection = None;
        }
        self.content = content;
        self.first_visible = window.start;
        let mut visible = lines[window].to_vec();
        if let Some(hit) = hit
            && let Some(row) = hit
                .row
                .checked_sub(self.first_visible)
                .and_then(|i| visible.get_mut(i))
        {
            pager_text::paint(row, hit.cells, surface::selected());
        }
        self.highlight_selection(&mut visible);
        visible.resize_with(height, || Line::from("~".dim()));
        frame.render_widget(Paragraph::new(visible), content);
        let hint = if let Some(find) = &self.find {
            let summary = if find.query.is_empty() {
                "Find in transcript".to_owned()
            } else if find.total == 0 {
                "No matches".to_owned()
            } else {
                format!("{} of {}", find.index + 1, find.total)
            };
            let remainder = bottom
                .width
                .saturating_sub(display_width(&summary) as u16 + 5);
            let query = surface::fit(&find.query, usize::from(remainder));
            let line = Line::from(vec![
                Span::styled(format!(" / {query}"), surface::accent()),
                Span::styled(format!("  {summary}"), surface::quiet()),
            ]);
            frame.render_widget(Paragraph::new(line), bottom);
            frame.set_cursor_position(Position::new(
                bottom.x + (display_width(&query) as u16 + 3).min(bottom.width.saturating_sub(1)),
                bottom.y,
            ));
            " Enter / Shift+Enter Match   Esc Clear find"
        } else if self
            .selection
            .as_ref()
            .is_some_and(|selection| !selection.text.is_empty())
        {
            self.render_bottom_bar(frame, bottom);
            " Ctrl+Shift+C / y Copy   Esc Clear selection"
        } else {
            self.render_bottom_bar(frame, bottom);
            " Wheel/↑↓ Scroll   / Find   Drag Select   Esc Close"
        };
        frame.render_widget(Paragraph::new(hint.dim()), help);
    }

    fn render_header(frame: &mut Frame<'_>, title: &str, area: Rect) {
        frame.buffer_mut().set_span(
            area.x,
            area.y,
            &Span::from("/ ".repeat(usize::from(area.width) / 2)).dim(),
            area.width,
        );
        frame.buffer_mut().set_span(
            area.x,
            area.y,
            &Span::from(format!("/ {title} ")).dim(),
            area.width,
        );
    }

    fn render_bottom_bar(&self, frame: &mut Frame<'_>, area: Rect) {
        frame.buffer_mut().set_span(
            area.x,
            area.y,
            &Span::from("─".repeat(usize::from(area.width))).dim(),
            area.width,
        );
        let percent = self.scroll.progress();
        let pct_text = format!(" {percent}% ");
        let x = area
            .right()
            .saturating_sub(pct_text.len() as u16 + 1)
            .max(area.x);
        frame
            .buffer_mut()
            .set_span(x, area.y, &Span::from(pct_text).dim(), area.right() - x);
    }

    pub fn mouse(&mut self, event: MouseEvent) {
        if !self
            .content
            .contains(Position::new(event.column, event.row))
        {
            return;
        }
        let point = (event.row - self.content.y, event.column - self.content.x);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) if event.modifiers.is_empty() => {
                self.selection = Some(Selection {
                    start: point,
                    end: point,
                    text: String::new(),
                });
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                if let Some(selection) = &mut self.selection {
                    selection.end = point;
                }
            }
            kind if self.scroll.wheel(kind) => self.selection = None,
            _ => {}
        }
    }

    fn highlight_selection(&mut self, visible: &mut [Line<'static>]) {
        let Some(selection) = self.selection.as_mut() else {
            return;
        };
        selection.text.clear();
        if selection.start == selection.end {
            return;
        }
        let (first, last) = (
            selection.start.min(selection.end),
            selection.start.max(selection.end),
        );
        for (row, line) in visible
            .iter_mut()
            .enumerate()
            .take(usize::from(last.0) + 1)
            .skip(usize::from(first.0))
        {
            let left = if row == usize::from(first.0) {
                usize::from(first.1)
            } else {
                0
            };
            let right = if row == usize::from(last.0) {
                usize::from(last.1) + 1
            } else {
                usize::MAX
            };
            let fragment = pager_text::paint(line, left..right, surface::selected());
            if row != usize::from(first.0) && selection.text.len() < MAX_COPY_BYTES {
                selection.text.push('\n');
            }
            let end = fragment
                .floor_char_boundary((MAX_COPY_BYTES - selection.text.len()).min(fragment.len()));
            selection.text.push_str(&fragment[..end]);
        }
    }

    pub fn copy(&mut self, key: KeyEvent) -> Option<String> {
        let shortcut = Action::CopySelection.matches(key);
        let plain = (key.code, key.modifiers) == (KeyCode::Char('y'), KeyModifiers::NONE)
            && self.find.is_none();
        if (shortcut || plain)
            && self
                .selection
                .as_ref()
                .is_some_and(|selection| !selection.text.is_empty())
        {
            return self
                .selection
                .take()
                .map(|selection| selection.text)
                .filter(|text| !text.is_empty());
        }
        None
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(find) = &mut self.find {
            find.append(text);
        }
    }

    /// Return true when the pager should close.
    pub fn handle_key_event(&mut self, key: KeyEvent) -> bool {
        use KeyCode::{Char, Down, End, Esc, Home, PageDown, PageUp, Up};
        if key.code == Esc
            && (self
                .selection
                .take()
                .is_some_and(|selection| !selection.text.is_empty())
                || self.find.take().is_some())
        {
            return false;
        }
        if let Some(find) = &mut self.find {
            match (key.code, key.modifiers) {
                (KeyCode::Enter, KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                    find.next(key.modifiers.contains(KeyModifiers::SHIFT));
                    self.selection = None;
                    return false;
                }
                (KeyCode::Backspace, KeyModifiers::NONE) => {
                    find.query.pop();
                    find.edit();
                    return false;
                }
                (Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) if !ch.is_control() => {
                    find.append(ch.encode_utf8(&mut [0; 4]));
                    return false;
                }
                _ => {}
            }
        } else if (key.code, key.modifiers) == (Char('/'), KeyModifiers::NONE) {
            self.find = Some(Find::default());
            self.selection = None;
            return false;
        }
        let page_height = self.scroll.height().saturating_sub(1).max(1);
        let half_page = page_height.div_ceil(2) as isize;
        if self.scroll.key(key) {
            return false;
        }
        match (key.code, key.modifiers) {
            (Up | Char('k'), KeyModifiers::NONE) => self.scroll.scroll(-1),
            (Down | Char('j'), KeyModifiers::NONE) => self.scroll.scroll(1),
            (PageUp, KeyModifiers::NONE)
            | (Char(' '), KeyModifiers::SHIFT)
            | (Char('b'), KeyModifiers::CONTROL) => {
                self.scroll.scroll(-(page_height as isize));
            }
            (PageDown | Char(' '), KeyModifiers::NONE) | (Char('f'), KeyModifiers::CONTROL) => {
                self.scroll.scroll(page_height as isize);
            }
            (Char('u'), KeyModifiers::CONTROL) => {
                self.scroll.scroll(-half_page);
            }
            (Char('d'), KeyModifiers::CONTROL) => {
                self.scroll.scroll(half_page);
            }
            (Home, KeyModifiers::NONE) => self.scroll.first(),
            (End, KeyModifiers::NONE) => self.scroll.latest(),
            (Esc | Char('q'), KeyModifiers::NONE) | (Char('t' | 'c'), KeyModifiers::CONTROL) => {
                return true;
            }
            _ => {}
        }
        false
    }
}
