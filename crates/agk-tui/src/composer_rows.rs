// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted from the visual ranges and cursor movement in Codex's textarea.

use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::upstream::width::display_width;

pub(super) struct VisualRows {
    ranges: Vec<Range<usize>>,
    width: usize,
}

impl VisualRows {
    pub fn new(text: &str, width: usize) -> Self {
        let mut ranges = Vec::new();
        let mut offset = 0;
        for line in text.split('\n') {
            let mut start = 0;
            let mut column = 0;
            let content_end = line.trim_end_matches(is_breakable_space).len();
            let mut word_break = None;
            let mut has_text = false;
            for (index, glyph) in line.grapheme_indices(true) {
                let cells = glyph_width(glyph);
                let whitespace = glyph.chars().all(is_breakable_space);
                let hanging = whitespace && has_text && index < content_end;
                if !hanging && column > 0 && column + cells > width {
                    let (end, carried) = word_break
                        .filter(|(end, _)| *end > start)
                        .unwrap_or((index, column));
                    ranges.push(offset + start..offset + end);
                    start = end;
                    column -= carried;
                    if column > 0 && column + cells > width {
                        ranges.push(offset + start..offset + index);
                        start = index;
                        column = 0;
                    }
                    word_break = None;
                    has_text = column > 0;
                }
                column += cells;
                has_text |= !whitespace;
                if whitespace {
                    word_break = Some((index + glyph.len(), column));
                }
            }
            let end = offset + line.len();
            ranges.push(offset + start..end);
            // A full final row needs a cell for the end-of-line insertion point.
            if column >= width {
                ranges.push(end..end);
            }
            offset = end + 1;
        }
        Self { ranges, width }
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn cursor(&self, text: &str, offset: usize) -> (usize, usize) {
        let row = self.ranges.partition_point(|range| range.start <= offset) - 1;
        let column: usize = text[self.ranges[row].start..offset]
            .graphemes(true)
            .map(glyph_width)
            .sum();
        if column >= self.width
            && self
                .ranges
                .get(row + 1)
                .is_some_and(|next| next.start == self.ranges[row].end)
        {
            (row + 1, 0)
        } else {
            (row, column.min(self.width.saturating_sub(1)))
        }
    }

    pub fn offset(&self, text: &str, row: usize, column: usize) -> usize {
        let range = &self.ranges[row];
        let mut cells = 0;
        for (position, glyph) in text[range.clone()].grapheme_indices(true) {
            cells += glyph_width(glyph);
            if cells > column
                || cells >= self.width
                || self.ranges.get(row + 1).is_some_and(|next| {
                    next.start == range.end && range.start + position + glyph.len() == range.end
                })
            {
                return range.start + position;
            }
        }
        range.end
    }

    pub fn display(&self, text: &str, first: usize, count: usize) -> Vec<String> {
        self.ranges
            .iter()
            .skip(first)
            .take(count)
            .map(|range| {
                let row = text[range.clone()].replace('\t', " ");
                if display_width(&row) > self.width {
                    row.trim_end_matches(is_breakable_space).to_owned()
                } else {
                    row
                }
            })
            .collect()
    }
}

fn glyph_width(glyph: &str) -> usize {
    if glyph == "\t" {
        1
    } else {
        display_width(glyph)
    }
}

fn is_breakable_space(ch: char) -> bool {
    ch.is_whitespace() && !matches!(ch, '\u{a0}' | '\u{2007}' | '\u{202f}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_keeps_words_and_reserves_caret_cell() {
        let text = "hello world";
        let rows = VisualRows::new(text, 5);
        assert_eq!(rows.display(text, 0, 10), ["hello", "world", ""]);
        assert_eq!(rows.cursor(text, "hello ".len()), (1, 0));
        assert_eq!(rows.cursor(text, text.len()), (2, 0));
        assert_eq!(rows.offset(text, 1, 4), "hello worl".len());
    }

    #[test]
    fn cursor_and_rendering_agree_on_tabs_and_wide_graphemes() {
        let text = "\t👩‍👩x";
        let rows = VisualRows::new(text, 4);
        assert_eq!(rows.display(text, 0, 10), [" 👩‍👩x", ""]);
        assert_eq!(rows.cursor(text, "\t👩‍👩".len()), (0, 3));
        assert_eq!(rows.cursor(text, text.len()), (1, 0));
    }
}
