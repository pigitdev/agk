use std::sync::OnceLock;

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    text::width::display_width,
    theme::{self, Palette, Theme},
};

/// Submitted prompts and the editable composer sit on the raised surface.
pub(crate) fn prompt_style(_history: bool) -> Style {
    background(palette().raised)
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
        Style::new().fg(rgb(palette().muted))
    } else {
        Style::new().add_modifier(Modifier::DIM)
    }
}

/// Amber: the user's cursor, prompts, and anything waiting on the user.
pub(crate) fn accent() -> Style {
    palette_ink(palette().accent).add_modifier(Modifier::BOLD)
}

pub(crate) fn accent_plain() -> Style {
    palette_ink(palette().accent)
}

/// Paths, links, and other places the user can go.
pub(crate) fn secondary() -> Style {
    palette_ink(palette().beam)
}

pub(crate) fn foreground() -> Style {
    palette_ink(palette().foreground)
}

pub(crate) fn ok() -> Style {
    palette_ink(palette().ok)
}

pub(crate) fn fault() -> Style {
    palette_ink(palette().fault)
}

/// Rules, tracks, and empty pips.
pub(crate) fn line() -> Style {
    palette_ink(palette().line)
}

/// Between the foreground and muted text, for a note on a selected row.
pub(crate) fn soft() -> Style {
    let palette = palette();
    let mix = |fore: u8, muted: u8| ((u16::from(fore) * 2 + u16::from(muted)) / 3) as u8;
    let (fore, muted) = (palette.foreground, palette.muted);
    palette_ink((
        mix(fore.0, muted.0),
        mix(fore.1, muted.1),
        mix(fore.2, muted.2),
    ))
}

pub(crate) fn dim() -> Style {
    if color_enabled() {
        Style::new().fg(rgb(palette().dim))
    } else {
        Style::new().add_modifier(Modifier::DIM)
    }
}

pub(crate) fn status_line() -> Style {
    if color_enabled() {
        let palette = palette();
        Style::new()
            .fg(rgb(palette.foreground))
            .bg(rgb(palette.background))
    } else {
        Style::default()
    }
}

/// A lamp: bold text on its own tint, such as the permission mode.
pub(crate) fn lamp(tone: Tone) -> Style {
    let palette = palette();
    if !color_enabled() {
        return Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    }
    let (ink, tint) = match tone {
        Tone::Ok => (palette.ok, palette.ok_background),
        Tone::Accent => (palette.accent, palette.accent_background),
        Tone::Beam => (palette.beam, blend(palette.beam, palette.background, 0.18)),
        Tone::Muted => (palette.foreground, palette.line),
        Tone::Fault => (palette.fault, palette.fault_background),
    };
    Style::new()
        .fg(rgb(ink))
        .bg(rgb(tint))
        .add_modifier(Modifier::BOLD)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Ok,
    Accent,
    Beam,
    Muted,
    Fault,
}

pub(crate) fn palette() -> Palette {
    resolved_theme().palette()
}

fn palette_ink(color: Rgb) -> Style {
    if color_enabled() {
        Style::new().fg(rgb(color))
    } else {
        Style::default()
    }
}

fn background(color: Rgb) -> Style {
    if color_enabled() {
        Style::new().bg(rgb(color))
    } else {
        Style::default()
    }
}

pub(crate) fn rgb((red, green, blue): Rgb) -> Color {
    Color::Rgb(red, green, blue)
}

pub(crate) fn color_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()))
}

static REDUCED_MOTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep spinners still and titles unlit from now on.
pub fn reduce_motion() {
    REDUCED_MOTION.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether to draw without motion: asked for, or with `NO_COLOR`.
pub(crate) fn motion_reduced() -> bool {
    !color_enabled() || REDUCED_MOTION.load(std::sync::atomic::Ordering::Relaxed)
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
    let palette = palette();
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

/// The selected row: an amber tint, with the text kept in the foreground.
pub(crate) fn selected() -> Style {
    if !color_enabled() {
        return Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    }
    let palette = palette();
    Style::new()
        .fg(rgb(palette.foreground))
        .bg(rgb(palette.accent_background))
        .add_modifier(Modifier::BOLD)
}

/// A chosen chip in the attachment tray: the tone's ink as a fill, with the
/// text in the terminal background so it reads against it.
pub(crate) fn chip(tone: Tone) -> Style {
    let palette = palette();
    if !color_enabled() {
        return Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD);
    }
    let fill = match tone {
        Tone::Ok => palette.ok,
        Tone::Accent => palette.accent,
        Tone::Beam => palette.beam,
        Tone::Muted => palette.line,
        Tone::Fault => palette.fault_background,
    };
    let ink = match tone {
        Tone::Fault => palette.fault,
        _ => palette.background,
    };
    Style::new()
        .fg(rgb(ink))
        .bg(rgb(fill))
        .add_modifier(Modifier::BOLD)
}

pub(crate) fn activity_hover() -> Style {
    if !color_enabled() {
        return Style::new().add_modifier(Modifier::UNDERLINED);
    }
    background(palette().line)
}

pub(crate) fn raised() -> Style {
    background(palette().raised)
}

/// Something needs the user: amber, bold.
pub(crate) fn warning() -> Style {
    accent()
}

pub(crate) fn diff_line(line: &str) -> Style {
    match line.as_bytes().first() {
        Some(b'+') => ok(),
        Some(b'-') => fault(),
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

/// Keep the end of `text`, such as the deepest folders of a path.
pub(crate) fn fit_start(text: &str, cells: usize) -> String {
    if display_width(text) <= cells {
        return text.to_owned();
    }
    if cells == 0 {
        return String::new();
    }
    let mut width = 1;
    let mut kept = Vec::new();
    for glyph in text.graphemes(true).rev() {
        width += display_width(glyph);
        if width > cells {
            break;
        }
        kept.push(glyph);
    }
    kept.push("…");
    kept.into_iter().rev().collect()
}

// Codex's color.rs blend, shared by surface shading and the shimmer.
pub(crate) type Rgb = (u8, u8, u8);

pub(crate) fn blend(fg: Rgb, bg: Rgb, alpha: f32) -> Rgb {
    let r = (f32::from(fg.0) * alpha + f32::from(bg.0) * (1.0 - alpha)) as u8;
    let g = (f32::from(fg.1) * alpha + f32::from(bg.1) * (1.0 - alpha)) as u8;
    let b = (f32::from(fg.2) * alpha + f32::from(bg.2) * (1.0 - alpha)) as u8;
    (r, g, b)
}
