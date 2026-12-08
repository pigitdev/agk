use std::sync::OnceLock;

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    text::width::display_width,
    theme::{self, Theme},
};

/// Codex shades submitted prompts separately from the editable composer.
pub(crate) fn prompt_style(history: bool) -> Style {
    if !color_enabled() {
        return Style::default();
    }
    let (_, background) = terminal_colors();
    // Codex's editable and submitted prompt background blends.
    let (foreground, alpha) = match (light_background(), history) {
        (true, true) => ((0, 0, 0), 0.02),
        (true, false) => ((0, 0, 0), 0.04),
        (false, true) => ((255, 255, 255), 0.16),
        (false, false) => ((255, 255, 255), 0.12),
    };
    let (r, g, b) = blend(foreground, background, alpha);
    Style::default().bg(Color::Rgb(r, g, b))
}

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
    if color_enabled() {
        Style::new().fg(rgb(resolved_theme().palette().muted))
    } else {
        Style::new().add_modifier(Modifier::DIM)
    }
}

pub(crate) fn accent() -> Style {
    palette_ink(resolved_theme().palette().accent).add_modifier(Modifier::BOLD)
}

pub(crate) fn secondary() -> Style {
    palette_ink(resolved_theme().palette().secondary)
}

pub(crate) fn usage() -> Style {
    palette_ink(resolved_theme().palette().usage)
}

pub(crate) fn status_line() -> Style {
    let palette = resolved_theme().palette();
    if color_enabled() {
        Style::new()
            .fg(rgb(palette.foreground))
            .bg(rgb(palette.status_background))
    } else {
        Style::default()
    }
}

fn palette_ink(color: Rgb) -> Style {
    if color_enabled() {
        Style::new().fg(rgb(color))
    } else {
        Style::default()
    }
}

fn rgb((red, green, blue): Rgb) -> Color {
    Color::Rgb(red, green, blue)
}

pub(crate) fn color_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()))
}

pub(crate) fn light_background() -> bool {
    resolved_theme().light()
}

pub(crate) fn resolved_theme() -> Theme {
    static LIGHT: OnceLock<bool> = OnceLock::new();
    theme::active().resolved(*LIGHT.get_or_init(|| {
        std::env::var("COLORFGBG")
            .is_ok_and(|value| matches!(value.rsplit(';').next(), Some("7" | "15")))
    }))
}

pub(crate) fn terminal_colors() -> (Rgb, Rgb) {
    let palette = resolved_theme().palette();
    (palette.foreground, palette.background)
}

pub(crate) fn screen_style() -> Style {
    if !color_enabled() || theme::active() == Theme::Auto {
        return Style::default();
    }
    let (foreground, background) = terminal_colors();
    Style::new().fg(rgb(foreground)).bg(rgb(background))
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

pub(crate) fn activity_hover() -> Style {
    if !color_enabled() {
        return Style::new().add_modifier(Modifier::UNDERLINED);
    }
    let (foreground, background) = terminal_colors();
    let (r, g, b) = blend(foreground, background, 0.16);
    Style::new().bg(Color::Rgb(r, g, b))
}

pub(crate) fn raised() -> Style {
    if !color_enabled() {
        return Style::default();
    }
    let (foreground, background) = terminal_colors();
    let (r, g, b) = blend(foreground, background, 0.09);
    Style::new().bg(Color::Rgb(r, g, b))
}

pub(crate) fn warning() -> Style {
    ink(Color::Rgb(130, 77, 9), Color::Rgb(241, 196, 122)).add_modifier(Modifier::BOLD)
}

pub(crate) fn diff_line(line: &str) -> Style {
    match line.as_bytes().first() {
        Some(b'+') => ink(Color::Green, Color::LightGreen),
        Some(b'-') => ink(Color::Red, Color::LightRed),
        _ => Style::default(),
    }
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
