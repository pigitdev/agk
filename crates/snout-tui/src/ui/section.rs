use ratatui::text::{Line, Span};

use crate::surface;

/// A muted, spaced uppercase heading over a group of rows.
pub(crate) fn heading(title: &str) -> Line<'static> {
    Line::from(Span::styled(title.to_uppercase(), surface::quiet()))
}

/// Place two columns of lines side by side, the right one starting at
/// `left_width + gap`. A line's own style is kept on each of its spans.
pub(crate) fn columns(
    left: &[Line<'static>],
    right: &[Line<'static>],
    left_width: usize,
    gap: usize,
) -> Vec<Line<'static>> {
    (0..left.len().max(right.len()))
        .map(|index| {
            let mut spans = left.get(index).map(spans_of).unwrap_or_default();
            if let Some(line) = right.get(index) {
                let used: usize = spans.iter().map(Span::width).sum();
                spans.push(Span::raw(" ".repeat(left_width.saturating_sub(used) + gap)));
                spans.extend(spans_of(line));
            }
            Line::from(spans)
        })
        .collect()
}

fn spans_of(line: &Line<'static>) -> Vec<Span<'static>> {
    line.spans
        .iter()
        .map(|span| Span::styled(span.content.clone(), line.style.patch(span.style)))
        .collect()
}

/// A heading with a value on the right, padded to `width`.
pub(crate) fn heading_with(title: &str, right: Vec<Span<'static>>, width: u16) -> Line<'static> {
    let mut spans = vec![Span::styled(title.to_uppercase(), surface::quiet())];
    pad_between(&mut spans, right, width);
    Line::from(spans)
}

/// A large figure over a small label: the stat tiles at the top of a panel.
pub(crate) fn stats(stats: &[(&str, String)], column: usize) -> [Line<'static>; 2] {
    let mut labels = Vec::new();
    let mut values = Vec::new();
    for (label, value) in stats {
        labels.push(Span::styled(
            format!("{:<column$}", label.to_uppercase()),
            surface::quiet(),
        ));
        values.push(Span::styled(
            format!("{:<column$}", surface::fit(value, column.saturating_sub(1))),
            surface::foreground().add_modifier(ratatui::style::Modifier::BOLD),
        ));
    }
    [Line::from(labels), Line::from(values)]
}

/// Append `right` to `left`, right-aligned within `width` cells.
pub(crate) fn pad_between(left: &mut Vec<Span<'static>>, right: Vec<Span<'static>>, width: u16) {
    let used: usize = left.iter().chain(&right).map(Span::width).sum();
    let gap = usize::from(width).saturating_sub(used).max(1);
    left.push(Span::raw(" ".repeat(gap)));
    left.extend(right);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_right_value_ends_at_the_width() {
        let line = heading_with("context", vec![Span::raw("62.1k / 200k")], 30);
        assert_eq!(line.width(), 30);
        assert!(line.to_string().starts_with("CONTEXT"));
        let [labels, values] = stats(
            &[("spend", "$4.82".to_owned()), ("tokens", "9.4M".to_owned())],
            10,
        );
        assert_eq!(labels.to_string(), "SPEND     TOKENS    ");
        assert_eq!(values.to_string(), "$4.82     9.4M      ");
    }

    #[test]
    fn columns_keep_line_styles_and_align_the_right_side() {
        let left = [
            Line::styled("SESSION", surface::quiet()),
            Line::raw("Title"),
        ];
        let right = [Line::raw("context")];
        let merged = columns(&left, &right, 10, 2);
        assert_eq!(merged[0].to_string(), "SESSION     context");
        assert_eq!(merged[0].spans[0].style, surface::quiet());
        assert_eq!(merged[1].to_string(), "Title");
    }
}
