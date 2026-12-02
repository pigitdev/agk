// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
//! Adapted from Codex's PagerView in pager_overlay.rs.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Stylize,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

pub(crate) struct PagerView {
    scroll_offset: usize,
    last_content_height: usize,
}

impl PagerView {
    pub fn new(latest: bool) -> Self {
        Self {
            scroll_offset: if latest { usize::MAX } else { 0 },
            last_content_height: 1,
        }
    }

    pub fn render(&mut self, frame: &mut Frame<'_>, title: &str, lines: &[Line<'static>]) {
        let area = frame.area();
        let [header, content, bottom, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(Clear, area);
        Self::render_header(frame, title, header);
        self.last_content_height = usize::from(content.height);
        let len = lines.len();
        let max_scroll = len.saturating_sub(self.last_content_height);
        self.scroll_offset = self.scroll_offset.min(max_scroll);

        let end = self
            .scroll_offset
            .saturating_add(self.last_content_height)
            .min(lines.len());
        let mut visible: Vec<_> = lines[self.scroll_offset..end].to_vec();
        visible.resize_with(self.last_content_height, || Line::from("~".dim()));
        frame.render_widget(Paragraph::new(visible), content);
        self.render_bottom_bar(frame, bottom, max_scroll);
        frame.render_widget(
            Paragraph::new(" ↑↓ Scroll   PgUp/PgDn Page   Esc Close".dim()),
            help,
        );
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

    fn render_bottom_bar(&self, frame: &mut Frame<'_>, area: Rect, max_scroll: usize) {
        frame.buffer_mut().set_span(
            area.x,
            area.y,
            &Span::from("─".repeat(usize::from(area.width))).dim(),
            area.width,
        );
        let percent = if max_scroll == 0 {
            100
        } else {
            ((self.scroll_offset as f32 / max_scroll as f32) * 100.0).round() as u8
        };
        let pct_text = format!(" {percent}% ");
        let x = area
            .right()
            .saturating_sub(pct_text.len() as u16 + 1)
            .max(area.x);
        frame
            .buffer_mut()
            .set_span(x, area.y, &Span::from(pct_text).dim(), area.right() - x);
    }

    /// Return true when the pager should close.
    pub fn handle_key_event(&mut self, key: KeyEvent) -> bool {
        use KeyCode::{Char, Down, End, Esc, Home, PageDown, PageUp, Up};
        let page_height = self.last_content_height;
        let half_page = page_height.div_ceil(2);
        match (key.code, key.modifiers) {
            (Up | Char('k'), KeyModifiers::NONE) => {
                self.scroll_offset = self.scroll_offset.saturating_sub(1)
            }
            (Down | Char('j'), KeyModifiers::NONE) => {
                self.scroll_offset = self.scroll_offset.saturating_add(1)
            }
            (PageUp, KeyModifiers::NONE)
            | (Char(' '), KeyModifiers::SHIFT)
            | (Char('b'), KeyModifiers::CONTROL) => {
                self.scroll_offset = self.scroll_offset.saturating_sub(page_height);
            }
            (PageDown | Char(' '), KeyModifiers::NONE) | (Char('f'), KeyModifiers::CONTROL) => {
                self.scroll_offset = self.scroll_offset.saturating_add(page_height);
            }
            (Char('u'), KeyModifiers::CONTROL) => {
                self.scroll_offset = self.scroll_offset.saturating_sub(half_page)
            }
            (Char('d'), KeyModifiers::CONTROL) => {
                self.scroll_offset = self.scroll_offset.saturating_add(half_page)
            }
            (Home, KeyModifiers::NONE) => self.scroll_offset = 0,
            (End, KeyModifiers::NONE) => self.scroll_offset = usize::MAX,
            (Esc | Char('q'), KeyModifiers::NONE) | (Char('t' | 'c'), KeyModifiers::CONTROL) => {
                return true;
            }
            _ => {}
        }
        false
    }
}
