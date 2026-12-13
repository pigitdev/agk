use ratatui::text::{Line, Span};

use crate::surface;

/// Footer key hints: the key in the foreground and its action muted.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keys(Vec<(String, String)>);

impl Keys {
    pub(crate) fn new(keys: &[(&str, &str)]) -> Self {
        Self(
            keys.iter()
                .map(|(key, action)| ((*key).to_owned(), (*action).to_owned()))
                .collect(),
        )
    }

    /// Read hints written as `Enter Connect · Esc Cancel`.
    pub(crate) fn parse(hints: &str) -> Self {
        Self(
            hints
                .split(['·'])
                .map(str::trim)
                .filter(|hint| !hint.is_empty())
                .map(|hint| {
                    let (key, action) = hint.split_once(' ').unwrap_or((hint, ""));
                    (glyph(key), action.trim().to_lowercase())
                })
                .collect(),
        )
    }

    pub(crate) fn line(&self) -> Line<'static> {
        line(&self.0)
    }

    /// The widest set of hints that fits, dropping trailing hints first and
    /// never cutting one in half.
    pub(crate) fn fit(&self, width: u16) -> Line<'static> {
        (1..=self.0.len())
            .rev()
            .map(|count| line(&self.0[..count]))
            .find(|line| line.width() <= usize::from(width))
            .unwrap_or_default()
    }
}

/// The short form of a key name, as the footer shows it.
fn glyph(key: &str) -> String {
    match key {
        "Enter" => "⏎".to_owned(),
        "Tab" => "⇥".to_owned(),
        "Backspace" => "⌫".to_owned(),
        "Space" => "space".to_owned(),
        "Shift+Tab" => "⇧⇥".to_owned(),
        key if key.starts_with("Ctrl+") && key.chars().count() == 6 => {
            format!("^{}", &key[5..])
        }
        key if key.len() > 1 && key.chars().all(|c| c.is_ascii_alphabetic()) => key.to_lowercase(),
        key => key.to_owned(),
    }
}

fn line(keys: &[(String, String)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, (key, action)) in keys.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("   "));
        }
        if key.is_empty() {
            spans.push(Span::styled(action.clone(), surface::quiet()));
            continue;
        }
        spans.push(Span::styled(key.clone(), surface::foreground()));
        if !action.is_empty() {
            spans.push(Span::styled(format!(" {action}"), surface::quiet()));
        }
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_drop_from_the_end_to_fit() {
        let keys = Keys::new(&[("⏎", "use"), ("k", "key"), ("esc", "close")]);
        assert_eq!(keys.line().to_string(), "⏎ use   k key   esc close");
        assert_eq!(keys.fit(16).to_string(), "⏎ use   k key");
        assert_eq!(keys.fit(3).to_string(), "");
        let parsed = Keys::parse("↑↓ Preview · Enter Save · Esc Cancel");
        assert_eq!(
            parsed.line().to_string(),
            "↑↓ preview   ⏎ save   esc cancel"
        );
        assert_eq!(Keys::parse("Ctrl+U Clear").line().to_string(), "^U clear");
        assert_eq!(Keys::parse("Shift+Tab Mode").line().to_string(), "⇧⇥ mode");
    }
}
