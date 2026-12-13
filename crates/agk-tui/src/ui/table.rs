use ratatui::{
    style::Style,
    text::{Line, Span},
};

use crate::surface;

/// A row the user can choose: an amber `›` and an amber tint when selected.
pub(crate) fn choice(spans: Vec<Span<'static>>, selected: bool, width: u16) -> Line<'static> {
    let marker = if selected {
        Span::styled("› ", surface::accent())
    } else {
        Span::raw("  ")
    };
    let mut row = vec![marker];
    row.extend(spans);
    let used: usize = row.iter().map(Span::width).sum();
    row.push(Span::raw(
        " ".repeat(usize::from(width).saturating_sub(used)),
    ));
    let line = Line::from(row);
    if selected {
        line.patch_style(row_tint())
    } else {
        line
    }
}

/// The background of a selected row, keeping each span's own color.
fn row_tint() -> Style {
    if surface::color_enabled() {
        Style::new().bg(surface::rgb(surface::palette().accent_background))
    } else {
        Style::new().add_modifier(ratatui::style::Modifier::REVERSED)
    }
}

/// Pad or cut `text` to exactly `cells` cells.
pub(crate) fn cell(text: &str, cells: usize) -> String {
    let text = surface::fit(text, cells);
    let width = crate::text::width::display_width(&text);
    format!("{text}{}", " ".repeat(cells.saturating_sub(width)))
}

/// Right-align `text` in `cells` cells.
pub(crate) fn right(text: &str, cells: usize) -> String {
    let text = surface::fit(text, cells);
    let width = crate::text::width::display_width(&text);
    format!("{}{text}", " ".repeat(cells.saturating_sub(width)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_fills_its_row_and_marks_selection() {
        let row = choice(vec![Span::raw("Anthropic")], true, 20);
        assert_eq!(row.width(), 20);
        assert!(row.to_string().starts_with("› Anthropic"));
        let row = choice(vec![Span::raw("Gemini")], false, 20);
        assert!(row.to_string().starts_with("  Gemini"));
        assert_eq!(cell("gemini-4-hydrogen", 8), "gemini-…");
        assert_eq!(right("$1.20", 7), "  $1.20");
    }
}
