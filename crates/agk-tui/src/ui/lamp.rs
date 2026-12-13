use ratatui::text::Span;

use crate::surface::{self, Tone};

/// A short label lit on its own tint, such as the AUTO permission lamp.
pub(crate) fn lamp(label: &str, tone: Tone) -> Span<'static> {
    Span::styled(format!(" {label} "), surface::lamp(tone))
}

/// Filled and empty pips, such as the five steps of reasoning effort.
pub(crate) fn pips(filled: usize, total: usize) -> Vec<Span<'static>> {
    let filled = filled.min(total);
    vec![
        Span::styled("▮".repeat(filled), surface::accent_plain()),
        Span::styled("▮".repeat(total - filled), surface::dim()),
    ]
}

/// A colored square for a legend or table row. Hollow when the value is
/// unknown, such as a model without a price.
pub(crate) fn swatch(color: surface::Rgb, known: bool) -> Span<'static> {
    let style = ratatui::style::Style::new().fg(surface::rgb(color));
    if !surface::color_enabled() {
        return Span::raw(if known { "■" } else { "□" });
    }
    Span::styled(if known { "■" } else { "□" }, style)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pips_keep_their_count() {
        let pips = pips(7, 5);
        assert_eq!(pips[0].content, "▮▮▮▮▮");
        assert_eq!(pips[1].content, "");
        assert_eq!(lamp("AUTO", Tone::Ok).content, " AUTO ");
    }
}
