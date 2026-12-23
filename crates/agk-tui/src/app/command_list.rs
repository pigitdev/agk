//! The command list that `/` and Ctrl+P open above the composer: the
//! commands used most, then every command grouped by what it acts on. Typing
//! filters it to a flat list with the matched letters marked.

use std::collections::HashMap;

use ratatui::{
    style::Modifier,
    text::{Line, Span},
};

use super::CommandUse;
use super::commands::{BuiltIn, Group};
use super::search::Query;
use crate::surface;
use crate::ui::{
    section::{heading, pad_between},
    table::choice,
};

/// How many of the most used commands lead the list.
const RECENT: usize = 3;
/// The name column, wide enough for `/rename ‹title›`.
const NAME: usize = 17;

enum Row {
    Heading(&'static str),
    Blank,
    Command(usize),
}

/// The commands for a query, in the order Up and Down move through them.
pub(super) struct CommandMenu {
    commands: Vec<BuiltIn>,
    rows: Vec<Row>,
    counts: HashMap<BuiltIn, usize>,
    query: String,
    recent: usize,
}

/// Times each known command was run, and the commands least recently used
/// first. Names the host saved for commands that no longer exist are skipped.
fn counts(history: &[CommandUse]) -> (HashMap<BuiltIn, usize>, Vec<BuiltIn>) {
    let mut counts = HashMap::new();
    let mut order = Vec::new();
    for entry in history {
        if let Some((command, _)) = BuiltIn::parse(&entry.name) {
            *counts.entry(command).or_insert(0) += entry.count as usize;
            order.retain(|seen| *seen != command);
            order.push(command);
        }
    }
    (counts, order)
}

pub(super) fn menu(draft: &str, history: &[CommandUse]) -> CommandMenu {
    let query = draft
        .trim()
        .strip_prefix('/')
        .unwrap_or(draft.trim())
        .to_owned();
    let (counts, last_used) = counts(history);
    let mut commands = Vec::new();
    let mut rows = Vec::new();
    let mut recent = 0;
    if query.is_empty() {
        // Most used first; a tie goes to the one used last.
        let mut used: Vec<BuiltIn> = last_used.iter().rev().copied().collect();
        used.sort_by_key(|command| std::cmp::Reverse(counts[command]));
        used.truncate(RECENT);
        if !used.is_empty() {
            rows.push(Row::Heading("recent"));
            for command in &used {
                rows.push(Row::Command(commands.len()));
                commands.push(*command);
            }
            recent = used.len();
        }
        for group in Group::ALL {
            let members: Vec<BuiltIn> = BuiltIn::LISTED
                .into_iter()
                .filter(|command| command.group() == group && !used.contains(command))
                .collect();
            if members.is_empty() {
                continue;
            }
            if !rows.is_empty() {
                rows.push(Row::Blank);
            }
            rows.push(Row::Heading(group.label()));
            for command in members {
                rows.push(Row::Command(commands.len()));
                commands.push(command);
            }
        }
    } else {
        let mut matches = BuiltIn::matching(&query, false);
        if matches.is_empty() {
            matches = BuiltIn::matching(&query, true);
        }
        for command in matches {
            rows.push(Row::Command(commands.len()));
            commands.push(command);
        }
    }
    CommandMenu {
        commands,
        rows,
        counts,
        query,
        recent,
    }
}

impl CommandMenu {
    pub fn commands(&self) -> &[BuiltIn] {
        &self.commands
    }

    /// The composer's right-hand note: how many commands there are or match.
    pub fn summary(&self) -> String {
        match (self.query.is_empty(), self.commands.len()) {
            (true, count) => format!("{count} commands · type to filter"),
            (false, 0) => "no match".to_owned(),
            (false, 1) => "1 match".to_owned(),
            (false, count) => format!("{count} matches"),
        }
    }

    /// The rest of the selected command's name, shown as ghost text after
    /// what has been typed.
    pub fn completion(&self, selected: usize, draft: &str) -> Option<&'static str> {
        let name = self.commands.get(selected)?.name();
        name.strip_prefix(draft).filter(|rest| !rest.is_empty())
    }

