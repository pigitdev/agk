use ratatui::{
    style::{Color, Style},
    text::Span,
};

use crate::surface;

// The AGK mark: a 10 × 9 pixel cat with two ears and two eyes cut out of a
// solid head. Each terminal cell draws two pixels stacked in half blocks, so
// the pixels stay square. A blank row above the ears puts each eye in a cell
// of its own.
const PIXELS: [&str; 9] = [
    "##      ##",
    "##      ##",
    "##########",
    "##########",
    "##########",
    "## #### ##",
    "## #### ##",
    "##########",
    "##########",
];
pub(crate) const WIDTH: u16 = 10;
pub(crate) const HEIGHT: u16 = PIXELS.len().div_ceil(2) as u16;

/// The mark's yellow, `#EAB308`.
const YELLOW: Color = Color::Rgb(234, 179, 8);

pub(crate) fn head() -> [Vec<Span<'static>>; HEIGHT as usize] {
    // The yellow hardly shows on a light background, where the theme's own
    // amber stands in for it.
    let style = if !surface::color_enabled() {
        Style::new()
    } else if surface::light_background() {
        surface::accent_plain()
    } else {
        Style::new().fg(YELLOW)
    };
    render(style)
}

fn render(style: Style) -> [Vec<Span<'static>>; HEIGHT as usize] {
    // Row -1 is the blank row above the ears.
    let filled = |row: isize, column: usize| {
        usize::try_from(row)
            .ok()
            .and_then(|row| PIXELS.get(row))
            .is_some_and(|line| line.as_bytes()[column] == b'#')
    };
    std::array::from_fn(|cell_row| {
        let upper = 2 * cell_row as isize - 1;
        let text: String = (0..usize::from(WIDTH))
            .map(
                |column| match (filled(upper, column), filled(upper + 1, column)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                },
            )
            .collect();
        vec![Span::styled(text, style)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rows: &[Vec<Span<'static>>]) -> Vec<String> {
        rows.iter()
            .map(|row| row.iter().map(|span| span.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn the_mark_is_the_ten_by_nine_grid_in_half_blocks() {
        let rows = render(Style::new().fg(YELLOW));
        assert_eq!(
            text(&rows),
            [
                "▄▄      ▄▄",
                "██▄▄▄▄▄▄██",
                "██████████",
                "██ ████ ██",
                "██████████",
            ]
        );
        assert!(
            rows.iter()
                .flatten()
                .all(|span| span.style.fg == Some(YELLOW) && span.style.bg.is_none())
        );
    }

    #[test]
    fn the_mark_keeps_its_shape_without_color() {
        let rows = render(Style::new());
        assert_eq!(text(&rows)[3], "██ ████ ██");
        assert!(rows.iter().flatten().all(|span| span.style.fg.is_none()));
    }
}
