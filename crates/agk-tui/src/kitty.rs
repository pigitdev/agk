use ratatui::{
    style::{Color, Style},
    text::Span,
};

use crate::surface;

// Render Agenkitty's full 16 × 14 loaf as 7 half-block rows (trimmed to columns 2..16).
const LOAF: &str = include_str!("../assets/kitty.txt");
const COLUMN_START: usize = 2;
const COLUMN_END: usize = 16;
pub(crate) const WIDTH: u16 = (COLUMN_END - COLUMN_START) as u16;
pub(crate) const HEIGHT: u16 = 7;

pub(crate) fn mark() -> [Vec<Span<'static>>; HEIGHT as usize] {
    render(surface::color_enabled())
}

fn render(color: bool) -> [Vec<Span<'static>>; HEIGHT as usize] {
    let pixels: Vec<_> = LOAF.lines().map(str::as_bytes).collect();
    std::array::from_fn(|row| {
        let top = row * 2;
        let bottom = top + 1;
        (COLUMN_START..COLUMN_END)
            .map(|column| {
                let upper = pixels
                    .get(top)
                    .and_then(|line| line.get(column))
                    .copied()
                    .unwrap_or(b' ');
                let lower = pixels
                    .get(bottom)
                    .and_then(|line| line.get(column))
                    .copied()
                    .unwrap_or(b' ');
                let (glyph, style) = cell(upper, lower, color);
                Span::styled(glyph, style)
            })
            .collect()
    })
}

fn cell(upper: u8, lower: u8, color: bool) -> (&'static str, Style) {
    if color {
        match (pixel_color(upper), pixel_color(lower)) {
            (Some(upper), Some(lower)) if upper == lower => ("█", Style::new().fg(upper).bg(lower)),
            (Some(upper), Some(lower)) => ("▀", Style::new().fg(upper).bg(lower)),
            (Some(upper), None) => ("▀", Style::new().fg(upper)),
            (None, Some(lower)) => ("▄", Style::new().fg(lower)),
            (None, None) => (" ", Style::default()),
        }
    } else {
        let glyph = match (upper, lower) {
            (b' ', b' ') | (b'o', b'o') | (b'@', b'@') => " ",
            (b' ' | b'o' | b'@', _) => "▄",
            (_, b' ' | b'o' | b'@') => "▀",
            (b'+', b'+') => "▒",
            _ => "█",
        };
        (glyph, Style::default())
    }
}

fn pixel_color(pixel: u8) -> Option<Color> {
    match pixel {
        b'#' => Some(Color::Rgb(201, 138, 20)),
        b'+' | b':' => Some(Color::Rgb(233, 192, 105)),
        b'o' => Some(Color::Rgb(20, 163, 90)),
        b'@' => Some(Color::Rgb(38, 38, 46)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loaf_renders_every_row_and_column_without_clipping_ears_collar_tail_or_paws() {
        let rows = render(true);
        assert_eq!(rows.len(), usize::from(HEIGHT));
        assert!(rows.iter().all(|row| row.len() == usize::from(WIDTH)));

        // Symmetric ears (outer orange + inner cream) on row 0.
        assert_eq!(rows[0][1].style.fg, pixel_color(b'#'));
        assert_eq!(rows[0][2].content, "▄");
        assert_eq!(rows[0][2].style.fg, pixel_color(b'+'));
        assert_eq!(rows[0][9].content, "▄");
        assert_eq!(rows[0][9].style.fg, pixel_color(b'+'));
        assert_eq!(rows[0][10].style.fg, pixel_color(b'#'));

        // Symmetric green eyes on row 2.
        assert_eq!(rows[2][3].style.fg, pixel_color(b'o'));
        assert_eq!(rows[2][8].style.fg, pixel_color(b'o'));

        // Centered dark nose on row 3.
        assert_eq!(rows[3][5].style.fg, pixel_color(b'@'));
        assert_eq!(rows[3][6].style.fg, pixel_color(b'@'));

        // Green collar across the neck and cream tail tip on row 4.
        for pixel in &rows[4][1..=10] {
            assert_eq!(pixel.style.fg, pixel_color(b'o'));
            assert_eq!(pixel.style.bg, pixel_color(b'#'));
        }
        assert_eq!(rows[4][13].content, "▄");
        assert_eq!(rows[4][13].style.fg, pixel_color(b':'));

        // Cream belly and curved orange tail on row 5.
        for pixel in &rows[5][2..=9] {
            assert_eq!(pixel.style.fg, pixel_color(b'+'));
        }
        assert_eq!(rows[5][12].content, "▄");
        assert_eq!(rows[5][12].style.fg, pixel_color(b'#'));
        assert_eq!(rows[5][13].content, "▀");
        assert_eq!(rows[5][13].style.fg, pixel_color(b'#'));

        // Symmetric paws on row 6.
        for col in [1, 2, 3, 8, 9, 10] {
            assert_eq!(rows[6][col].content, "█");
        }
        for col in [4, 5, 6, 7] {
            assert_eq!(rows[6][col].content, "▀");
        }
    }

    #[test]
    fn monochrome_loaf_keeps_eyes_nose_collar_belly_and_tail_distinct() {
        let rows: Vec<String> = render(false)
            .into_iter()
            .map(|row| row.into_iter().map(|span| span.content).collect())
            .collect();
        assert_eq!(rows[0], " █▄      ▄█   ");
        assert_eq!(rows[2], "███ ████ ███  ");
        assert_eq!(rows[3], "█████▄▄█████  ");
        assert_eq!(rows[4], "▄▄▄▄▄▄▄▄▄▄▄▄ ▄");
        assert_eq!(rows[5], "██▒▒▒▒▒▒▒▒██▄▀");
        assert_eq!(rows[6], "▀███▀▀▀▀███▀▀ ");
    }
}