    /// The list fitted to `height` rows, keeping the selection in view. The
    /// second value maps each shown line to its command's place in the order.
    pub fn lines(
        &self,
        selected: usize,
        width: u16,
        height: usize,
    ) -> (Vec<Line<'static>>, Vec<(usize, usize)>) {
        if self.commands.is_empty() {
            let line = Line::styled(
                surface::fit(
                    &format!(
                        "  No command matches “{}”. Esc keeps it as a prompt.",
                        self.query
                    ),
                    usize::from(width),
                ),
                surface::quiet(),
            );
            return (vec![line], Vec::new());
        }
        let height = height.max(1);
        let selected = selected.min(self.commands.len() - 1);
        let line_of = |command: usize| {
            self.rows
                .iter()
                .position(|row| matches!(row, Row::Command(index) if *index == command))
                .unwrap_or(0)
        };
        let total = self.rows.len();
        let (start, end) = if total <= height {
            (0, total)
        } else {
            // One row is kept for the line that names what is below.
            let room = height - 1;
            let target = line_of(selected);
            let mut start = target.saturating_sub(room.saturating_sub(1));
            // Show the selection's heading when it fits.
            if start > 0 && target - start < room - 1 {
                start = start.saturating_sub(1);
            }
            let mut end = (start + room).min(total);
            let start = end.saturating_sub(room);
            // A heading or gap with nothing under it goes below the fold.
            while end > start + 1 && !matches!(self.rows[end - 1], Row::Command(_)) {
                end -= 1;
            }
            (start, end)
        };
        let mut lines = Vec::new();
        let mut hits = Vec::new();
        for row in &self.rows[start..end] {
            match row {
                Row::Heading(title) => {
                    let mut line = heading(title);
                    line.spans.insert(0, Span::raw("  "));
                    lines.push(line);
                }
                Row::Blank => lines.push(Line::default()),
                Row::Command(index) => {
                    hits.push((lines.len(), *index));
                    lines.push(self.row(*index, *index == selected, width));
                }
            }
        }
        if end < total {
            let below: Vec<BuiltIn> = self.rows[end..]
                .iter()
                .filter_map(|row| match row {
                    Row::Command(index) => Some(self.commands[*index]),
                    _ => None,
                })
                .collect();
            lines.push(more_line(&below, width));
        }
        (lines, hits)
    }

    fn row(&self, index: usize, selected: bool, width: u16) -> Line<'static> {
        let command = self.commands[index];
        let matcher = Query::new(&self.query);
        let name_style = if selected {
            surface::foreground().add_modifier(Modifier::BOLD)
        } else {
            surface::foreground()
        };
        let mut spans = if self.query.is_empty() {
            vec![Span::styled(command.name().to_owned(), name_style)]
        } else {
            matcher.spans(command.name(), name_style)
        };
        let mut used = command.name().chars().count();
        if let Some(argument) = command.argument() {
            spans.push(Span::styled(format!(" {argument}"), surface::quiet()));
            used += 1 + argument.chars().count();
        }
        spans.push(Span::raw(" ".repeat(NAME.saturating_sub(used).max(1))));
        let right: Vec<Span<'static>> = match (selected, self.counts.get(&command)) {
            (true, Some(count)) if index < self.recent => {
                vec![Span::styled(format!("used {count}×"), surface::soft())]
            }
            _ => command
                .shortcut()
                .map(|action| {
                    let keys = crate::ui::keys::Keys::parse(&action.hint(""));
                    vec![Span::styled(
                        keys.line().to_string().trim().to_owned(),
                        surface::foreground(),
                    )]
                })
                .unwrap_or_default(),
        };
        let right_width: usize = right.iter().map(Span::width).sum();
        let room = usize::from(width)
            .saturating_sub(2 + NAME.max(used + 1) + right_width + 2)
            .max(4);
        let description = surface::fit(command.description(), room);
        let detail = if selected {
            surface::foreground()
        } else {
            surface::quiet()
        };
        if self.query.is_empty() {
            spans.push(Span::styled(description, detail));
        } else {
            spans.extend(matcher.spans(&description, detail));
        }
        if !right.is_empty() {
            pad_between(&mut spans, right, width.saturating_sub(2));
        }
        choice(spans, selected, width)
    }
}

