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
    highlighting::{FontStyle, Highlighter, Theme, ThemeSet},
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
    let language = match language {
        "sh" | "bash" | "zsh" => "Shell-Unix-Generic",
        "diff" | "patch" => "Diff",
        language => language,
    };
    let syntax = syntaxes.find_syntax_by_token(language)?;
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
    let themes = THEMES.get_or_init(ThemeSet::load_defaults);
    let theme = if surface::light_background() {
        "InspiredGitHub"
    } else {
        "base16-ocean.dark"
    };
    themes.themes.get(theme)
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
