use agk_core::{SessionUsage, Usage};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use super::{App, Panel, Setting, account_rows, commands::BuiltIn};
use crate::accounts::AccountAccess;
use crate::kitty;
use crate::surface;
use crate::transcript::safe_text;
use crate::upstream::footer_hint::first_fitting_line;
use crate::upstream::owned_layout::{
    ChatLayout, LIVE_PREFIX_COLS, max_editor_rows, prompt_style, render_composer, session_header,
};

pub(super) fn draw(frame: &mut Frame<'_>, app: &App<'_>) {
    let area = frame.area();
    if area.width < 8 || area.height < 5 {
        return;
    }
    let editor_width = area.width.saturating_sub(LIVE_PREFIX_COLS + 1);
    let (rows, (caret_row, caret_column)) = app.composer.rows(usize::from(editor_width));
    let visible = rows.len().min(max_editor_rows(area));
    let layout = ChatLayout::new(area, visible as u16);
    let modal = !matches!(app.panel, Panel::Compose) || !app.permissions.is_empty();

    header(frame, app, layout.header);
    if app.transcript.is_empty() && !modal && !app.is_turn() && app.composer.text().is_empty() {
        kitty::render(frame, layout.transcript);
    } else {
        let lines = app.transcript.lines(layout.transcript.width);
        let height = usize::from(layout.transcript.height);
        let start = lines
            .len()
            .saturating_sub(height)
            .saturating_sub(app.scroll);
        let visible: Vec<_> = lines.into_iter().skip(start).take(height).collect();
        frame.render_widget(Paragraph::new(visible), layout.transcript);
    }

    if !modal {
        let first = caret_row.saturating_sub(visible - 1);
        let draft = if app.composer.text().is_empty() {
            vec![Line::styled("Ask AGK to do anything", surface::quiet())]
        } else {
            rows.into_iter()
                .skip(first)
                .take(visible)
                .map(Line::from)
                .collect()
        };
        render_composer(
            frame,
            layout.composer,
            draft,
            (caret_row - first, caret_column),
            prompt_style(false),
        );
    }
    status(frame, app, layout.status, layout.footer);
    if let Some(permission) = app.permissions.front() {
        let details = if permission.detail.is_empty() {
            permission.title.clone()
        } else {
            format!("{}\n\n{}", permission.title, permission.detail)
        };
        let actions = if permission.allow.is_some() {
            "y Allow once · n Deny · Esc Cancel"
        } else {
            "n Deny · Esc Cancel"
        };
        message(frame, "Permission request", &details, actions, 12);
        return;
    }

    match &app.panel {
        Panel::Compose if app.slash_open() => {
            let commands = BuiltIn::matching(app.composer.text(), false);
            let area = layout.command_popup(commands.len().max(1) as u16 + 1);
            if area.height > 1 {
                frame.render_widget(Clear, area);
                let [list, hint] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
                command_rows(frame, list, commands, app.slash_selected);
                render_hint(
                    frame,
                    hint,
                    &[
                        "  ↑↓ Move   Tab Complete   Enter Run   Esc Close",
                        "  Tab Complete   Enter Run   Esc Close",
                    ],
                );
            }
        }
        Panel::Compose => {}
        Panel::Accounts(index) => accounts(frame, app, *index),
        Panel::Key(input) => {
            let account = &app.options.accounts[input.account];
            let hint = account.key_variable.as_deref().unwrap_or("API key");
            let text = format!(
                "{hint}\n\n{}\n\nHeld in memory until AGK exits.",
                input.mask()
            );
            message(
                frame,
                &format!("{} API key", account.name),
                &text,
                "Enter Connect · Esc Cancel",
                9,
            );
        }
        Panel::Settings(setting, index) => settings(frame, app, *setting, *index),
        Panel::Usage => usage(frame, app),
        Panel::Commands { query, selected } => {
            let area = panel_at_bottom(frame.area(), 14);
            let inner = dialog(
                frame,
                area,
                "Command palette",
                "↑↓ Move · Enter Run · Esc Close",
            );
            let [search, results] =
                Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(inner);
            let text = if query.is_empty() {
                Line::styled(" Search commands", surface::quiet())
            } else {
                Line::raw(format!(" {query}"))
            };
            frame.render_widget(Paragraph::new(text), search);
            command_rows(frame, results, BuiltIn::matching(query, true), *selected);
        }
        Panel::Resume(thread) => {
            let text = format!("Session ID\n\n› {thread}");
            message(frame, "Resume session", &text, "Enter Open · Esc Cancel", 7);
        }
        Panel::Help => message(
            frame,
            "Keyboard shortcuts",
            "/          Show commands that match the draft\nCtrl+P     Search all commands\nShift+Tab  Cycle permission profiles\nEnter      Send prompt\nAlt+Enter  Insert a newline\n↑↓         Recall prompts\nPgUp/PgDn  Scroll transcript\nEsc        Cancel a running turn\nCtrl+C     Cancel or exit",
            "Esc Close",
            13,
        ),
    }
}

