//! `/recipes`: `.agenkitty/recipes.toml` in the side pane, as it stands on
//! disk (RFC-130, board 18). It is read here and edited in the person's own
//! editor.

use std::path::Path;
use std::time::SystemTime;

use agenkitty_core::recipes::{RECIPES_FILE, Recipes, parse};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::state::{PaneTab, PlanKeyAction, PlanPane};
use crate::surface;
use crate::text::{safe_text, width::display_width};
use crate::ui::section::pad_between;

/// The recipes as last read.
#[derive(Clone, Debug)]
pub(crate) enum RecipesFile {
    Missing,
    /// It is there and can't be read.
    Unreadable(String),
    Text {
        text: String,
        modified: Option<SystemTime>,
        /// What it says, or the mistake in it.
        read: Result<Box<Recipes>, String>,
    },
}

impl RecipesFile {
    pub(crate) fn load(workspace: &Path) -> Self {
        let path = workspace.join(RECIPES_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::Text {
                read: parse(&text)
                    .map(Box::new)
                    .map_err(|error| error.to_string()),
                modified: std::fs::metadata(&path)
                    .and_then(|file| file.modified())
                    .ok(),
                text,
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::Missing,
            Err(error) => Self::Unreadable(error.to_string()),
        }
    }

    pub(crate) fn recipes(&self) -> Option<&Recipes> {
        match self {
            Self::Text {
                read: Ok(recipes), ..
            } => Some(recipes),
            _ => None,
        }
    }

    /// `11 test scopes · 1 submodule · ship`
    pub(crate) fn summary(&self) -> String {
        let recipes = match self {
            Self::Missing => return "no recipes yet".to_owned(),
            Self::Unreadable(error)
            | Self::Text {
                read: Err(error), ..
            } => return error.clone(),
            Self::Text {
                read: Ok(recipes), ..
            } => recipes,
        };
        let count = |count: usize, one: &str, many: &str| match count {
            1 => format!("1 {one}"),
            count => format!("{count} {many}"),
        };
        let mut parts = Vec::new();
        let scopes = &recipes.test.scopes;
        if !scopes.is_empty() {
            parts.push(count(scopes.len(), "test scope", "test scopes"));
        }
        let folders = scopes.iter().filter(|scope| scope.dir.is_some()).count();
        if folders > 0 {
            let whose = if folders == 1 {
                "in its own folder"
            } else {
                "in their own folders"
            };
            parts.push(format!("{folders} {whose}"));
        }
        if scopes.is_empty() && !recipes.test.default.is_empty() {
            parts.push("tests".to_owned());
        }
        if recipes.ship.is_some() {
            parts.push("ship".to_owned());
        }
        if parts.is_empty() {
            parts.push("nothing in it yet".to_owned());
        }
        parts.join(" · ")
    }
}

impl PlanPane {
    /// Open (or focus) the recipes tab.
    pub(crate) fn open_recipes(&mut self, workspace: &Path) {
        let file = RecipesFile::load(workspace);
        let tab = PaneTab::Recipes { file, scroll: 0 };
        match self
            .tabs
            .iter()
            .position(|tab| matches!(tab, PaneTab::Recipes { .. }))
        {
            Some(index) => {
                self.tabs[index] = tab;
                self.active_tab = index;
            }
            None => {
                self.tabs.push(tab);
                self.active_tab = self.tabs.len() - 1;
            }
        }
        self.open = true;
        self.focused = true;
    }

    /// Read the open recipes again, such as after a tool call.
    pub(crate) fn refresh_recipes(&mut self, workspace: &Path) {
        for tab in &mut self.tabs {
            if let PaneTab::Recipes { file, .. } = tab {
                *file = RecipesFile::load(workspace);
            }
        }
    }

