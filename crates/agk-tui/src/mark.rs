use ratatui::{
    style::{Color, Style},
    text::Span,
};

use crate::surface;

// The Snout mark: a 14 × 8 pixel snout with two nostrils cut out. Each terminal
// cell draws two pixels stacked in half blocks, so the pixels stay square. Half
// a blank row above and below centers the mark on the text beside it.
const PIXELS: [&str; 8] = [
    "    ######    ",
    "  ##########  ",
    " ###  ##  ### ",
    "####  ##  ####",
    "###  ####  ###",
    "###  ####  ###",
    "##############",
    " ############ ",
];
pub(crate) const WIDTH: u16 = 14;
pub(crate) const HEIGHT: u16 = (PIXELS.len() as u16 + 2) / 2;

/// The mark's color on a dark background, `#798AFF`.
const IRIS: Color = Color::Rgb(121, 138, 255);
/// The same blue, deep enough for a light background, `#2420CA`.
const ULTRAMARINE: Color = Color::Rgb(36, 32, 202);

pub(crate) fn rows() -> [Vec<Span<'static>>; HEIGHT as usize] {
    render(if !surface::color_enabled() {
        Style::new()
    } else if surface::light_background() {
        Style::new().fg(ULTRAMARINE)
    } else {
        Style::new().fg(IRIS)
    })
}

fn render(style: Style) -> [Vec<Span<'static>>; HEIGHT as usize] {
    // Rows -1 and 8 are the blank halves above and below.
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
    fn the_mark_is_the_fourteen_by_eight_grid_in_half_blocks() {
        let rows = render(Style::new().fg(IRIS));
        assert_eq!(
            text(&rows),
            [
                "    ▄▄▄▄▄▄    ",
                " ▄██▀▀██▀▀██▄ ",
                "███▀ ▄██▄ ▀███",
                "███▄▄████▄▄███",
                " ▀▀▀▀▀▀▀▀▀▀▀▀ ",
            ]
        );
        assert!(
            rows.iter()
                .flatten()
                .all(|span| span.style.fg == Some(IRIS) && span.style.bg.is_none())
        );
        assert!(
            text(&rows)
                .iter()
                .all(|row| row.chars().count() == usize::from(WIDTH))
        );
    }

    #[test]
    fn the_mark_keeps_its_shape_without_color() {
        let rows = render(Style::new());
        assert_eq!(text(&rows)[3], "███▄▄████▄▄███");
        assert!(rows.iter().flatten().all(|span| span.style.fg.is_none()));
    }
}
