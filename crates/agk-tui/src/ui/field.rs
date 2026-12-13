use ratatui::{
    style::{Modifier, Style},
    text::Span,
};

use crate::surface;
use crate::text::width::display_width;

/// A one-line input of `cells` cells on the line color. A focused field ends
/// in an amber cursor; text wider than the field keeps its end in view.
pub(crate) fn field(text: &str, focused: bool, cells: usize) -> Vec<Span<'static>> {
    let cells = cells.max(2);
    let room = if focused { cells - 1 } else { cells };
    let shown = tail(text, room);
    let used = display_width(&shown);
    let mut spans = vec![Span::styled(shown, style())];
    if focused {
        spans.push(Span::styled("▌", cursor_style()));
    }
    spans.push(Span::styled(" ".repeat(room.saturating_sub(used)), style()));
    spans
}

/// A secret: one dot per character, never the characters.
pub(crate) fn secret(count: usize, focused: bool, cells: usize) -> Vec<Span<'static>> {
    field(&"•".repeat(count.min(cells)), focused, cells)
}

/// The last `cells` cells of `text`, marked with `…` when cut.
fn tail(text: &str, cells: usize) -> String {
    if display_width(text) <= cells {
        return text.to_owned();
    }
    let mut kept: Vec<char> = Vec::new();
    let mut width = 1;
    for ch in text.chars().rev() {
        let next = display_width(ch.encode_utf8(&mut [0; 4]));
        if width + next > cells {
            break;
        }
        width += next;
        kept.push(ch);
    }
    std::iter::once('…').chain(kept.into_iter().rev()).collect()
}

fn style() -> Style {
    if surface::color_enabled() {
        Style::new()
            .fg(surface::rgb(surface::palette().foreground))
            .bg(surface::rgb(surface::palette().line))
    } else {
        Style::new().add_modifier(Modifier::UNDERLINED)
    }
}

fn cursor_style() -> Style {
    if surface::color_enabled() {
        style().fg(surface::rgb(surface::palette().accent))
    } else {
        style()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(spans: &[Span<'_>]) -> String {
        spans.iter().map(|span| span.content.as_ref()).collect()
    }

    #[test]
    fn fields_keep_their_width_and_the_end_of_long_text() {
        assert_eq!(text(&field("abc", true, 8)), "abc▌    ");
        assert_eq!(text(&field("abc", false, 8)), "abc     ");
        let long = text(&field("https://example.com/compatible-mode/v1", true, 12));
        assert_eq!(display_width(&long), 12);
        assert!(long.starts_with('…') && long.ends_with("v1▌"), "{long}");
        assert_eq!(text(&secret(3, true, 6)), "•••▌  ");
    }
}