fn header(frame: &mut Frame<'_>, app: &App<'_>, area: Rect) {
    if area.is_empty() {
        return;
    }
    let directory =
        safe_text(&app.options.workspace.display().to_string()).replace(['\n', '\t'], " ");
    frame.render_widget(Paragraph::new(session_header(&directory, area.width)), area);
    if area.width >= 64
        && let Some(client) = &app.client
    {
        let label = format!("{}  ", client.session);
        let x = area
            .right()
            .saturating_sub(crate::upstream::width::display_width(&label) as u16);
        frame.buffer_mut().set_span(
            x,
            area.y + 1,
            &Span::styled(label, surface::quiet()),
            area.right() - x,
        );
    }
}

fn status(frame: &mut Frame<'_>, app: &App<'_>, status: Rect, note: Rect) {
    let mut labels = Vec::new();
    let mut usage_hint = None;
    if let Some(client) = &app.client {
        let provider = safe_text(&app.options.accounts[app.active].name);
        let model = client
            .model
            .split_once('/')
            .map_or(client.model.as_str(), |(_, id)| id);
        let effort = client
            .selected("effort")
            .and_then(|value| value.as_str())
            .filter(|value| *value != "off")
            .unwrap_or("default");
        let permission = client
            .selected("tools")
            .and_then(|value| value.as_str())
            .unwrap_or("configured");
        let settings = match status.width {
            60.. => format!("  ·  Effort {effort}  ·  {permission}"),
            44.. => format!(
                " · {effort} · {}",
                if permission == "configured" {
                    "config"
                } else {
                    permission
                }
            ),
            _ => String::new(),
        };
        let usage = client.usage.as_ref().map(|usage| {
            if let Some(context) = usage.context.filter(|context| context.size > 0) {
                let percent = context.used.saturating_mul(100) / u64::from(context.size);
                format!("Context {percent}%")
            } else {
                format!(
                    "{} tokens",
                    compact_count(usage.turns.merge(usage.compaction).total())
                )
            }
        });
        let indicator = if status.width >= 76 {
            usage.map_or_else(String::new, |value| format!("  ·  {value}"))
        } else {
            usage_hint = usage;
            String::new()
        };
        let provider = format!("  {provider}  ");
        let remaining = usize::from(status.width).saturating_sub(
            crate::upstream::width::display_width(&provider)
                + crate::upstream::width::display_width(&settings)
                + crate::upstream::width::display_width(&indicator),
        );
        labels.push(Span::styled(provider, surface::accent()));
        labels.push(Span::raw(surface::fit(&safe_text(model), remaining)));
        labels.push(Span::styled(
            format!("{settings}{indicator}"),
            surface::quiet(),
        ));
    } else {
        labels.push(Span::styled(
            "  /accounts to choose a provider",
            surface::quiet(),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(labels)), status);
    let caption = if !app.status.is_empty() {
        format!("  {}", app.status)
    } else if app.is_turn() {
        "  Running  ·  Esc Cancel".to_owned()
    } else if let Some(usage) = usage_hint {
        format!("  / Commands    Ctrl+P    {usage}")
    } else if note.width >= 57 {
        "  / Commands    Ctrl+P Search    Shift+Tab Permissions".to_owned()
    } else {
        "  / Commands    Ctrl+P Search".to_owned()
    };
    frame.render_widget(Paragraph::new(caption).style(surface::quiet()), note);
}

fn compact_count(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

fn command_rows(frame: &mut Frame<'_>, inner: Rect, commands: Vec<BuiltIn>, selected: usize) {
    if commands.is_empty() {
        frame.render_widget(
            Paragraph::new(" No matching commands").style(surface::quiet()),
            inner,
        );
        return;
    }
    let items = commands
        .into_iter()
        .map(|command| {
            ListItem::new(Line::from(vec![
                Span::raw(format!("{:<16}", command.name())),
                Span::styled(
                    surface::fit(
                        command.description(),
                        usize::from(inner.width.saturating_sub(18)),
                    ),
                    surface::quiet(),
                ),
            ]))
        })
        .collect();
    list(frame, inner, items, selected);
}

fn settings(frame: &mut Frame<'_>, app: &App<'_>, setting: Setting, index: usize) {
    let choices = app
        .client
        .as_ref()
        .map_or_else(Vec::new, |client| client.choices(setting.key()));
    if choices.is_empty() {
        let text = match (app.client.is_some(), setting) {
            (true, Setting::Effort) => "The selected model uses its default reasoning effort.",
            _ => "Open a session to change this setting.",
        };
        message(frame, setting.title(), text, "Esc Close", 6);
        return;
    }
    let current = app
        .client
        .as_ref()
        .and_then(|client| client.selected(setting.key()));
    let items = choices
        .into_iter()
        .map(|(value, name)| {
            let marker = if Some(&value) == current { "  ✓" } else { "" };
            ListItem::new(format!("{name}{marker}"))
        })
        .collect();
    menu(
        frame,
        setting.title(),
        items,
        index,
        "↑↓ Move · Enter Apply · Esc Close",
    );
}

fn usage(frame: &mut Frame<'_>, app: &App<'_>) {
    let Some(usage) = app.client.as_ref().and_then(|client| client.usage.as_ref()) else {
        message(
            frame,
            "Session usage",
            "Usage appears after a completed turn.",
            "Esc Close",
            6,
        );
        return;
    };
    let width = frame.area().width;
    let text = usage_text(usage, width);
    message(
        frame,
        "Session usage",
        &text,
        "Esc Close",
        (text.lines().count() as u16 + 4).min(frame.area().height),
    );
}

fn usage_text(usage: &SessionUsage, width: u16) -> String {
    let describe = |label, count: Usage| {
        if width < 44 {
            return format!(
                "{label}\n  {} in · {} out\n  {} cached · {} written",
                count.input_tokens,
                count.output_tokens,
                count.cache_read_tokens,
                count.cache_creation_tokens
            );
        }
        let fit_number = |value: u64| {
            if value >= 100_000_000 {
                compact_count(value)
            } else {
                value.to_string()
            }
        };
        format!(
            "{label:<12}{:>8}{:>8}{:>8}{:>8}",
            fit_number(count.input_tokens),
            fit_number(count.output_tokens),
            fit_number(count.cache_read_tokens),
            fit_number(count.cache_creation_tokens),
        )
    };
    let mut rows = Vec::new();
    if width >= 44 {
        rows.push(format!(
            "{:<12}{:>8}{:>8}{:>8}{:>8}",
            "Tokens", "Input", "Output", "Cached", "Written"
        ));
    }
    rows.push(describe("All turns", usage.turns));
    rows.push(describe("Compaction", usage.compaction));
    if let Some(turn) = &usage.last_turn {
        rows.push(describe(
            "Last turn",
            turn.generation.merge(turn.compaction),
        ));
    }
    rows.push(String::new());
    if let Some(context) = usage.context {
        rows.push(format!(
            "Context        {} / {} tokens",
            context.used, context.size
        ));
    }
    if let Some(cost) = &usage.cost {
        rows.push(format!(
            "Estimated cost {:.6} {}",
            cost.amount,
            safe_text(&cost.currency)
        ));
    }
    rows.join("\n")
}

fn accounts(frame: &mut Frame<'_>, app: &App<'_>, index: usize) {
    let compact = frame.area().width < 64;
    let items = account_rows(&app.options)
        .into_iter()
        .map(|(account, model)| {
            let row = &app.options.accounts[account];
            let model = row
                .models
                .get(model)
                .map_or("No configured model", String::as_str);
            let status = if app.keys[account].is_some() {
                "Session key"
            } else {
                match row.access {
                    AccountAccess::NoKeyRequired => "Built in",
                    AccountAccess::Environment => "Environment",
                    AccountAccess::Configured => "Env file",
                    AccountAccess::MissingKey => "Add key",
                }
            };
            let active = app.active == account
                && app
                    .client
                    .as_ref()
                    .is_some_and(|client| client.model == model);
            let label = format!("{:<12}", row.name);
            let model = model.split_once('/').map_or(model, |(_, id)| id);
            let marker = if active { "  ✓" } else { "" };
            let contents = if compact {
                vec![
                    Span::raw(label),
                    Span::styled(status, surface::quiet()),
                    Span::raw(marker),
                    Span::raw(format!("  {}", safe_text(model))),
                ]
            } else {
                vec![
                    Span::raw(label),
                    Span::raw(format!("{:<34}", surface::fit(&safe_text(model), 34))),
                    Span::styled(status, surface::quiet()),
                    Span::raw(marker),
                ]
            };
            ListItem::new(Line::from(contents))
        })
        .collect();
    menu(
        frame,
        "Accounts and models",
        items,
        index,
        "↑↓ Move · Enter Use · k Enter key · Esc Close",
    );
}

fn panel_at_bottom(screen: Rect, height: u16) -> Rect {
    let end = screen.bottom().saturating_sub(2);
    let height = height.min(end.saturating_sub(screen.top()));
    Rect::new(screen.x, end - height, screen.width, height)
}

fn dialog(frame: &mut Frame<'_>, area: Rect, title: &str, footer: &str) -> Rect {
    frame.render_widget(Clear, area);
    let [title_area, inner, hint_area] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(format!("  {title}")).style(Style::new().add_modifier(Modifier::BOLD)),
        title_area,
    );
    let hint = format!("  {footer}");
    render_hint(frame, hint_area, &[&hint, "  Esc Close"]);
    inner
}

fn render_hint(frame: &mut Frame<'_>, area: Rect, candidates: &[&str]) {
    let lines = candidates
        .iter()
        .map(|hint| Line::styled((*hint).to_owned(), surface::quiet()));
    frame.render_widget(Paragraph::new(first_fitting_line(lines, area.width)), area);
}

fn list(frame: &mut Frame<'_>, area: Rect, items: Vec<ListItem<'_>>, index: usize) {
    let mut state = ListState::default().with_selected(Some(index));
    frame.render_stateful_widget(
        List::new(items)
            .highlight_symbol("› ")
            .highlight_style(surface::selected()),
        area,
        &mut state,
    );
}

fn menu(frame: &mut Frame<'_>, title: &str, items: Vec<ListItem<'_>>, index: usize, footer: &str) {
    let area = panel_at_bottom(frame.area(), items.len().clamp(1, 18) as u16 + 3);
    let inner = dialog(frame, area, title, footer);
    list(frame, inner, items, index);
}

fn message(frame: &mut Frame<'_>, title: &str, text: &str, footer: &str, height: u16) {
    let area = panel_at_bottom(frame.area(), height);
    let inner = dialog(frame, area, title, footer);
    frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), inner);
}
