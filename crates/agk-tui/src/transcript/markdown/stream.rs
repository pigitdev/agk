// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted for AGK. See THIRD_PARTY.md in this crate.

use pulldown_cmark::{Event, Parser};
use ratatui::text::{Line, Span};

use crate::{surface, text::lines::prefix_lines};

use super::{BlockSpacing, options, render_segment};

/// Keep the raw answer for reflow while committing finished top-level blocks
/// to the render buffer. The mutable block is re-rendered as the stream grows.
#[derive(Default)]
pub(crate) struct MarkdownStreamCollector {
    buffer: String,
    layout: StreamLayout,
}

#[derive(Default)]
struct StreamLayout {
    examined: usize,
    committed_source: usize,
    committed_rows: usize,
    spacing: BlockSpacing,
    whole_document: bool,
}

impl MarkdownStreamCollector {
    pub fn push_delta(&mut self, delta: &str) {
        self.buffer.push_str(delta);
    }

    pub fn finalize_and_take_source(&mut self) -> String {
        self.layout = StreamLayout::default();
        std::mem::take(&mut self.buffer)
    }

    pub fn update_rows(
        &mut self,
        rows: &mut Vec<Line<'static>>,
        start: usize,
        width: usize,
        rebuild: bool,
    ) {
        if rebuild {
            self.layout = StreamLayout::default();
        }
        let source = &self.buffer;
        let state = &mut self.layout;
        if !state.whole_document {
            // Backslash display math can span CommonMark blocks. Reference
            // definitions can retroactively resolve links in an earlier block.
            let lookbehind = source.floor_char_boundary(state.examined.saturating_sub(1));
            if source[lookbehind..].contains(r"\[") {
                state.whole_document = true;
            }
            if let Some(newline) = source[state.examined..].rfind('\n')
                && !state.whole_document
            {
                let completed = state.examined + newline + 1;
                let pending = &source[state.committed_source..completed];
                let parser = Parser::new_ext(pending, options());
                if parser.reference_definitions().iter().next().is_some() {
                    state.whole_document = true;
                } else if let Some(boundary) = trailing_block(parser).filter(|&end| end > 0) {
                    rows.truncate(start + state.committed_rows);
                    let (finished, spacing) =
                        render_segment(&pending[..boundary], width, true, state.spacing);
                    state.spacing = spacing;
                    let previous = state.committed_rows;
                    state.committed_rows += finished.len();
                    state.committed_source += boundary;
                    append(rows, finished, previous == 0);
                }
            }
        }
        state.examined = source.len();
        if state.whole_document {
            state.committed_source = 0;
            state.committed_rows = 0;
            state.spacing = BlockSpacing::default();
        }
        rows.truncate(start + state.committed_rows);
        let (tail, _) = render_segment(
            &source[state.committed_source..],
            width,
            true,
            state.spacing,
        );
        append(rows, tail, state.committed_rows == 0);
    }
}

fn trailing_block(parser: Parser<'_>) -> Option<usize> {
    let mut depth = 0usize;
    let mut last = None;
    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(_) => {
                if depth == 0 {
                    last = Some(range.start);
                }
                depth += 1;
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Rule | Event::DisplayMath(_) if depth == 0 => last = Some(range.start),
            _ => {}
        }
    }
    last
}

fn append(rows: &mut Vec<Line<'static>>, lines: Vec<Line<'static>>, first: bool) {
    let marker = if first {
        Span::styled("• ", surface::quiet())
    } else {
        Span::raw("  ")
    };
    rows.extend(prefix_lines(lines, marker, Span::raw("  ")));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_blocks_preserve_layout_and_retain_committed_rows() {
        let mut stream = MarkdownStreamCollector::default();
        let mut rows = Vec::new();
        for delta in [
            "# Title\n\nFirst ",
            "paragraph.\n\n",
            "- first\n- second\n\n",
            "```rust\nfn main() {}\n",
            "```\n\n",
            "Next line\n",
            "and the rest",
            "\n\n---\n\n",
            "and final",
        ] {
            stream.push_delta(delta);
            stream.update_rows(&mut rows, 0, 60, false);
            let mut expected = Vec::new();
            append(
                &mut expected,
                super::super::render(&stream.buffer, 60, true),
                true,
            );
            assert_eq!(rows, expected, "{}", stream.buffer);
        }
        assert!(stream.layout.committed_source > 0);
        let original = rows[0].spans[1].content.as_ptr();
        stream.push_delta(" words");
        stream.update_rows(&mut rows, 0, 60, false);
        assert_eq!(rows[0].spans[1].content.as_ptr(), original);
    }

    #[test]
    fn late_link_definitions_can_update_previously_committed_text() {
        let mut stream = MarkdownStreamCollector::default();
        let mut rows = Vec::new();
        stream.push_delta("[Link][ref]\n\nSecond.\n\nThird.\n");
        stream.update_rows(&mut rows, 0, 80, false);
        assert!(stream.layout.committed_source > 0);
        stream.push_delta("\n[ref]: https://example.test\n");
        stream.update_rows(&mut rows, 0, 80, false);
        assert!(stream.layout.whole_document);
        let mut expected = Vec::new();
        append(
            &mut expected,
            super::super::render(&stream.buffer, 80, true),
            true,
        );
        assert_eq!(rows, expected);
    }
}
