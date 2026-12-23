// Copyright 2025 OpenAI
// SPDX-License-Identifier: Apache-2.0
// Adapted from Codex's render/highlight.rs for Snout's built-in terminal themes.

use std::sync::OnceLock;

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use syntect::{
    easy::HighlightLines,
    highlighting::{
        Color as SyntaxColor, FontStyle, Highlighter, StyleModifier, Theme, ThemeItem,
        ThemeSettings,
    },
    parsing::{Scope, SyntaxSet},
    util::LinesWithEndings,
};

use crate::surface;
use crate::theme::Palette;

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
    static THEMES: OnceLock<Vec<(crate::theme::Theme, Theme)>> = OnceLock::new();
    let themes = THEMES.get_or_init(|| {
        crate::theme::Theme::ALL
            .into_iter()
            .map(|theme| (theme, syntax_theme(&theme.palette())))
            .collect()
    });
    let active = surface::resolved_theme();
    themes
        .iter()
        .find(|(theme, _)| *theme == active)
        .map(|(_, theme)| theme)
}

/// Build the syntax theme from the palette so code always matches the terminal.
fn syntax_theme(palette: &Palette) -> Theme {
    let color = |(r, g, b): (u8, u8, u8)| SyntaxColor { r, g, b, a: 255 };
    let syntax = palette.syntax;
    let rules: [(&str, (u8, u8, u8), FontStyle); 16] = [
        (
            "comment, punctuation.definition.comment",
            syntax.comment,
            FontStyle::ITALIC,
        ),
        (
            "string, constant.character.escape, markup.raw",
            syntax.string,
            FontStyle::empty(),
        ),
        (
            "constant.numeric, constant.language, constant.other, support.constant",
            syntax.number,
            FontStyle::empty(),
        ),
        (
            "keyword, storage, keyword.control, keyword.operator.word, keyword.operator.logical.shell, keyword.operator.logical.pipe.shell",
            syntax.keyword,
            FontStyle::empty(),
        ),
        (
            "keyword.operator, punctuation",
            syntax.punctuation,
            FontStyle::empty(),
        ),
        (
            "entity.name.function, support.function, variable.function, meta.function-call",
            syntax.function,
            FontStyle::empty(),
        ),
        (
            "entity.name.type, entity.name.class, entity.name.struct, entity.name.enum, entity.name.trait, support.type, support.class, storage.type",
            syntax.kind,
            FontStyle::empty(),
        ),
        (
            "variable.parameter.option.shell, entity.other.attribute-name",
            syntax.kind,
            FontStyle::empty(),
        ),
        (
            "entity.name.tag, entity.name.namespace",
            syntax.keyword,
            FontStyle::empty(),
        ),
        (
            "entity.name.section, markup.heading",
            syntax.function,
            FontStyle::BOLD,
        ),
        ("markup.bold", palette.foreground, FontStyle::BOLD),
        ("markup.italic", palette.foreground, FontStyle::ITALIC),
        ("markup.inserted", palette.ok, FontStyle::empty()),
        ("markup.deleted", palette.fault, FontStyle::empty()),
        (
            "meta.diff.range, meta.diff.header, meta.diff.index",
            palette.beam,
            FontStyle::empty(),
        ),
        (
            "markup.underline.link, string.other.link",
            palette.beam,
            FontStyle::UNDERLINE,
        ),
    ];
    Theme {
        name: Some("Snout".to_owned()),
        settings: ThemeSettings {
            foreground: Some(color(palette.foreground)),
            background: Some(color(palette.background)),
            ..ThemeSettings::default()
        },
        scopes: rules
            .into_iter()
            .filter_map(|(selector, ink, font_style)| {
                Some(ThemeItem {
                    scope: selector.parse().ok()?,
                    style: StyleModifier {
                        foreground: Some(color(ink)),
                        background: None,
                        font_style: Some(font_style),
                    },
                })
            })
            .collect(),
        ..Theme::default()
    }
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
