use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use super::wrapping::{cursor_position, text_for_display, visible_prefix, wrapped_lines};
use crate::text::width::display_width;

pub(super) struct VisualRows {
    ranges: Vec<Range<usize>>,
    width: u16,
}

impl VisualRows {
    pub fn new(text: &str, width: usize) -> Self {
        let width = u16::try_from(width).unwrap_or(u16::MAX).max(1);
        let ranges = wrapped_lines(&text_for_display(text), width);
        Self { ranges, width }
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn cursor(&self, text: &str, offset: usize) -> (usize, usize) {
        cursor_position(text, &self.ranges, self.width, offset).unwrap_or((0, 0))
    }

    pub fn offset(&self, text: &str, row: usize, column: usize) -> usize {
        let range = &self.ranges[row];
        let end = range.end - 1;
        let mut last = range.start;
        let mut cells = 0;
        for (index, glyph) in text[range.start..end].grapheme_indices(true) {
            last = range.start + index;
            cells += display_width(&text_for_display(glyph));
            if cells > column || cells >= usize::from(self.width) {
                return last;
            }
        }
        // A shared boundary belongs to the next visual row.
        if self
            .ranges
            .get(row + 1)
            .is_some_and(|next| next.start == end)
        {
            last
        } else {
            end
        }
    }

    pub fn display(&self, text: &str, first: usize, count: usize) -> Vec<String> {
        self.ranges
            .iter()
            .skip(first)
            .take(count)
            .map(|range| {
                let text = &text[range.start..range.end - 1];
                text_for_display(visible_prefix(text, self.width)).into_owned()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_insertion_point_visible_at_a_full_row() {
        let text = "hello world";
        let rows = VisualRows::new(text, 5);
        let display = rows.display(text, 0, 10);
        assert_eq!(display[0].trim_end(), "hello");
        assert_eq!(display[1], "world");
        assert_eq!(rows.cursor(text, text.len()), (2, 0));
        assert_eq!(rows.offset(text, 1, 4), "hello worl".len());
    }

    #[test]
    fn codex_wrapping_preserves_compound_graphemes_and_tab_cells() {
        let text = "\t👩‍👩x";
        let rows = VisualRows::new(text, 4);
        assert_eq!(rows.display(text, 0, 10), [" 👩‍👩x", ""]);
        assert_eq!(rows.cursor(text, "\t👩‍👩".len()), (0, 3));
        assert_eq!(rows.cursor(text, text.len()), (1, 0));
    }

    #[test]
    fn an_image_mark_never_breaks_across_rows() {
        let text = "Here is the run [image 12]. Why?";
        // The mark is 11 cells; at 12 it moves whole to the next row rather than
        // splitting between `image` and `12]`.
        let rows = VisualRows::new(text, 12);
        let display = rows.display(text, 0, 10);
        assert!(
            display.iter().all(|row| !row.ends_with("[image")),
            "{display:?}"
        );
        assert!(
            display.iter().any(|row| row.contains("[image 12]")),
            "{display:?}"
        );
        let (row, _) = rows.cursor(text, text.find("12]").unwrap() + 3);
        assert!(rows.display(text, row, 1)[0].contains("[image 12]"));
    }
}
