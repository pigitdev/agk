use ratatui::{style::Style, text::Span};

use super::gauge::LEFT_EIGHTHS;
use crate::surface::{self, Rgb};

/// One bar split into colored parts, such as where a session's tokens went.
pub(crate) fn stacked(parts: &[(u64, Rgb)], cells: u16) -> Vec<Span<'static>> {
    let total: u64 = parts.iter().map(|(value, _)| value).sum();
    let width = usize::from(cells);
    if total == 0 || width == 0 {
        return track(width);
    }
    let eighths = share(parts.iter().map(|(value, _)| *value), total, width * 8);
    // The color under each eighth of the bar.
    let colors: Vec<Rgb> = parts
        .iter()
        .zip(&eighths)
        .flat_map(|((_, color), count)| std::iter::repeat_n(*color, *count))
        .collect();
    let color = surface::color_enabled();
    (0..width)
        .map(|cell| {
            let slice = &colors[cell * 8..cell * 8 + 8];
            let left = slice[0];
            let run = slice.iter().take_while(|ink| **ink == left).count();
            if !color {
                return Span::raw(if run >= 4 { "█" } else { "▌" });
            }
            if run == 8 {
                let ink = surface::rgb(left);
                return Span::styled("█", Style::new().fg(ink).bg(ink));
            }
            Span::styled(
                LEFT_EIGHTHS[run - 1],
                Style::new()
                    .fg(surface::rgb(left))
                    .bg(surface::rgb(slice[run])),
            )
        })
        .collect()
}

fn track(width: usize) -> Vec<Span<'static>> {
    if surface::color_enabled() {
        vec![Span::styled(
            " ".repeat(width),
            Style::new().bg(surface::rgb(surface::palette().line)),
        )]
    } else {
        vec![Span::raw("░".repeat(width))]
    }
}

/// Split `units` in proportion to `values`, by largest remainder, so the parts
/// always add up to the whole and no part with a value rounds away entirely
/// unless there is no room.
pub(crate) fn share(values: impl Iterator<Item = u64>, total: u64, units: usize) -> Vec<usize> {
    let values: Vec<u64> = values.collect();
    let exact: Vec<f64> = values
        .iter()
        .map(|value| *value as f64 / total as f64 * units as f64)
        .collect();
    let mut counts: Vec<usize> = exact.iter().map(|value| value.floor() as usize).collect();
    let mut left = units.saturating_sub(counts.iter().sum());
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|a, b| {
        let remainder = |index: usize| exact[index] - exact[index].floor();
        remainder(*b).total_cmp(&remainder(*a))
    });
    for index in order {
        if left == 0 {
            break;
        }
        if values[index] > 0 {
            counts[index] += 1;
            left -= 1;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_always_fill_the_bar_exactly() {
        let parts = [
            (48_214, (1, 1, 1)),
            (61_032, (2, 2, 2)),
            (6_310, (3, 3, 3)),
            (11_402, (4, 4, 4)),
        ];
        for cells in [1, 7, 40, 72] {
            assert_eq!(stacked(&parts, cells).len(), usize::from(cells));
        }
        assert_eq!(share([1, 1, 1].into_iter(), 3, 8).iter().sum::<usize>(), 8);
        assert_eq!(share([0, 5].into_iter(), 5, 8), vec![0, 8]);
    }

    #[test]
    fn a_boundary_inside_a_cell_uses_an_eighth_block() {
        if !surface::color_enabled() {
            return;
        }
        // Three eighths of two cells is six eighths of the first cell.
        let bar = stacked(&[(3, (9, 9, 9)), (5, (7, 7, 7))], 2);
        assert_eq!(bar[0].content, "▊");
        assert_eq!(bar[0].style.fg, Some(surface::rgb((9, 9, 9))));
        assert_eq!(bar[0].style.bg, Some(surface::rgb((7, 7, 7))));
        assert_eq!(bar[1].content, "█");
    }

    #[test]
    fn an_empty_bar_is_a_track() {
        let bar = stacked(&[(0, (1, 1, 1))], 5);
        assert_eq!(bar.iter().map(Span::width).sum::<usize>(), 5);
    }
}
