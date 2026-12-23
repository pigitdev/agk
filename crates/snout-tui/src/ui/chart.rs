use ratatui::{
    style::Style,
    text::{Line, Span},
};

use crate::surface::{self, Rgb};
use crate::text::width::display_width;

/// Lower eighth blocks, from one eighth to seven eighths of a cell.
const LOWER_EIGHTHS: [&str; 7] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇"];

/// One column of a chart: stacked parts from the bottom up.
pub(crate) struct Column {
    pub parts: Vec<(f64, Rgb)>,
    pub label: String,
    pub strong: bool,
}

impl Column {
    fn total(&self) -> f64 {
        self.parts.iter().map(|(value, _)| value.max(0.0)).sum()
    }
}

/// Vertical bars that move in eighths of a row, with a label under each and
/// an optional caption over the tallest.
pub(crate) struct Columns {
    pub columns: Vec<Column>,
    pub rows: u16,
    pub width: u16,
    pub gap: u16,
    pub peak: Option<String>,
}

impl Columns {
    pub(crate) fn lines(&self) -> Vec<Line<'static>> {
        let rows = usize::from(self.rows);
        let width = usize::from(self.width);
        let gap = " ".repeat(usize::from(self.gap));
        let max = self
            .columns
            .iter()
            .map(Column::total)
            .fold(0.0_f64, f64::max);
        let tallest = self
            .columns
            .iter()
            .position(|column| column.total() == max && max > 0.0);
        // Leave the top row for the caption when there is one.
        let bar_rows = rows.saturating_sub(usize::from(self.peak.is_some()));
        let units = (bar_rows * 8) as f64;
        let heights: Vec<Vec<(usize, Rgb)>> = self
            .columns
            .iter()
            .map(|column| {
                let mut used = 0;
                column
                    .parts
                    .iter()
                    .map(|(value, color)| {
                        let top = if max > 0.0 {
                            ((used as f64 / units * max + value.max(0.0)) / max * units).round()
                                as usize
                        } else {
                            0
                        };
                        let height = top.saturating_sub(used).min(bar_rows * 8 - used);
                        used += height;
                        (height, *color)
                    })
                    .collect()
            })
            .collect();
        let mut lines: Vec<Line<'static>> = (0..rows)
            .map(|row| {
                let from_bottom = rows - 1 - row;
                let mut spans = Vec::new();
                for (index, parts) in heights.iter().enumerate() {
                    if index > 0 {
                        spans.push(Span::raw(gap.clone()));
                    }
                    spans.push(cell(parts, from_bottom, width));
                }
                Line::from(spans)
            })
            .collect();
        if let (Some(caption), Some(index)) = (&self.peak, tallest) {
            let top: usize = heights[index].iter().map(|(height, _)| height).sum();
            let row = rows.saturating_sub(1 + top.div_ceil(8));
            let column_start = index * (width + usize::from(self.gap));
            let caption_width = display_width(caption);
            let start = (column_start + width / 2).saturating_sub(caption_width / 2);
            if let Some(line) = lines.get_mut(row) {
                *line = overlay(line, start, caption, surface::foreground());
            }
        }
        let labels = self
            .columns
            .iter()
            .enumerate()
            .flat_map(|(index, column)| {
                let label = surface::fit(&column.label, width);
                let pad = width.saturating_sub(display_width(&label));
                let style = if column.strong {
                    surface::foreground()
                } else {
                    surface::quiet()
                };
                let mut spans = Vec::new();
                if index > 0 {
                    spans.push(Span::raw(gap.clone()));
                }
                spans.push(Span::raw(" ".repeat(pad / 2)));
                spans.push(Span::styled(label, style));
                spans.push(Span::raw(" ".repeat(pad - pad / 2)));
                spans
            })
            .collect::<Vec<_>>();
        lines.push(Line::from(labels));
        lines
    }
}

/// The cell of one column at a row counted from the bottom.
fn cell(parts: &[(usize, Rgb)], row: usize, width: usize) -> Span<'static> {
    let floor = row * 8;
    let mut start = 0;
    let mut below = None;
    let mut above = None;
    for (height, color) in parts {
        let end = start + height;
        if *height > 0 && start <= floor && floor < end {
            below = Some((end.min(floor + 8) - floor, *color));
        } else if *height > 0 && floor < start && start < floor + 8 {
            above.get_or_insert(*color);
        }
        start = end;
    }
    let Some((covered, color)) = below else {
        return Span::raw(" ".repeat(width));
    };
    if !surface::color_enabled() {
        let glyph = if covered == 8 {
            "█"
        } else {
            LOWER_EIGHTHS[covered - 1]
        };
        return Span::raw(glyph.repeat(width));
    }
    let ink = surface::rgb(color);
    if covered == 8 {
        return Span::styled("█".repeat(width), Style::new().fg(ink).bg(ink));
    }
    let mut style = Style::new().fg(ink);
    if let Some(above) = above {
        style = style.bg(surface::rgb(above));
    }
    Span::styled(LOWER_EIGHTHS[covered - 1].repeat(width), style)
}

/// Write `text` over a line of single-width cells starting at `start`.
fn overlay(line: &Line<'static>, start: usize, text: &str, style: Style) -> Line<'static> {
    let mut cells: Vec<Span<'static>> = Vec::new();
    for span in &line.spans {
        for glyph in span.content.chars() {
            cells.push(Span::styled(glyph.to_string(), span.style));
        }
    }
    for (offset, glyph) in text.chars().enumerate() {
        if let Some(cell) = cells.get_mut(start + offset) {
            *cell = Span::styled(glyph.to_string(), style);
        }
    }
    Line::from(cells)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn columns_keep_their_width_and_label_every_day() {
        let chart = Columns {
            columns: [0.21, 0.94, 1.21, 0.0]
                .into_iter()
                .zip(["Sun", "Mon", "Tue", "today"])
                .map(|(value, label)| Column {
                    parts: vec![(value, (1, 2, 3))],
                    label: label.to_owned(),
                    strong: label == "today",
                })
                .collect(),
            rows: 6,
            width: 5,
            gap: 3,
            peak: Some("$1.21".to_owned()),
        };
        let lines = chart.lines();
        assert_eq!(lines.len(), 7);
        for line in &lines {
            assert_eq!(line.width(), 4 * 5 + 3 * 3);
        }
        assert_eq!(text(&lines[6]), " Sun     Mon     Tue    today");
        // The tallest column reaches the row under its caption.
        assert!(text(&lines[0]).contains("$1.21"));
        assert!(text(&lines[1]).contains("█████"));
        // 0.21 of 1.21 over five rows of eighths is seven eighths.
        assert!(text(&lines[5]).starts_with("▇▇▇▇▇"));
        assert!(text(&lines[4]).starts_with("     "));
    }

    #[test]
    fn stacked_parts_meet_inside_a_cell() {
        let chart = Columns {
            columns: vec![Column {
                parts: vec![(0.5, (1, 1, 1)), (0.5, (2, 2, 2))],
                label: String::new(),
                strong: false,
            }],
            rows: 1,
            width: 1,
            gap: 0,
            peak: None,
        };
        let lines = chart.lines();
        assert_eq!(text(&lines[0]), "▄");
        if surface::color_enabled() {
            assert_eq!(lines[0].spans[0].style.fg, Some(surface::rgb((1, 1, 1))));
            assert_eq!(lines[0].spans[0].style.bg, Some(surface::rgb((2, 2, 2))));
        }
    }
}
