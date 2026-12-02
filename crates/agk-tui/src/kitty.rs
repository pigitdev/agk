use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::surface;

// AgenKitty's canonical loaf pose, converted directly from its 16 × 14 SVG pixel grid.
const LOAF: &str = include_str!("../assets/kitty.txt");

pub(crate) fn render(frame: &mut Frame<'_>, area: Rect) {
    let full = area.height >= 16 && area.width >= 32;
    let rows: Vec<_> = LOAF.lines().collect();
    let (width, height) = if full { (32, 14) } else { (16, 7) };
    if area.width < width || area.height < height + 1 {
        return;
    }
    let light = surface::light_background();
    let color = surface::color_enabled();
    let lines: Vec<_> = (0..height)
        .map(|y| {
            let spans: Vec<_> = (0..usize::from(width))
                .map(|x| {
                    let pixel = if full {
                        pixel(&rows, x / 2, usize::from(y))
                    } else {
                        let first = pixel(&rows, x, usize::from(y) * 2);
                        let second = pixel(&rows, x, usize::from(y) * 2 + 1);
                        match (first, second) {
                            (mark @ (b'o' | b'@'), _) | (_, mark @ (b'o' | b'@')) => mark,
                            (b' ', other) => other,
                            (other, _) => other,
                        }
                    };
                    let style = if color {
                        style(pixel, light)
                    } else {
                        Style::default()
                    };
                    Span::styled(char::from(pixel).to_string(), style)
                })
                .collect();
            Line::from(spans)
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines),
        surface::centered(area, width, height),
    );
}

fn pixel(rows: &[&str], x: usize, y: usize) -> u8 {
    rows.get(y)
        .and_then(|row| row.as_bytes().get(x))
        .copied()
        .unwrap_or(b' ')
}

fn style(pixel: u8, light: bool) -> Style {
    match pixel {
        b'#' => Style::new().fg(Color::Rgb(201, 138, 20)),
        b'+' => Style::new().fg(if light {
            Color::Rgb(143, 95, 16)
        } else {
            Color::Rgb(233, 192, 105)
        }),
        b'o' => Style::new().fg(Color::Rgb(20, 163, 90)),
        b'@' => Style::new().fg(Color::Rgb(38, 38, 46)),
        b':' => Style::new().fg(Color::Rgb(143, 95, 16)),
        _ => Style::default(),
    }
}
