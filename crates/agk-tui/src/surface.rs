use std::sync::OnceLock;

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::upstream::width::display_width;

pub(crate) fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

pub(crate) fn quiet() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

pub(crate) fn accent() -> Style {
    accent_ink().add_modifier(Modifier::BOLD)
}

fn accent_ink() -> Style {
    ink(Color::Rgb(36, 91, 157), Color::Rgb(132, 177, 247))
}

pub(crate) fn color_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()))
}

pub(crate) fn light_background() -> bool {
    static LIGHT: OnceLock<bool> = OnceLock::new();
    *LIGHT.get_or_init(|| {
        std::env::var("COLORFGBG")
            .is_ok_and(|value| matches!(value.rsplit(';').next(), Some("7" | "15")))
    })
}

pub(crate) fn terminal_colors() -> (Rgb, Rgb) {
    if light_background() {
        ((30, 33, 38), (245, 246, 248))
    } else {
        ((220, 225, 235), (17, 20, 28))
    }
}

pub(crate) fn ink(light: Color, dark: Color) -> Style {
    if !color_enabled() {
        Style::default()
    } else {
        Style::new().fg(if light_background() { light } else { dark })
    }
}

pub(crate) fn selected() -> Style {
    Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

pub(crate) fn fit(text: &str, cells: usize) -> String {
    if display_width(text) <= cells {
        return text.to_owned();
    }
    if cells == 0 {
        return String::new();
    }
    let mut width = 0;
    let mut result = String::new();
    for glyph in text.graphemes(true) {
        width += display_width(glyph);
        if width >= cells {
            break;
        }
        result.push_str(glyph);
    }
    result.push('…');
    result
}

// Codex's color.rs blend, shared by surface shading and the shimmer.
pub(crate) type Rgb = (u8, u8, u8);

pub(crate) fn blend(fg: Rgb, bg: Rgb, alpha: f32) -> Rgb {
    let r = (f32::from(fg.0) * alpha + f32::from(bg.0) * (1.0 - alpha)) as u8;
    let g = (f32::from(fg.1) * alpha + f32::from(bg.1) * (1.0 - alpha)) as u8;
    let b = (f32::from(fg.2) * alpha + f32::from(bg.2) * (1.0 - alpha)) as u8;
    (r, g, b)
}
