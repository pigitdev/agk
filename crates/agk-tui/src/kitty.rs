use ratatui::{
    style::{Color, Style},
    text::Span,
};

use crate::surface;

// Sample the silhouette, eyes, nose, and collar from AgenKitty's 16 × 14 loaf.
const LOAF: &str = include_str!("../assets/kitty.txt");
const COLUMNS: [usize; 10] = [2, 3, 4, 5, 7, 8, 10, 11, 12, 14];
const ROWS: [(usize, usize); 3] = [(0, 3), (4, 6), (9, 12)];
pub(crate) const WIDTH: u16 = COLUMNS.len() as u16;

pub(crate) fn mark() -> [Vec<Span<'static>>; 3] {
    let pixels: Vec<_> = LOAF.lines().map(str::as_bytes).collect();
    let color = surface::color_enabled();
    ROWS.map(|(top, bottom)| {
        COLUMNS
            .iter()
            .map(|&column| {
                let upper = pixels[top].get(column).copied().unwrap_or(b' ');
                let lower = pixels[bottom].get(column).copied().unwrap_or(b' ');
                let (glyph, style) = if color {
                    match (pixel_color(upper), pixel_color(lower)) {
                        (Some(upper), Some(lower)) => ("▀", Style::new().fg(upper).bg(lower)),
                        (Some(upper), None) => ("▀", Style::new().fg(upper)),
                        (None, Some(lower)) => ("▄", Style::new().fg(lower)),
                        (None, None) => (" ", Style::default()),
                    }
                } else {
                    let glyph = match (upper, lower) {
                        (b' ', b' ') => " ",
                        (b' ', _) => "▄",
                        (_, b' ') => "▀",
                        (b'o', _) => "▄",
                        (_, b'@') => "▀",
                        _ => "█",
                    };
                    (glyph, Style::default())
                };
                Span::styled(glyph, style)
            })
            .collect()
    })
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
