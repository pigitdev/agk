// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted for AGK from Codex's owned transcript and bottom pane layout.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Block, Paragraph},
};

use crate::kitty;

pub(crate) const LIVE_PREFIX_COLS: u16 = 2;

pub(crate) fn editor_width(width: u16) -> usize {
    usize::from(width.saturating_sub(LIVE_PREFIX_COLS + 1).max(1))
}

fn editor_padding(screen: Rect) -> u16 {
    u16::from(screen.height >= 10)
}

/// Reserve enough space for the transcript and the two status rows.
pub(crate) fn max_editor_rows(screen: Rect, header: Header) -> usize {
    let max_composer_height = ((u32::from(screen.height) * 2 / 3) as u16)
        .max(8)
        .min(screen.height);
    let available = max_composer_height.min(
        screen
            .height
            .saturating_sub(header.height(screen) + composer_gap()),
    );
    usize::from(
        available
            .saturating_sub(2 + 2 * editor_padding(screen))
            .max(1),
    )
}

pub(crate) fn show_welcome_kitty(screen: Rect, empty_transcript: bool) -> bool {
    empty_transcript && screen.width >= kitty::WIDTH + 16 && screen.height >= kitty::HEIGHT + 8
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Header {
    Welcome,
    Details,
    Compact,
}

impl Header {
    fn height(self, screen: Rect) -> u16 {
        match self {
            Self::Welcome => kitty::HEIGHT + 1,
            Self::Details if screen.height >= 11 => 4,
            Self::Compact if screen.height >= 7 => 1,
            _ => 0,
        }
    }
}

pub(crate) fn max_dock_rows(screen: Rect, header: Header) -> u16 {
    let available = screen
        .height
        .saturating_sub(header.height(screen) + composer_gap() + 2);
    available.saturating_sub(1).max(2).min(available)
}

fn composer_gap() -> u16 {
    1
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
    pub(crate) fn new(
        screen: Rect,
        editor_rows: u16,
        dock_rows: Option<u16>,
        header: Header,
    ) -> Self {
        let composer_height = dock_rows.unwrap_or(editor_rows + 2 * editor_padding(screen));
        let [header, transcript, working_row, composer, status, footer] = Layout::vertical([
            Constraint::Length(header.height(screen)),
            Constraint::Min(0),
            Constraint::Length(composer_gap()),
            Constraint::Length(composer_height),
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
    caret: Option<(usize, usize)>,
    surface_style: Style,
) -> Rect {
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
    if let Some(caret) = caret {
        frame.set_cursor_position(Position::new(
            editor.x + caret.1.min(usize::from(editor.width.saturating_sub(1))) as u16,
            editor.y + caret.0.min(usize::from(editor.height.saturating_sub(1))) as u16,
        ));
    }
    editor
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, style::Color};

    #[test]
    fn codex_layout_uses_every_column_on_wide_and_narrow_terminals() {
        for width in [44, 108, 180, 240] {
            for height in [5, 10, 15, 28, 44] {
                for empty in [false, true] {
                    let screen = Rect::new(0, 0, width, height);
                    let welcome = if show_welcome_kitty(screen, empty) {
                        Header::Welcome
                    } else {
                        Header::Details
                    };
                    let rows = max_editor_rows(screen, welcome) as u16;
                    let layout = ChatLayout::new(screen, rows, None, welcome);
                    assert_eq!(layout.composer.width, width);
                    assert_eq!(layout.composer.height, rows + 2 * editor_padding(screen));
                    assert_eq!(layout.transcript.width, width);
                    assert_eq!(layout.command_popup(6).width, width);
                    assert_eq!(layout.footer.bottom(), height);
                    if welcome == Header::Welcome {
                        assert_eq!(layout.header.height, kitty::HEIGHT + 1);
                    }
                }
            }
        }
    }

    #[test]
    fn input_surface_paints_the_rightmost_cell() {
        let mut terminal = Terminal::new(TestBackend::new(180, 24)).unwrap();
        let style = Style::new().bg(Color::DarkGray);
        terminal
            .draw(|frame| {
                let layout = ChatLayout::new(frame.area(), 1, None, Header::Details);
                render_composer(
                    frame,
                    layout.composer,
                    vec![Line::raw("Draft")],
                    Some((0, 5)),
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
