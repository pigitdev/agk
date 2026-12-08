// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted from Codex's render/highlight.rs for AGK's built-in terminal themes.

use std::sync::OnceLock;

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use syntect::{
    easy::HighlightLines,
    highlighting::{
        Color as SyntaxColor, FontStyle, Highlighter, StyleModifier, Theme, ThemeItem, ThemeSet,
    },
    parsing::{Scope, SyntaxSet},
    util::LinesWithEndings,
};

use crate::surface;

pub(crate) fn code_lines(source: &str, language: &str) -> Vec<Line<'static>> {
    highlighted(source, language).unwrap_or_else(|| {
        source
            .lines()
            .map(|line| Line::from(line.to_owned()))
            .collect()
    })
}

fn highlighted(source: &str, language: &str) -> Option<Vec<Line<'static>>> {
    // Bound regex work on model output and pasted data.
    if language.is_empty()
        || !surface::color_enabled()
        || source.len() > 32 * 1024
        || source.lines().any(|line| line.len() > 2048)
    {
        return None;
    }

    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    let syntaxes = SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines);
    let theme = current_theme()?;
    let syntax = match language {
        "sh" | "bash" | "zsh" => syntaxes.find_syntax_by_extension("sh"),
        "diff" | "patch" => syntaxes.find_syntax_by_token("Diff"),
        language => syntaxes.find_syntax_by_token(language),
    }?;
    let mut highlighter = HighlightLines::new(syntax, theme);

    LinesWithEndings::from(source)
        .map(|line| {
            let spans = highlighter.highlight_line(line, syntaxes).ok()?;
            Some(Line::from(
                spans
                    .into_iter()
                    .filter_map(|(style, text)| {
                        let text = text.trim_end_matches('\n');
                        if text.is_empty() {
                            return None;
                        }
                        let foreground = style.foreground;
                        let mut terminal_style =
                            Style::new().fg(Color::Rgb(foreground.r, foreground.g, foreground.b));
                        for (from, to) in [
                            (FontStyle::BOLD, Modifier::BOLD),
                            (FontStyle::ITALIC, Modifier::ITALIC),
                            (FontStyle::UNDERLINE, Modifier::UNDERLINED),
                        ] {
                            if style.font_style.contains(from) {
                                terminal_style = terminal_style.add_modifier(to);
                            }
                        }
                        Some(Span::styled(text.to_owned(), terminal_style))
                    })
                    .collect::<Vec<_>>(),
            ))
        })
        .collect()
}

pub(crate) fn current_theme() -> Option<&'static Theme> {
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    let themes = THEMES.get_or_init(|| {
        let mut themes = ThemeSet::load_defaults();
        for (name, command, option, operator) in [
            (
                "base16-ocean.dark",
                (142, 198, 249),
                (237, 170, 197),
                (237, 195, 123),
            ),
            ("InspiredGitHub", (0, 92, 114), (138, 48, 89), (143, 75, 8)),
        ] {
            if let Some(theme) = themes.themes.get_mut(name) {
                for (selector, (r, g, b)) in [
                    ("variable.function.shell", command),
                    ("variable.parameter.option.shell", option),
                    (
                        "keyword.operator.logical.shell, keyword.operator.logical.pipe.shell",
                        operator,
                    ),
                ] {
                    if let Ok(scope) = selector.parse() {
                        theme.scopes.push(ThemeItem {
                            scope,
                            style: StyleModifier {
                                foreground: Some(SyntaxColor { r, g, b, a: 255 }),
                                ..StyleModifier::default()
                            },
                        });
                    }
                }
            }
        }
        themes
    });
    themes.themes.get(surface::resolved_theme().syntax())
}

pub(crate) fn foreground_style_for_scopes(theme: Option<&Theme>, scopes: &[&str]) -> Option<Style> {
    if !surface::color_enabled() {
        return None;
    }
    let theme = theme?;
    let highlighter = Highlighter::new(theme);
    scopes.iter().find_map(|scope| {
        let scope = Scope::new(scope).ok()?;
        let fg = highlighter.style_for_stack(&[scope]).foreground;
        if Some(fg) == theme.settings.foreground || fg.a == 0 {
            return None;
        }
        Some(Style::new().fg(Color::Rgb(fg.r, fg.g, fg.b)))
    })
}
