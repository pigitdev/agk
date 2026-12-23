// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted for Snout. See THIRD_PARTY.md in this crate.

use unicode_width::UnicodeWidthStr;

/// Returns the display width Ratatui uses for terminal text without its `u16` limit.
pub(crate) fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
        + text
            .chars()
            .filter(|ch| matches!(ch, '\u{FF9E}' | '\u{FF9F}'))
            .count()
}

pub(crate) fn line_width(line: &ratatui::text::Line<'_>) -> usize {
    line.spans
        .iter()
        .map(|span| display_width(&span.content))
        .sum()
}