    /// A key while the recipes tab is active.
    pub(super) fn recipes_key(&mut self, key: KeyEvent, workspace: &Path) -> PlanKeyAction {
        let Some(PaneTab::Recipes { file, scroll }) = self.tabs.get_mut(self.active_tab) else {
            return PlanKeyAction::None;
        };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
            KeyCode::PageDown => *scroll = scroll.saturating_add(10),
            KeyCode::Home => *scroll = 0,
            KeyCode::End => *scroll = usize::MAX,
            KeyCode::Char('e') if !matches!(file, RecipesFile::Missing) => {
                return PlanKeyAction::EditRecipes(workspace.join(RECIPES_FILE));
            }
            KeyCode::Enter if matches!(file, RecipesFile::Missing) => {
                self.focused = false;
                self.zoomed = false;
                return PlanKeyAction::WriteRecipes;
            }
            KeyCode::Char('l') => self.open_list(workspace),
            KeyCode::Char('x') => self.close_active_tab(),
            KeyCode::Esc => {
                self.focused = false;
                self.zoomed = false;
                return PlanKeyAction::FocusMain;
            }
            _ => {}
        }
        PlanKeyAction::None
    }
}

pub(super) fn recipes_glyph_style() -> Style {
    if !surface::color_enabled() {
        return Style::default();
    }
    if surface::light_background() {
        surface::accent_plain()
    } else {
        Style::new().fg(surface::rgb((0xE6, 0xB9, 0x8A)))
    }
}

/// Draw the file into `area`, keeping `scroll` inside it.
pub(super) fn render_recipes(
    frame: &mut Frame<'_>,
    file: &RecipesFile,
    scroll: &mut usize,
    area: Rect,
) {
    let width = usize::from(area.width).saturating_sub(4);
    let line = |text: &str, style: Style| {
        Line::from(vec![
            Span::raw("  "),
            Span::styled(surface::fit(&safe_text(text), width), style),
        ])
    };
    let mut head = vec![Line::default()];
    let mut place = vec![
        Span::raw("  "),
        Span::styled(".agenkitty/", surface::foreground()),
        Span::styled(" · in the repo", surface::quiet()),
    ];
    let edited = match file {
        RecipesFile::Text {
            modified: Some(modified),
            ..
        } => modified
            .elapsed()
            .map(|ago| format!("edited {}  ", ago_label(ago.as_secs())))
            .unwrap_or_default(),
        _ => String::new(),
    };
    pad_between(
        &mut place,
        vec![Span::styled(edited, surface::quiet())],
        area.width,
    );
    head.push(Line::from(place));
    head.push(Line::default());

    let text = match file {
        RecipesFile::Missing => {
            head.push(line("No recipes yet.", surface::foreground()));
            head.push(Line::default());
            for text in [
                "They say how this repository runs its tests",
                "and what it checks before it ships.",
            ] {
                head.push(line(text, surface::quiet()));
            }
            head.push(Line::default());
            head.push(Line::from(vec![
                Span::raw("  "),
                Span::styled("⏎", surface::foreground()),
                Span::styled(" ask Snout to write them", surface::quiet()),
            ]));
            frame.render_widget(Paragraph::new(head), area);
            return;
        }
        RecipesFile::Unreadable(error) => {
            head.push(line(error, surface::fault()));
            frame.render_widget(Paragraph::new(head), area);
            return;
        }
        RecipesFile::Text { text, read, .. } => {
            if let Err(error) = read {
                head.push(line(error, surface::fault()));
                head.push(Line::default());
            }
            text
        }
    };
    let top = u16::try_from(head.len())
        .unwrap_or(u16::MAX)
        .min(area.height);
    frame.render_widget(
        Paragraph::new(head),
        Rect::new(area.x, area.y, area.width, top),
    );
    let body = Rect::new(area.x, area.y + top, area.width, area.height - top);
    if body.height == 0 {
        return;
    }
    let lines: Vec<&str> = text.lines().collect();
    let rows = usize::from(body.height);
    // The last row says what is below, when something is.
    let shown = if lines.len() > rows { rows - 1 } else { rows };
    *scroll = (*scroll).min(lines.len().saturating_sub(shown));
    let end = (*scroll + shown).min(lines.len());
    let mut drawn: Vec<Line<'static>> = lines[*scroll..end]
        .iter()
        .map(|text| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(toml_spans(&surface::fit(&safe_text(text), width)));
            Line::from(spans)
        })
        .collect();
    let below = &lines[end..];
    if !below.is_empty() {
        let scopes = below
            .iter()
            .filter(|line| line.trim_start().starts_with("[[test.scope]]"))
            .count();
        let unit = |count: usize, one: &str| {
            format!("{count} more {one}{}", if count == 1 { "" } else { "s" })
        };
        let mut text = format!("↓ {}", unit(below.len(), "line"));
        if scopes > 0 {
            text.push_str(&format!(" · {}", unit(scopes, "scope")));
        }
        drawn.push(line(&text, surface::quiet()));
    }
    frame.render_widget(Paragraph::new(drawn), body);
}

