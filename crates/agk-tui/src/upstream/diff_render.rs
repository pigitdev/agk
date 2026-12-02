// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
//! Codex's diff line wrapping, line-number gutter, and terminal color palette.

use ratatui::{
    style::{Color, Style},
    text::{Line as RtLine, Span as RtSpan},
};
use similar::ChangeTag;
use unicode_segmentation::UnicodeSegmentation;

use super::width::display_width;
use crate::surface;

/// Replacement for a tab character in rendered diff content.
const TAB_REPLACEMENT: &str = "    ";
/// Display width of a tab character in columns.
const TAB_WIDTH: usize = TAB_REPLACEMENT.len();

// -- Diff background palette --------------------------------------------------
//
// Dark-theme tints are subtle enough to avoid clashing with syntax colors.
// Light-theme values match GitHub's diff colors for familiarity.  The gutter
// (line-number column) uses slightly more saturated variants on light
// backgrounds so the numbers remain readable against the pastel line background.
// Truecolor palette.
const DARK_TC_ADD_LINE_BG_RGB: (u8, u8, u8) = (33, 58, 43); // #213A2B
const DARK_TC_DEL_LINE_BG_RGB: (u8, u8, u8) = (74, 34, 29); // #4A221D
const LIGHT_TC_ADD_LINE_BG_RGB: (u8, u8, u8) = (218, 251, 225); // #dafbe1
const LIGHT_TC_DEL_LINE_BG_RGB: (u8, u8, u8) = (255, 235, 233); // #ffebe9
const LIGHT_TC_ADD_NUM_BG_RGB: (u8, u8, u8) = (172, 238, 187); // #aceebb
const LIGHT_TC_DEL_NUM_BG_RGB: (u8, u8, u8) = (255, 206, 203); // #ffcecb
const LIGHT_TC_GUTTER_FG_RGB: (u8, u8, u8) = (31, 35, 40); // #1f2328

/// Split styled spans into chunks that fit within `max_cols` display columns.
///
/// Returns one `Vec<RtSpan>` per output line.  Styles are preserved across
/// split boundaries so that wrapping never loses syntax coloring.
///
/// The algorithm walks graphemes using their Unicode display width (with tabs
/// expanded to [`TAB_WIDTH`] columns).  When a character would overflow the
/// current line, the accumulated text is flushed and a new line begins.  A
/// single character wider than the remaining space forces a line break *before*
/// the character so that progress is always made (avoiding infinite loops on
/// CJK characters or tabs at the end of a line).
pub(crate) fn wrap_styled_spans(
    spans: &[RtSpan<'static>],
    max_cols: usize,
) -> Vec<Vec<RtSpan<'static>>> {
    let mut result: Vec<Vec<RtSpan<'static>>> = Vec::new();
    let mut current_line: Vec<RtSpan<'static>> = Vec::new();
    let mut col: usize = 0;

    for span in spans {
        let style = span.style;
        let text = span.content.as_ref();
        let mut remaining = text;

        while !remaining.is_empty() {
            // Accumulate characters until we fill the line.
            let mut byte_end = 0;
            let mut chars_col = 0;

            for grapheme in remaining.graphemes(/*is_extended*/ true) {
                // Tabs have no Unicode width; treat them as TAB_WIDTH columns.
                let w = if grapheme == "\t" {
                    TAB_WIDTH
                } else {
                    display_width(grapheme)
                };
                if col + chars_col + w > max_cols {
                    // Adding this character would exceed the line width.
                    // Break here; if this is the first character in `remaining`
                    // we will flush/start a new line in the `byte_end == 0`
                    // branch below before consuming it.
                    break;
                }
                byte_end += grapheme.len();
                chars_col += w;
            }

            if byte_end == 0 {
                // Single character wider than remaining space — force onto a
                // new line so we make progress.
                if !current_line.is_empty() {
                    result.push(std::mem::take(&mut current_line));
                }
                // Take at least one character to avoid an infinite loop.
                let Some(grapheme) = remaining.graphemes(/*is_extended*/ true).next() else {
                    break;
                };
                let ch_len = grapheme.len();
                current_line.push(RtSpan::styled(
                    remaining[..ch_len].replace('\t', TAB_REPLACEMENT),
                    style,
                ));
                // Use fallback width 1 (not 0) so this branch always advances
                // even if `ch` has unknown/zero display width.
                col = if grapheme == "\t" {
                    TAB_WIDTH
                } else {
                    display_width(grapheme).max(/*other*/ 1)
                };
                remaining = &remaining[ch_len..];
                continue;
            }

            let (chunk, rest) = remaining.split_at(byte_end);
            current_line.push(RtSpan::styled(chunk.replace('\t', TAB_REPLACEMENT), style));
            col += chars_col;
            remaining = rest;

            // If we exactly filled or exceeded the line, start a new one.
            // Do not gate on !remaining.is_empty() — the next span in the
            // outer loop may still have content that must start on a fresh line.
            if col >= max_cols {
                result.push(std::mem::take(&mut current_line));
                col = 0;
            }
        }
    }

    // Push the last line (always at least one, even if empty).
    if !current_line.is_empty() || result.is_empty() {
        result.push(current_line);
    }

    result
}

