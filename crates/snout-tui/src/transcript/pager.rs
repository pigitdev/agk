// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
//! Adapted from Codex's PagerView in pager_overlay.rs.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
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
    selection::{Gesture, Lines, Selector},
    surface,
    text::{safe_text, width::display_width},
};

const MAX_QUERY_BYTES: usize = 256;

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

pub(crate) struct PagerView {
    scroll: Viewport,
    content: Rect,
    first_visible: usize,
    find: Option<Find>,
    selector: Selector,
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
            selector: Selector::default(),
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
        self.content = content;
        self.first_visible = window.start;
        let mut visible = lines[window].to_vec();
        if let Some(hit) = hit
            && let Some(row) = hit
                .row
                .checked_sub(self.first_visible)
                .and_then(|i| visible.get_mut(i))
        {
            crate::selection::paint(row, hit.cells, surface::selected());
        }
        let copies = rows.map_or(&[][..], |rows| rows.copies.as_slice());
        self.selector.draw(
            &Lines { lines, copies },
            &mut visible,
            self.first_visible,
            surface::selected(),
        );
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
        } else if !self.selector.text().is_empty() {
            self.render_bottom_bar(frame, bottom);
            " Copied on release · Ctrl+C / y Copy again   Esc Clear selection"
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
        if self.selector.mouse(event, self.content, self.first_visible) == Gesture::Ignored
            && self
                .content
                .contains(Position::new(event.column, event.row))
        {
            self.scroll.wheel(event.kind);
        }
    }

    /// Scroll one row while a drag is held past the top or bottom edge.
    pub fn edge_scroll(&mut self) -> bool {
        let edge = self.selector.edge();
        if edge == 0 {
            return false;
        }
        self.scroll.scroll(edge);
        self.selector.follow_edge(edge);
        true
    }

    /// Whether a selection drag is held past the top or bottom edge.
    pub fn is_edge_scrolling(&self) -> bool {
        self.selector.edge() != 0
    }

    /// The selection to copy after a release or a right-click.
    pub fn take_copy(&mut self) -> Option<String> {
        self.selector.take_copy()
    }

    /// The selection, when `key` copies it: Ctrl+C, Ctrl+Shift+C or `y`.
    pub fn copy(&mut self, key: KeyEvent) -> Option<String> {
        let shortcut = Action::CopySelection.matches(key) || Action::Quit.matches(key);
        let plain = (key.code, key.modifiers) == (KeyCode::Char('y'), KeyModifiers::NONE)
            && self.find.is_none();
        if !(shortcut || plain) || self.selector.text().is_empty() {
            return None;
        }
        let text = self.selector.text().to_owned();
        self.selector.clear();
        Some(text)
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(find) = &mut self.find {
            find.append(text);
        }
    }

    /// Return true when the pager should close.
    pub fn handle_key_event(&mut self, key: KeyEvent) -> bool {
        use KeyCode::{Char, Down, End, Esc, Home, PageDown, PageUp, Up};
        let selected = self.selector.is_active();
        self.selector.clear();
        if key.code == Esc && (selected || self.find.take().is_some()) {
            return false;
        }
        if let Some(find) = &mut self.find {
            match (key.code, key.modifiers) {
                (KeyCode::Enter, KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                    find.next(key.modifiers.contains(KeyModifiers::SHIFT));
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

#[cfg(test)]
mod tests {
    use crossterm::event::{MouseButton, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    use super::*;
    use crate::transcript::Transcript;

    fn mouse(
        kind: MouseEventKind,
        (column, row): (u16, u16),
        modifiers: KeyModifiers,
    ) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }
    }

    #[test]
    fn a_selection_copies_the_whole_transcript_whatever_its_size() {
        let mut transcript = Transcript::default();
        let paragraph = "Every row of this answer is copied, however long it runs.\n\n";
        for _ in 0..3 {
            transcript.submit("Go on");
            transcript.update(&json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": paragraph.repeat(500)},
            }));
            transcript.finish();
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("a test terminal");
        let mut view = PagerView::new(false);
        let mut draw = |view: &mut PagerView, transcript: &mut Transcript| {
            terminal
                .draw(|frame| view.render_transcript(frame, transcript.viewport(80, true)))
                .expect("the pager draws");
        };
        draw(&mut view, &mut transcript);
        let left = MouseButton::Left;
        view.mouse(mouse(
            MouseEventKind::Down(left),
            (0, 1),
            KeyModifiers::NONE,
        ));
        view.mouse(mouse(MouseEventKind::Up(left), (0, 1), KeyModifiers::NONE));
        // The wheel keeps the selection; Shift+click carries it to the end.
        view.scroll.latest();
        draw(&mut view, &mut transcript);
        let bottom = (view.content.right() - 1, view.content.bottom() - 1);
        view.mouse(mouse(
            MouseEventKind::Down(left),
            bottom,
            KeyModifiers::SHIFT,
        ));
        view.mouse(mouse(MouseEventKind::Up(left), bottom, KeyModifiers::SHIFT));
        draw(&mut view, &mut transcript);
        let text = view.take_copy().expect("the release copies");
        // More than the 64 KiB the pager used to stop at.
        assert!(text.len() > 64 * 1024, "{} bytes", text.len());
        assert_eq!(text.matches("however long it runs.").count(), 1500);
        assert!(!text.contains("• "));
    }
}
