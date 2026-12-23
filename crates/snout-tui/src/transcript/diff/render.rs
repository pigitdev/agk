// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
//! Codex's diff line-number gutter and terminal color palette.

use ratatui::{
    style::{Color, Style},
    text::{Line as RtLine, Span as RtSpan},
};
use similar::ChangeTag;

use crate::surface;
use crate::text::wrapping::wrap_styled_spans;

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
