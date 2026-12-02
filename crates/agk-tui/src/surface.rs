use std::sync::OnceLock;

use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::upstream::width::display_width;

pub(crate) fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width.saturating_sub(2));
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
    static COLOR: OnceLock<Color> = OnceLock::new();
    let color = COLOR.get_or_init(|| {
        if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
            return Color::Reset;
        }
        let light = std::env::var("COLORFGBG")
            .is_ok_and(|value| matches!(value.rsplit(';').next(), Some("7" | "15")));
        if light { Color::Blue } else { Color::LightBlue }
    });
    Style::new().fg(*color).add_modifier(Modifier::BOLD)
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