fn ago_label(seconds: u64) -> String {
    match seconds {
        0..60 => "just now".to_owned(),
        60..3_600 => format!("{}m ago", seconds / 60),
        3_600..86_400 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

/// One line of TOML in the theme's syntax colours.
fn toml_spans(line: &str) -> Vec<Span<'static>> {
    if !surface::color_enabled() {
        return vec![Span::raw(line.to_owned())];
    }
    let syntax = &surface::palette().syntax;
    let ink = |color| Style::new().fg(surface::rgb(color));
    let trimmed = line.trim_start();
    if trimmed.starts_with('[') && !line.contains('=') {
        let (header, comment) = split_comment(line);
        return vec![
            Span::styled(
                header.to_owned(),
                ink(syntax.keyword).add_modifier(Modifier::BOLD),
            ),
            Span::styled(comment.to_owned(), ink(syntax.comment)),
        ];
    }
    let (code, comment) = split_comment(line);
    let mut spans = Vec::new();
    let mut rest = code;
    while let Some(start) = rest.find('"') {
        let end = closing_quote(&rest[start..]).map_or(rest.len(), |end| start + end);
        plain_toml(&rest[..start], &mut spans, ink(syntax.punctuation));
        spans.push(Span::styled(
            rest[start..end].to_owned(),
            ink(syntax.string),
        ));
        rest = &rest[end..];
    }
    plain_toml(rest, &mut spans, ink(syntax.punctuation));
    spans.push(Span::styled(comment.to_owned(), ink(syntax.comment)));
    spans
}

/// Keys in the text colour; brackets, commas and `=` as punctuation.
fn plain_toml(text: &str, spans: &mut Vec<Span<'static>>, punctuation: Style) {
    for part in text.split_inclusive(['=', '[', ']', ',']) {
        let cut = part.trim_end_matches(['=', '[', ']', ',']).len();
        spans.push(Span::styled(part[..cut].to_owned(), surface::foreground()));
        spans.push(Span::styled(part[cut..].to_owned(), punctuation));
    }
}

/// Where the string opening `text` ends, past its closing quote.
fn closing_quote(text: &str) -> Option<usize> {
    let mut escaped = false;
    text.char_indices().skip(1).find_map(|(at, char)| {
        let closes = char == '"' && !escaped;
        escaped = char == '\\' && !escaped;
        closes.then_some(at + 1)
    })
}

fn split_comment(line: &str) -> (&str, &str) {
    let mut quoted = false;
    for (at, char) in line.char_indices() {
        match char {
            '"' => quoted = !quoted,
            '#' if !quoted => return line.split_at(at),
            _ => {}
        }
    }
    (line, "")
}

/// `≡ recipes.toml` for the tab strip.
pub(super) const TAB_TITLE: &str = "recipes.toml";

/// The conversation's line that says the pane shows the recipes, fitted to
/// `width`.
pub(crate) fn shown_line(summary: &str, width: usize) -> Line<'static> {
    let lead = "≡ recipes.toml";
    let room = width.saturating_sub(display_width(lead) + 1);
    Line::from(vec![
        Span::styled("≡ ", recipes_glyph_style()),
        Span::styled("recipes.toml", surface::foreground()),
        Span::styled(
            surface::fit(&format!(" shown in the aside · {summary}"), room),
            surface::quiet(),
        ),
    ])
}
