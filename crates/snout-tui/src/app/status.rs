// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
//! Smooth, whole-grapheme status shimmer with the desktop's cadenced sweep.
//!
//! Only brightness changes: the moving band uses the terminal foreground, while
//! the remaining text blends halfway into the background. The wave spans at
//! least six terminal columns so short labels do not flash one letter at a time.
//! New headers wait 600 ms, then sweep for one second every four seconds.
//! Unknown palettes use static dim text instead of a stepped animation.

use std::time::{Duration, Instant};

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::surface;
use crate::text::safe_text;

pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(32);
const DOT_INTERVAL: Duration = Duration::from_millis(500);
const SUMMARY_LIMIT: usize = 4096;

#[derive(Default)]
pub(super) struct LiveSummary {
    text: String,
    started: Option<Instant>,
}

impl LiveSummary {
    pub fn append(&mut self, text: &str) {
        let text = safe_text(text);
        let end = text.floor_char_boundary((SUMMARY_LIMIT - self.text.len()).min(text.len()));
        if end != 0 {
            self.started.get_or_insert_with(Instant::now);
            self.text.push_str(&text[..end]);
        }
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.started = None;
    }

    pub fn label(&self) -> Option<(&str, Instant)> {
        let text = self.text.lines().find_map(|line| {
            let text = line.trim().trim_matches(['#', '*', '_', '`']).trim();
            (!text.is_empty()).then_some(text)
        })?;
        Some((text, self.started?))
    }
}

pub(crate) fn frame_interval() -> Duration {
    if surface::color_enabled() {
        FRAME_INTERVAL
    } else {
        DOT_INTERVAL
    }
}

/// The tab title's turning glyph while a turn runs: a quarter turn a frame,
/// one full turn a second. It leads the title so a narrow tab still shows it.
const TITLE_FRAMES: [char; 4] = ['◐', '◓', '◑', '◒'];
pub(crate) const TITLE_FRAME: Duration = Duration::from_millis(250);

pub(crate) fn title_spinner(elapsed: Duration) -> char {
    let frame = elapsed.as_millis() / TITLE_FRAME.as_millis();
    let index = usize::try_from(frame % TITLE_FRAMES.len() as u128).unwrap_or_default();
    TITLE_FRAMES[index]
}

pub(super) fn activity_dot(elapsed: Duration) -> Span<'static> {
    let visible = (elapsed.as_millis() / DOT_INTERVAL.as_millis()).is_multiple_of(2);
    Span::styled(if visible { "● " } else { "  " }, surface::accent())
}

// Match the desktop app's thinking and reasoning header timings.
const START_DELAY: Duration = Duration::from_millis(/*millis*/ 600);
const SWEEP_SECONDS: f64 = 1.0;
const INTERVAL_SECONDS: f64 = 4.0;

pub(crate) fn summary_shimmer(text: &str, elapsed: Duration) -> Vec<Span<'static>> {
    if !surface::color_enabled() {
        return vec![Span::styled(text.to_owned(), Style::default().dim())];
    }
    let (fg, bg) = surface::terminal_colors();
    let width = text.width() as f64;
    let half_width = (width * 0.1).max(/*other*/ 3.0);
    let sweep =
        (elapsed.saturating_sub(START_DELAY).as_secs_f64() % INTERVAL_SECONDS).min(SWEEP_SECONDS);
    let position = sweep / SWEEP_SECONDS * (width + 2.0 * half_width) - half_width;
    let mut column = 0.0;
    text.graphemes(/*is_extended*/ true)
        .map(|grapheme| {
            let glyph_width = grapheme.width() as f64;
            let center = column + glyph_width / 2.0;
            column += glyph_width;
            let distance = ((center - position).abs() / half_width).min(/*other*/ 1.0);
            let intensity = 0.5 * (1.0 + (std::f64::consts::PI * distance).cos());
            let alpha = (0.5 + 0.5 * intensity) as f32;
            let style = Style::default().fg(rgb_color(surface::blend(fg, bg, alpha)));
            Span::styled(grapheme.to_owned(), style)
        })
        .collect()
}

/// Animate only the running status so the invocation stays in place and readable.
pub(super) fn shimmer_tool(row: &mut Line<'static>, elapsed: Duration) {
    if let Some(index) = row
        .spans
        .iter()
        .position(|span| span.content == "  Running")
    {
        row.spans
            .splice(index..=index, summary_shimmer("  Running", elapsed));
    }
}

pub fn fmt_elapsed_compact(elapsed_secs: u64) -> String {
    if elapsed_secs < 60 {
        return format!("{elapsed_secs}s");
    }
    if elapsed_secs < 3600 {
        let minutes = elapsed_secs / 60;
        let seconds = elapsed_secs % 60;
        return format!("{minutes}m {seconds:02}s");
    }
    let hours = elapsed_secs / 3600;
    let minutes = (elapsed_secs % 3600) / 60;
    let seconds = elapsed_secs % 60;
    format!("{hours}h {minutes:02}m {seconds:02}s")
}

fn rgb_color((r, g, b): (u8, u8, u8)) -> ratatui::style::Color {
    ratatui::style::Color::Rgb(r, g, b)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_title_glyph_turns_a_quarter_each_frame_and_comes_round() {
        let frames: String = (0..5)
            .map(|frame| super::title_spinner(super::TITLE_FRAME * frame))
            .collect();
        assert_eq!(frames, "◐◓◑◒◐");
        assert_eq!(
            super::title_spinner(super::TITLE_FRAME + super::TITLE_FRAME / 2),
            '◓'
        );
    }

    use super::*;

    #[test]
    fn activity_dot_blinks_without_moving_the_label() {
        let visible = activity_dot(Duration::ZERO);
        let hidden = activity_dot(DOT_INTERVAL);
        assert_eq!(visible.content, "● ");
        assert_eq!(hidden.content, "  ");
        assert_eq!(visible.width(), hidden.width());
        assert_eq!(visible, activity_dot(DOT_INTERVAL * 2));
    }

    #[test]
    fn working_sweep_moves_without_modifying_the_text() {
        let idle = summary_shimmer("Working", Duration::from_millis(100));
        let sweep = summary_shimmer("Working", Duration::from_millis(1100));
        assert_eq!(
            sweep
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "Working"
        );
        if surface::color_enabled() {
            assert_ne!(idle, sweep);
        }
        assert_eq!(fmt_elapsed_compact(61), "1m 01s");
    }
}
