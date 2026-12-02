use std::ops::Range;

use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::text::width::display_width;

pub(super) struct Hit {
    pub row: usize,
    pub cells: Range<usize>,
}

/// Search rendered rows. ASCII case folding preserves byte offsets and keeps
/// literal Unicode text searchable without splitting its UTF-8 sequence.
pub(super) fn find(lines: &[Line<'static>], query: &str, index: usize) -> (usize, Option<Hit>) {
    if query.is_empty() {
        return (0, None);
    }
    let query = query.to_ascii_lowercase();
    let mut count = 0;
    let mut first = None;
    let mut active = None;
    for (row, line) in lines.iter().enumerate() {
        let text = line.to_string();
        for (offset, text_match) in text.to_ascii_lowercase().match_indices(&query) {
            if count == 0 || count == index {
                let start = display_width(&text[..offset]);
                let hit = Hit {
                    row,
                    cells: start..start + display_width(text_match),
                };
                if count == index {
                    active = Some(hit);
                } else {
                    first = Some(hit);
                }
            }
            count += 1;
        }
    }
    (count, active.or(first))
}

/// Apply styling and extract the same characters. Mouse positions refer to
/// cells, so a wide grapheme is selected as a whole if either cell is hit.
pub(super) fn paint(line: &mut Line<'static>, cells: Range<usize>, style: Style) -> String {
    let mut column = 0;
    let mut text = String::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    for span in std::mem::take(&mut line.spans) {
        for glyph in span.content.graphemes(true) {
            let next = column + display_width(glyph);
            let selected = column < cells.end && next > cells.start;
            let ink = if selected {
                span.style.patch(style)
            } else {
                span.style
            };
            if selected {
                text.push_str(glyph);
            }
            if let Some(previous) = spans.last_mut().filter(|previous| previous.style == ink) {
                previous.content.to_mut().push_str(glyph);
            } else {
                spans.push(Span::styled(glyph.to_owned(), ink));
            }
            column = next;
        }
    }
    line.spans = spans;
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_matches_and_selection_share_terminal_columns() {
        let mut lines = vec![Line::raw("前 Kitty kitty")];
        let (total, hit) = find(&lines, "KITTY", 1);
        assert_eq!(total, 2);
        let hit = hit.unwrap();
        assert_eq!(hit.cells, 9..14);
        assert_eq!(
            paint(&mut lines[0], hit.cells, Style::new().reversed()),
            "kitty"
        );
        assert_eq!(paint(&mut lines[0], 1..2, Style::new()), "前");
        assert_eq!(lines[0].to_string(), "前 Kitty kitty");
    }
}
