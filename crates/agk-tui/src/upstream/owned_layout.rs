// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted for AGK from Codex's owned transcript and bottom pane layout.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Style, Stylize},
    text::Line,
    widgets::{Block, Paragraph},
};

use crate::surface;

/// Codex shades submitted prompts separately from the editable composer.
pub(crate) fn prompt_style(history: bool) -> Style {
    if !surface::color_enabled() {
        return Style::default();
    }
    let (_, background) = surface::terminal_colors();
    // Codex's editable and submitted prompt background blends.
    let (foreground, alpha) = match (surface::light_background(), history) {
        (true, true) => ((0, 0, 0), 0.02),
        (true, false) => ((0, 0, 0), 0.04),
        (false, true) => ((255, 255, 255), 0.16),
        (false, false) => ((255, 255, 255), 0.12),
    };
    let (r, g, b) = surface::blend(foreground, background, alpha);
    Style::default().bg(Color::Rgb(r, g, b))
}

pub(crate) const LIVE_PREFIX_COLS: u16 = 2;

pub(crate) fn editor_width(width: u16) -> usize {
    usize::from(width.saturating_sub(LIVE_PREFIX_COLS + 1).max(1))
}

fn editor_padding(screen: Rect) -> u16 {
    u16::from(screen.height >= 10)
}

/// Reserve enough space for the transcript and the two status rows.
pub(crate) fn max_editor_rows(screen: Rect, working: bool) -> usize {
    let max_composer_height = ((u32::from(screen.height) * 2 / 3) as u16)
        .max(8)
        .min(screen.height);
    let available = max_composer_height.min(
        screen
            .height
            .saturating_sub(header_height(screen) + composer_gap(screen, working)),
    );
    usize::from(
        available
            .saturating_sub(2 + 2 * editor_padding(screen))
            .max(1),
    )
}

fn header_height(screen: Rect) -> u16 {
    if screen.height >= 11 { 4 } else { 0 }
}

fn composer_gap(screen: Rect, working: bool) -> u16 {
    u16::from(working || screen.height >= 10)
}

pub(crate) struct ChatLayout {
    pub header: Rect,
    pub transcript: Rect,
    pub composer: Rect,
    pub working: Rect,
    pub status: Rect,
    pub footer: Rect,
}

impl ChatLayout {
    pub(crate) fn new(screen: Rect, editor_rows: u16, working: bool) -> Self {
        let [header, transcript, working_row, composer, status, footer] = Layout::vertical([
            Constraint::Length(header_height(screen)),
            Constraint::Min(0),
            Constraint::Length(composer_gap(screen, working)),
            Constraint::Length(editor_rows + 2 * editor_padding(screen)),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(screen);
        Self {
            header,
            transcript,
            composer,
            working: working_row,
            status,
            footer,
        }
    }

    /// Codex overlays its command suggestions immediately above the composer
    /// and uses the same horizontal extent as the composer.
    pub(crate) fn command_popup(&self, requested: u16) -> Rect {
        let height = requested.min(self.composer.y.saturating_sub(self.transcript.y));
        Rect::new(
            self.composer.x,
            self.composer.y - height,
            self.composer.width,
            height,
        )
    }
}

pub(crate) fn render_composer(
    frame: &mut Frame<'_>,
    area: Rect,
    draft: Vec<Line<'_>>,
    caret: (usize, usize),
    surface_style: Style,
) {
    let padding = editor_padding(frame.area());
    frame.render_widget(Block::default().style(surface_style), area);
    let editor = Rect::new(
        area.x + LIVE_PREFIX_COLS,
        area.y + padding,
        editor_width(area.width) as u16,
        area.height.saturating_sub(2 * padding),
    );
    frame
        .buffer_mut()
        .set_span(area.x, editor.y, &"›".bold(), 1);
    frame.render_widget(Paragraph::new(draft).style(surface_style), editor);
    frame.set_cursor_position(Position::new(
        editor.x + caret.1.min(usize::from(editor.width.saturating_sub(1))) as u16,
        editor.y + caret.0.min(usize::from(editor.height.saturating_sub(1))) as u16,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn codex_layout_uses_every_column_on_wide_and_narrow_terminals() {
        for width in [44, 108, 180, 240] {
            for height in [5, 10, 28, 44] {
                let screen = Rect::new(0, 0, width, height);
                let rows = max_editor_rows(screen, false) as u16;
                let layout = ChatLayout::new(screen, rows, false);
                assert_eq!(layout.composer.width, width);
                assert_eq!(layout.composer.height, rows + 2 * editor_padding(screen));
                assert_eq!(layout.transcript.width, width);
                assert_eq!(layout.command_popup(6).width, width);
                assert_eq!(layout.footer.bottom(), height);
            }
        }
    }

    #[test]
    fn input_surface_paints_the_rightmost_cell() {
        let mut terminal = Terminal::new(TestBackend::new(180, 24)).unwrap();
        let style = Style::new().bg(Color::DarkGray);
        terminal
            .draw(|frame| {
                let layout = ChatLayout::new(frame.area(), 1, false);
                render_composer(
                    frame,
                    layout.composer,
                    vec![Line::raw("Draft")],
                    (0, 5),
                    style,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(179, 21)].bg, Color::DarkGray);
        assert_eq!(buffer[(0, 21)].symbol(), " ");
        assert_eq!(buffer[(0, 20)].symbol(), "›");
    }
}