/// How many hidden commands the overflow line names.
const NAMED_BELOW: usize = 5;

/// `↓ 9 more · /mcp /attach /mention /status /theme …`, cut to the width.
fn more_line(below: &[BuiltIn], width: u16) -> Line<'static> {
    let mut text = format!("  ↓ {} more ·", below.len());
    let limit = usize::from(width).saturating_sub(2);
    for (index, command) in below.iter().enumerate() {
        let next = format!(" {}", command.name());
        let rest = below.len() - index - 1;
        let reserve = if rest > 0 { 2 } else { 0 };
        if index == NAMED_BELOW || text.chars().count() + next.chars().count() + reserve > limit {
            text.push_str(" …");
            break;
        }
        text.push_str(&next);
    }
    Line::styled(text, surface::quiet())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect()
    }

    fn uses(names: &[&str]) -> Vec<CommandUse> {
        let mut entries = Vec::new();
        for name in names {
            CommandUse::record(&mut entries, name, 25);
        }
        entries
    }

    #[test]
    fn the_most_used_commands_lead_and_leave_their_groups() {
        let history = uses(&[
            "/diff", "/model", "/compact", "/model", "/diff", "/model", "/gone",
        ]);
        let menu = menu("/", &history);
        assert_eq!(
            &menu.commands()[..3],
            [BuiltIn::Model, BuiltIn::Diff, BuiltIn::Compact]
        );
        assert_eq!(
            menu.commands()
                .iter()
                .filter(|c| **c == BuiltIn::Model)
                .count(),
            1
        );
        let (lines, hits) = menu.lines(0, 100, 40);
        let text = text(&lines);
        assert_eq!(text[0], "  RECENT");
        assert!(text[1].starts_with("› /model"));
        assert!(text[1].ends_with("used 3×"), "{}", text[1]);
        assert!(text.iter().any(|line| line.starts_with("  /resume ‹id›")));
        assert!(text.iter().any(|line| line == "  TOOLS & CONTEXT"));
        assert!(
            text.iter()
                .any(|line| line.starts_with("  /permissions") && line.ends_with("⇧⇥"))
        );
        assert_eq!(hits[0], (1, 0));
        // A repeat counts, and the store keeps the newest last.
        assert_eq!(
            history[history.len() - 2],
            CommandUse {
                name: "/model".into(),
                count: 3
            }
        );
        assert_eq!(menu.summary(), "32 commands · type to filter");
        assert_eq!(menu.completion(0, "/"), Some("model"));
    }

    #[test]
    fn a_short_screen_names_what_is_below() {
        let menu = menu("/", &[]);
        let (lines, _) = menu.lines(0, 100, 10);
        assert!(lines.len() <= 10);
        // The row above the overflow line is a command, never a lone heading.
        let above = lines[lines.len() - 2].to_string();
        assert!(above.trim_start().starts_with('/'), "{above}");
        let last = lines.last().unwrap().to_string();
        assert!(last.trim_start().starts_with("↓ "), "{last}");
        assert!(last.contains("more · /"));
        // Moving down scrolls the selection into view.
        let (lines, hits) = menu.lines(20, 100, 10);
        assert!(hits.iter().any(|(_, index)| *index == 20));
        assert!(lines.len() <= 10);
        for width in [40_u16, 60, 120] {
            let (lines, _) = menu.lines(3, width, 12);
            assert!(
                lines.iter().all(|line| line.width() <= usize::from(width)),
                "{width}"
            );
        }
    }

    #[test]
    fn typing_filters_to_a_flat_list() {
        let menu = menu("/re", &[]);
        assert_eq!(
            menu.commands(),
            [BuiltIn::Resume, BuiltIn::Rename, BuiltIn::Recipes]
        );
        assert_eq!(menu.summary(), "3 matches");
        let (lines, _) = menu.lines(0, 100, 10);
        assert!(!text(&lines).iter().any(|line| line.contains("SESSION")));
        assert_eq!(menu.completion(0, "/re"), Some("sume"));
        let none = super::menu("/zzzz", &[]);
        assert_eq!(none.summary(), "no match");
        assert!(text(&none.lines(0, 100, 5).0)[0].contains("No command matches"));
    }
}
