use ratatui::{style::Style, text::Span};

use crate::surface::{self, Rgb};

/// Left-aligned eighth blocks, from one eighth to seven eighths of a cell.
pub(crate) const LEFT_EIGHTHS: [&str; 7] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉"];

/// How full a gauge is, and so which color it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Calm,
    Watch,
    Alarm,
}

impl Level {
    /// Foreground under 70%, amber from 70%, fault from 90%.
    pub(crate) fn of(percent: u64) -> Self {
        match percent {
            90.. => Self::Alarm,
            70.. => Self::Watch,
            _ => Self::Calm,
        }
    }

    pub(crate) fn color(self) -> Rgb {
        let palette = surface::palette();
        match self {
            Self::Calm => palette.foreground,
            Self::Watch => palette.accent,
            Self::Alarm => palette.fault,
        }
    }
}

/// A horizontal gauge in whole terminal cells.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gauge {
    ratio: f64,
    cells: u16,
    fill: Rgb,
}

impl Gauge {
    pub(crate) fn new(ratio: f64, cells: u16, fill: Rgb) -> Self {
        Self {
            ratio: if ratio.is_finite() {
                ratio.clamp(0.0, 1.0)
            } else {
                0.0
            },
            cells,
            fill,
        }
    }

    /// A gauge colored by how full it is.
    pub(crate) fn level(percent: u64, cells: u16) -> Self {
        Self::new(percent as f64 / 100.0, cells, Level::of(percent).color())
    }

    /// The status line form: a heavy rule over a light one.
    pub(crate) fn thin(self) -> Vec<Span<'static>> {
        let filled = (self.ratio * f64::from(self.cells)).round() as usize;
        let filled = filled.min(usize::from(self.cells));
        let track = usize::from(self.cells) - filled;
        if !surface::color_enabled() {
            return vec![Span::raw(format!(
                "{}{}",
                "━".repeat(filled),
                "─".repeat(track)
            ))];
        }
        vec![
            Span::styled("━".repeat(filled), Style::new().fg(surface::rgb(self.fill))),
            Span::styled("─".repeat(track), surface::dim()),
        ]
    }

    /// The panel form: full-height cells that move in eighths of a cell.
    pub(crate) fn bar(self) -> Vec<Span<'static>> {
        let eighths = (self.ratio * f64::from(self.cells) * 8.0).round() as usize;
        let eighths = eighths.min(usize::from(self.cells) * 8);
        let color = surface::color_enabled();
        let palette = surface::palette();
        let fill = Style::new()
            .fg(surface::rgb(self.fill))
            .bg(surface::rgb(self.fill));
        let track = Style::new().bg(surface::rgb(palette.line));
        let partial = Style::new()
            .fg(surface::rgb(self.fill))
            .bg(surface::rgb(palette.line));
        (0..usize::from(self.cells))
            .map(|cell| {
                let covered = eighths.saturating_sub(cell * 8).min(8);
                match (covered, color) {
                    (8, true) => Span::styled("█", fill),
                    (8, false) => Span::raw("█"),
                    (0, true) => Span::styled(" ", track),
                    (0, false) => Span::raw("░"),
                    (part, true) => Span::styled(LEFT_EIGHTHS[part - 1], partial),
                    (part, false) => Span::raw(LEFT_EIGHTHS[part - 1]),
                }
            })
            .collect()
    }
}

pub(crate) fn percent(used: u64, size: u64) -> Option<u64> {
    (size > 0).then(|| used.saturating_mul(100) / size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(spans: &[Span<'_>]) -> String {
        spans.iter().map(|span| span.content.as_ref()).collect()
    }

    #[test]
    fn levels_turn_amber_at_seventy_and_fault_at_ninety() {
        assert_eq!(Level::of(69), Level::Calm);
        assert_eq!(Level::of(70), Level::Watch);
        assert_eq!(Level::of(89), Level::Watch);
        assert_eq!(Level::of(90), Level::Alarm);
        assert_eq!(Level::of(140), Level::Alarm);
    }

    #[test]
    fn a_bar_fills_whole_cells_then_eighths_and_keeps_its_width() {
        let bar = Gauge::new(0.3125, 8, (1, 2, 3)).bar();
        assert_eq!(bar.len(), 8);
        assert_eq!(bar[0].content, "█");
        assert_eq!(bar[1].content, "█");
        assert_eq!(bar[2].content, "▌");
        assert_eq!(
            bar[3].content,
            if surface::color_enabled() { " " } else { "░" }
        );
        for ratio in [0.0, 0.01, 0.5, 0.999, 1.0, 7.0, f64::NAN] {
            assert_eq!(Gauge::new(ratio, 13, (1, 2, 3)).bar().len(), 13);
        }
    }

    #[test]
    fn a_thin_gauge_is_heavy_then_light() {
        let thin = Gauge::new(0.31, 20, (1, 2, 3)).thin();
        assert_eq!(text(&thin), format!("{}{}", "━".repeat(6), "─".repeat(14)));
        assert_eq!(percent(62_100, 200_000), Some(31));
        assert_eq!(percent(1, 0), None);
    }
}
