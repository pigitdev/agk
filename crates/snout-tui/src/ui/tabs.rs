use ratatui::{
    style::Modifier,
    text::{Line, Span},
};

use crate::surface;
use crate::text::width::display_width;

/// A row of tab names with a rule under it. The chosen tab is bold and
/// underlined in amber; the others are muted.
pub(crate) fn tabs(names: &[&str], selected: usize, width: u16) -> [Line<'static>; 2] {
    let mut labels = Vec::new();
    let mut rule = Vec::new();
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            labels.push(Span::raw("   "));
            rule.push(Span::styled("───", surface::line()));
        }
        let cells = display_width(name);
        if index == selected {
            labels.push(Span::styled(
                (*name).to_owned(),
                surface::foreground().add_modifier(Modifier::BOLD),
            ));
            rule.push(Span::styled("━".repeat(cells), surface::accent_plain()));
        } else {
            labels.push(Span::styled((*name).to_owned(), surface::quiet()));
            rule.push(Span::styled("─".repeat(cells), surface::line()));
        }
    }
    let used: usize = rule.iter().map(Span::width).sum();
    rule.push(Span::styled(
        "─".repeat(usize::from(width).saturating_sub(used)),
        surface::line(),
    ));
    [Line::from(labels), Line::from(rule)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_spans_the_width_and_marks_the_selected_tab() {
        let [labels, rule] = tabs(&["Usage", "Analytics"], 1, 30);
        assert_eq!(labels.to_string(), "Usage   Analytics");
        assert_eq!(rule.width(), 30);
        assert_eq!(
            rule.to_string(),
            format!("────────━━━━━━━━━{}", "─".repeat(13))
        );
    }
}
