use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

use super::keys::Keys;
use super::section::pad_between;
use crate::surface;

/// Cells between the panel edge and its content.
pub(crate) const INSET: u16 = 2;

/// A raised panel that sits above the status line: a bold title with
/// optional details on the right, an optional muted subtitle, the body, and
/// key hints in the footer row under the status line.
#[derive(Default)]
pub(crate) struct Pane {
    title: String,
    meta: Vec<Span<'static>>,
    subtitle: Option<String>,
    keys: Keys,
}

impl Pane {
    pub(crate) fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    pub(crate) fn meta(mut self, meta: impl Into<Vec<Span<'static>>>) -> Self {
        self.meta = meta.into();
        self
    }

    pub(crate) fn meta_text(self, meta: impl Into<String>) -> Self {
        self.meta(vec![Span::styled(meta.into(), surface::quiet())])
    }

    pub(crate) fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub(crate) fn keys(mut self, keys: Keys) -> Self {
        self.keys = keys;
        self
    }

    /// Rows the panel needs around a body of `body` rows.
    pub(crate) fn height(&self, body: u16) -> u16 {
        body + self.chrome()
    }

    fn chrome(&self) -> u16 {
        if self.title.is_empty() {
            2
        } else {
            4 + u16::from(self.subtitle.is_some())
        }
    }

    /// The panel's area for a body of `body` rows, above the status line.
    pub(crate) fn area(&self, screen: Rect, body: u16) -> Rect {
        at_bottom(screen, self.height(body))
    }

    /// Draw the frame and return the area left for the body.
    pub(crate) fn render(&self, frame: &mut Frame<'_>, area: Rect) -> Rect {
        frame.render_widget(Clear, area);
        frame.buffer_mut().set_style(area, surface::screen_style());
        frame.buffer_mut().set_style(area, surface::raised());
        let width = area.width.saturating_sub(2 * INSET);
        let inner_x = area.x + INSET.min(area.width);
        let mut y = area.y + 1;
        if !self.title.is_empty() && y < area.bottom() {
            let mut title = vec![Span::styled(
                surface::fit(&self.title, usize::from(width)),
                surface::foreground().add_modifier(Modifier::BOLD),
            )];
            let right_width: usize = self.meta.iter().map(Span::width).sum();
            if !self.meta.is_empty() && title[0].width() + right_width + 2 <= usize::from(width) {
                pad_between(&mut title, self.meta.clone(), width);
            }
            frame.render_widget(
                Paragraph::new(Line::from(title)),
                Rect::new(inner_x, y, width, 1),
            );
            y += 1;
            if let Some(subtitle) = &self.subtitle
                && y < area.bottom()
            {
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        surface::fit(subtitle, usize::from(width)),
                        surface::quiet(),
                    )),
                    Rect::new(inner_x, y, width, 1),
                );
                y += 1;
            }
            y += 1;
        }
        let footer = frame.area().bottom().saturating_sub(1);
        if footer >= area.bottom() && footer > frame.area().y {
            let row = Rect::new(frame.area().x, footer, frame.area().width, 1);
            frame.render_widget(Clear, row);
            frame.buffer_mut().set_style(row, surface::status_line());
            let mut hints = vec![Span::raw(" ")];
            hints.extend(self.keys.fit(row.width.saturating_sub(1)).spans);
            frame.render_widget(Paragraph::new(Line::from(hints)), row);
        }
        let bottom = area.bottom().saturating_sub(1).max(y);
        Rect::new(inner_x, y.min(bottom), width, bottom.saturating_sub(y))
    }
}

/// A full-width area of `height` rows that ends above the status and footer rows.
pub(crate) fn at_bottom(screen: Rect, height: u16) -> Rect {
    let end = screen.bottom().saturating_sub(2);
    let height = height.min(end.saturating_sub(screen.top()));
    Rect::new(screen.x, end - height, screen.width, height)
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;

    fn row(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
    }

    #[test]
    fn a_panel_frames_its_body_and_puts_keys_in_the_footer() {
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        let mut body = Rect::ZERO;
        terminal
            .draw(|frame| {
                let panel = Pane::new("Accounts")
                    .meta_text("2 ready")
                    .keys(Keys::new(&[("⏎", "use"), ("esc", "close")]));
                let area = panel.area(frame.area(), 3);
                assert_eq!(area, Rect::new(0, 3, 40, 7));
                body = panel.render(frame, area);
            })
            .unwrap();
        assert_eq!(body, Rect::new(2, 6, 36, 3));
        let buffer = terminal.backend().buffer();
        assert_eq!(
            row(buffer, 4).trim_end(),
            "  Accounts                     2 ready"
        );
        assert_eq!(row(buffer, 11).trim_end(), " ⏎ use   esc close");
    }

    #[test]
    fn a_tiny_screen_never_panics() {
        for (width, height) in [(1, 1), (4, 3), (8, 5)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| {
                    let panel = Pane::new("Title").subtitle("Sub").meta_text("meta");
                    let area = panel.area(frame.area(), 10);
                    let body = panel.render(frame, area);
                    assert!(body.bottom() <= frame.area().bottom());
                })
                .unwrap();
        }
    }
}
