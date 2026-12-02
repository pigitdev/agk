// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted for AGK from Codex's owned transcript and bottom pane layout.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use crate::surface;

/// Codex shades submitted prompts separately from the editable composer.
pub(crate) fn prompt_style(history: bool) -> Style {
    if !surface::color_enabled() {
        return Style::default();
    }
    let light = surface::light_background();
    let shade = match (light, history) {
        (true, true) => Color::Rgb(247, 247, 247),
        (true, false) => Color::Rgb(240, 240, 240),
        (false, true) => Color::Rgb(44, 47, 53),
        (false, false) => Color::Rgb(36, 39, 45),
    };
    let foreground = if light {
        Color::Rgb(27, 31, 37)
    } else {
        Color::Rgb(220, 225, 235)
    };
    Style::default().fg(foreground).bg(shade)
}

/// The two columns Codex reserves for the prompt or message marker.
pub(crate) const LIVE_PREFIX_COLS: u16 = 2;

/// Cap the total composer at two-thirds of the screen while leaving room on
/// small terminals. AGK reserves two rows for its session status and shortcuts.
pub(crate) fn max_editor_rows(screen: Rect) -> usize {
    let max_composer_height = ((u32::from(screen.height) * 2 / 3) as u16)
        .max(8)
        .min(screen.height);
    let available = max_composer_height.min(
        screen
            .height
            .saturating_sub(header_height(screen) + composer_gap(screen)),
    );
    usize::from(available.saturating_sub(2).max(1))
}

fn header_height(screen: Rect) -> u16 {
    if screen.height >= 8 { 3 } else { 0 }
}

fn composer_gap(screen: Rect) -> u16 {
    u16::from(screen.height >= 10)
}

pub(crate) struct ChatLayout {
    pub header: Rect,
    pub transcript: Rect,
    pub composer: Rect,
    pub status: Rect,
    pub footer: Rect,
}

impl ChatLayout {
    pub(crate) fn new(screen: Rect, editor_rows: u16) -> Self {
        let [header, transcript, _, composer, status, footer] = Layout::vertical([
            Constraint::Length(header_height(screen)),
            Constraint::Min(0),
            Constraint::Length(composer_gap(screen)),
            Constraint::Length(editor_rows),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(screen);
        Self {
            header,
            transcript,
            composer,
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

pub(crate) fn session_header(directory: &str, width: u16) -> Vec<Line<'static>> {
    let version = env!("CARGO_PKG_VERSION");
    vec![
        Line::default(),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(">_ ", surface::accent()),
            "AGK".bold(),
            format!(" (v{version})").dim(),
        ]),
        Line::from(vec![
            Span::raw("     "),
            surface::fit(directory, usize::from(width.saturating_sub(5))).dim(),
        ]),
    ]
}

pub(crate) fn render_composer(
    frame: &mut Frame<'_>,
    area: Rect,
    draft: Vec<Line<'_>>,
    caret: (usize, usize),
    surface_style: Style,
) {
    frame.render_widget(Block::default().style(surface_style), area);
    let editor = Rect::new(
        area.x + LIVE_PREFIX_COLS,
        area.y,
        area.width.saturating_sub(LIVE_PREFIX_COLS),
        area.height,
    );
    frame
        .buffer_mut()
        .set_span(area.x, area.y, &"›".bold(), area.width);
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
                let rows = max_editor_rows(screen) as u16;
                let layout = ChatLayout::new(screen, rows);
                assert_eq!(layout.composer.width, width);
                assert_eq!(layout.composer.height, rows);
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
                let layout = ChatLayout::new(frame.area(), 1);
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
        assert_eq!(buffer[(0, 21)].symbol(), "›");
    }
}