pub(crate) fn line_number_width(max_line_number: usize) -> usize {
    if max_line_number == 0 {
        1
    } else {
        max_line_number.to_string().len()
    }
}

pub(crate) fn render_line(
    line_number: usize,
    kind: ChangeTag,
    spans: &[RtSpan<'static>],
    width: usize,
    gutter_width: usize,
) -> Vec<RtLine<'static>> {
    let (sign, sign_style, fill, gutter) = diff_styles(kind);
    let gutter_width = gutter_width.min(width.saturating_sub(3)).max(1);
    let available = width.saturating_sub(gutter_width + 2).max(1);
    wrap_styled_spans(spans, available)
        .into_iter()
        .enumerate()
        .map(|(index, chunk)| {
            let mut spans = if index == 0 {
                vec![
                    RtSpan::styled(format!("{line_number:>gutter_width$} "), gutter),
                    RtSpan::styled(sign, sign_style),
                ]
            } else {
                vec![RtSpan::styled(" ".repeat(gutter_width + 2), gutter)]
            };
            spans.extend(chunk);
            let remaining = width.saturating_sub(spans.iter().map(RtSpan::width).sum());
            spans.push(RtSpan::raw(" ".repeat(remaining)));
            RtLine::from(spans).style(fill)
        })
        .collect()
}

fn diff_styles(kind: ChangeTag) -> (&'static str, Style, Style, Style) {
    let (sign, foreground, dark, light, light_gutter) = match kind {
        ChangeTag::Insert => (
            "+",
            Color::Green,
            DARK_TC_ADD_LINE_BG_RGB,
            LIGHT_TC_ADD_LINE_BG_RGB,
            LIGHT_TC_ADD_NUM_BG_RGB,
        ),
        ChangeTag::Delete => (
            "-",
            Color::Red,
            DARK_TC_DEL_LINE_BG_RGB,
            LIGHT_TC_DEL_LINE_BG_RGB,
            LIGHT_TC_DEL_NUM_BG_RGB,
        ),
        ChangeTag::Equal => return (" ", Style::default(), Style::default(), Style::new().dim()),
    };
    if !surface::color_enabled() {
        return (
            sign,
            Style::new().bold(),
            Style::default(),
            Style::new().dim(),
        );
    }
    let light_theme = surface::light_background();
    let rgb = |(r, g, b)| Color::Rgb(r, g, b);
    let fill = Style::new().bg(rgb(if light_theme { light } else { dark }));
    let gutter = if light_theme {
        Style::new()
            .fg(rgb(LIGHT_TC_GUTTER_FG_RGB))
            .bg(rgb(light_gutter))
    } else {
        Style::new().dim()
    };
    (sign, Style::new().fg(foreground), fill, gutter)
}
