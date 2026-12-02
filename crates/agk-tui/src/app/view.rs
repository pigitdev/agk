use std::collections::BTreeMap;
use std::time::Instant;

use agk_core::{SessionUsage, Usage};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use super::footer_hint::first_fitting_line;
use super::layout::{ChatLayout, editor_width, max_dock_rows, max_editor_rows, render_composer};
use super::status::{fmt_elapsed_compact, shimmer_tool, summary_shimmer};
use super::{
    App, CatalogItem, CatalogKind, Panel, Setting, TranscriptClick, account_rows, commands::BuiltIn,
};
use crate::accounts::AccountAccess;
use crate::kitty;
use crate::surface;
use crate::text::{safe_text, width::display_width};

pub(super) fn draw(frame: &mut Frame<'_>, app: &mut App<'_>) {
    let area = frame.area();
    app.transcript_area = Rect::ZERO;
    app.transcript_hits.clear();
    if area.width < 8 || area.height < 5 {
        return;
    }
    if app.permissions.is_empty()
        && let Panel::Pager { view, diffs_only } = &mut app.panel
    {
        if *diffs_only {
            let lines = app.transcript.diff_lines(area.width);
            view.render_diff(frame, &lines);
        } else {
            let rows = app.transcript.viewport(area.width, true);
            view.render_transcript(frame, rows);
        }
        return;
    }
    let working = app.turn_started_at.filter(|_| app.is_turn());
    let image_row = u16::from(!app.images.is_empty());
    let (rows, caret) = app.composer.viewport(
        editor_width(area.width),
        max_editor_rows(area)
            .saturating_sub(image_row as usize)
            .max(1),
    );
    let workspace = app.options.workspace.to_string_lossy();
    let dock_height = app
        .permissions
        .front()
        .map(|permission| permission.height(area, &workspace, max_dock_rows(area)));
    let layout = ChatLayout::new(area, rows.len() as u16 + image_row, dock_height);
    let modal = !matches!(app.panel, Panel::Compose) || !app.permissions.is_empty();

    header(frame, app, layout.header);
    conversation(frame, app, &layout, !modal, working);

    if !modal {
        let draft = if app.composer.text().is_empty() {
            vec![Line::styled("Describe a task", surface::quiet())]
        } else {
            rows.into_iter().map(Line::from).collect()
        };
        let mut composer = layout.composer;
        if image_row > 0 && composer.height > 1 {
            let names = app
                .images
                .iter()
                .map(|image| safe_text(&image.name))
                .collect::<Vec<_>>()
                .join(" · ");
            let label = surface::fit(
                &format!("  Image · {names}  ·  Tab Manage"),
                composer.width as usize,
            );
            frame.render_widget(
                Paragraph::new(label).style(surface::raised()),
                Rect::new(composer.x, composer.y, composer.width, 1),
            );
            composer.y += 1;
            composer.height -= 1;
        }
        render_composer(
            frame,
            composer,
            draft,
            (!app.transcript.activity_focused()).then_some(caret),
            surface::prompt_style(false),
        );
    }
    status(frame, app, layout.status, layout.footer);
    let queued = app.permissions.len();
    if let Some(permission) = app.permissions.front_mut() {
        let workspace = app.options.workspace.to_string_lossy();
        permission.render(frame, layout.composer, &workspace, queued);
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
        Panel::Compose | Panel::Pager { .. } => {}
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
        Panel::Settings {
            setting,
            index,
            query,
        } => settings(frame, app, *setting, *index, query),
        Panel::Usage => usage(frame, app),
        Panel::Catalog {
            kind,
            items,
            selected,
            query,
        } => catalog(frame, *kind, items, *selected, query),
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
        Panel::Sessions(picker) => sessions(frame, app, picker),
        Panel::Attach { path, selected } => attachments(frame, app, path, *selected),
        Panel::Help => message(
            frame,
            "Keyboard shortcuts",
            "Composer\n  Enter             Send prompt\n  Alt/Shift+Enter   Insert a newline\n  ↑↓                Move through the draft, then recall prompts\n  / or Ctrl+P       Browse commands\nTranscript\n  Wheel / PgUp/PgDn Scroll\n  Ctrl+Home/End     First / latest\n  Click / F4        Inspect tools, then Enter to toggle\n  Ctrl+T            Open detailed transcript\nPermissions\n  Shift+Tab         Cycle permission modes\n  ←→ / Enter       Pick an approval decision\n  y / n / Esc      Allow once / deny / cancel request\n  Esc / Ctrl+C    Interrupt a turn or exit",
            "Esc Close",
            19,
        ),
    }
}

fn attachments(frame: &mut Frame<'_>, app: &App<'_>, path: &str, index: usize) {
    let area = panel_at_bottom(frame.area(), (app.images.len() + 7) as u16);
    let inner = dialog(
        frame,
        area,
        "Attach workspace image",
        "↑↓ Move · Enter Add · Del Remove · Esc Close",
    );
    let [editor, list_area, info] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(inner);
    let label = if path.is_empty() {
        "  Enter a workspace image path".to_owned()
    } else {
        format!("  › {path}")
    };
    frame.render_widget(
        Paragraph::new(surface::fit(&label, editor.width as usize)).style(surface::raised()),
        editor,
    );
    if !list_area.is_empty() && !app.images.is_empty() {
        let items = app
            .images
            .iter()
            .map(|image| ListItem::new(safe_text(&image.name)))
            .collect();
        list(frame, list_area, items, index);
    }
    let text = if !app.status.is_empty() {
        &app.status
    } else if !app
        .client
        .as_ref()
        .is_some_and(crate::acp::Client::accepts_images)
    {
        "The active model cannot receive images · /model Choose"
    } else {
        "PNG, JPEG, GIF, WebP · Files are checked when you send"
    };
    frame.render_widget(
        Paragraph::new(surface::fit(text, info.width as usize)).style(surface::quiet()),
        info,
    );
}

fn sessions(frame: &mut Frame<'_>, app: &App<'_>, picker: &super::sessions::Sessions) {
    let matches = picker.matching();
    let area = panel_at_bottom(frame.area(), (matches.len() + 6).clamp(8, 17) as u16);
    let hint = if picker.next.is_some() {
        "↑↓ Move · Enter Open · PgDn More · Esc Close"
    } else {
        "↑↓ Move · Enter Open · Esc Close"
    };
    let inner = dialog(frame, area, "Resume session", hint);
    let [search, body, detail] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let query = if picker.query.is_empty() {
        "  Filter by model or session ID".to_owned()
    } else {
        format!("  / {}", picker.query)
    };
    frame.render_widget(Paragraph::new(query).style(surface::raised()), search);
    let mut items: Vec<_> = matches
        .iter()
        .map(|session| {
            let title = safe_text(session.title.as_deref().unwrap_or(&session.id));
            let label = Span::styled(
                surface::fit(&title, usize::from(body.width.saturating_sub(4))),
                Style::new().bold(),
            );
            let mut row = Line::from(label);
            let description = match (session.model.is_empty(), session.age()) {
                (true, Some(age)) => age,
                (false, Some(age)) => format!("{} · {age}", safe_text(model_alias(&session.model))),
                (false, None) => safe_text(model_alias(&session.model)),
                _ => String::new(),
            };
            let room = usize::from(body.width).saturating_sub(row.width() + 6);
            if room > 6 && !description.is_empty() {
                row.push_span(Span::styled(
                    format!("  {}", surface::fit(&description, room)),
                    surface::quiet(),
                ));
            }
            ListItem::new(row)
        })
        .collect();
    items.push(ListItem::new(Line::styled(
        "Open by ID…",
        surface::accent(),
    )));
    list(frame, body, items, picker.selected.min(matches.len()));
    let text = if app
        .request
        .is_some_and(|(_, kind)| kind == super::RequestKind::SessionList)
    {
        "Loading workspace sessions…"
    } else if !app.status.is_empty() {
        &app.status
    } else if matches.is_empty() && !picker.query.is_empty() {
        "No matching sessions"
    } else if matches.is_empty() {
        "No saved sessions in this workspace"
    } else {
        ""
    };
    frame.render_widget(
        Paragraph::new(surface::fit(text, usize::from(detail.width))).style(surface::quiet()),
        detail,
    );
}

fn conversation(
    frame: &mut Frame<'_>,
    app: &mut App<'_>,
    layout: &ChatLayout,
    interactive: bool,
    working: Option<Instant>,
) {
    let area = layout.transcript;
    let live_answer = app.transcript.has_live_answer();
    let disclosure = app.transcript.take_disclosure();
    let transcript = app.transcript.viewport(area.width, false);
    let mut window = transcript.window(&mut app.scroll, usize::from(area.height));
    if let Some(id) = disclosure
        && let Some(revealed) = transcript.reveal(&mut app.scroll, &id)
    {
        window = revealed;
    }
    app.transcript_area = area;
    let mut visible = transcript.lines[window.clone()].to_vec();
    let mut tool_running = false;
    for tool in &transcript.tools {
        tool_running |= tool.started.is_some();
        if let Some(row) = tool
            .row
            .checked_sub(window.start)
            .and_then(|index| visible.get_mut(index))
        {
            if let Some(started) = tool.started.filter(|_| working.is_some()) {
                shimmer_tool(row, started.elapsed());
            }
            if interactive && let Some(id) = &tool.expandable {
                let target = Rect::new(
                    area.x,
                    area.y + (tool.row - window.start) as u16,
                    area.width,
                    1,
                );
                if app.transcript_pointer.hovers(target) {
                    *row = std::mem::take(row).patch_style(surface::activity_hover());
                }
                app.transcript_hits
                    .push((target, TranscriptClick::Tool(id.clone())));
            }
        }
    }
    let activity_y = area.y + ((visible.len() + 1).min(usize::from(area.height)) as u16);
    frame.render_widget(Paragraph::new(visible), area);

    if !interactive || layout.working.is_empty() {
        return;
    }
    if app.scroll.is_away() {
        let label = if area.width >= 20 {
            "Jump to latest ↓"
        } else {
            "Latest ↓"
        };
        let width = display_width(label).min(usize::from(area.width)) as u16;
        let target = Rect::new(area.right() - width, layout.working.y, width, 1);
        frame.render_widget(Paragraph::new(label).style(surface::accent()), target);
        app.transcript_hits.push((target, TranscriptClick::Latest));
    } else if let Some(started) = working
        && !tool_running
        && !live_answer
    {
        let row = Rect::new(area.x, activity_y, area.width, 1);
        frame.render_widget(Paragraph::new(activity_line(app, area.width, started)), row);
    }
}

fn activity_line(app: &App<'_>, width: u16, started: Instant) -> Line<'static> {
    let (label, phase) = if app.status.is_empty() {
        app.summary.label().unwrap_or(("Working", started))
    } else {
        (app.status.as_str(), started)
    };
    let elapsed = fmt_elapsed_compact(started.elapsed().as_secs());
    let hint = if width >= 36 {
        format!("  {elapsed} · Esc interrupt")
    } else {
        format!("  {elapsed}")
    };
    let label = surface::fit(
        label,
        usize::from(width).saturating_sub(display_width(&hint) + 2),
    );
    let mut spans = vec![Span::styled("• ", surface::quiet())];
    spans.extend(summary_shimmer(&label, phase.elapsed()));
    if width >= 64 {
        let used = spans.iter().map(Span::width).sum::<usize>() + display_width(&hint);
        spans.push(Span::raw(
            " ".repeat(usize::from(width).saturating_sub(used)),
        ));
    }
    spans.push(Span::styled(hint, surface::quiet()));
    Line::from(spans)
}

fn header(frame: &mut Frame<'_>, app: &App<'_>, area: Rect) {
    if area.is_empty() {
        return;
    }
    let directory =
        safe_text(&app.options.workspace.display().to_string()).replace(['\n', '\t'], " ");
    let session = app.client.as_ref().map_or_else(
        || app.options.accounts[app.active].name.clone(),
        |client| {
            let provider = &app.options.accounts[app.active].name;
            format!(
                "{} · {} effort · {}",
                model_alias(&client.model),
                effort(client),
                provider
            )
        },
    );
    let show_kitty = app.transcript.is_empty() && area.width >= kitty::WIDTH + 16;
    let indent = if show_kitty { kitty::WIDTH + 3 } else { 1 };
    let cells = usize::from(area.width.saturating_sub(indent + 1));
    let version = env!("CARGO_PKG_VERSION");
    let details = [
        Line::from(vec!["AGK".bold(), format!(" v{version}").dim()]),
        Line::styled(surface::fit(&safe_text(&session), cells), surface::quiet()),
        Line::styled(surface::fit(&directory, cells), surface::quiet()),
    ];
    let mut lines = vec![Line::default()];
    for (row, detail) in kitty::mark().into_iter().zip(details) {
        let mut spans = vec![Span::raw(" ")];
        if show_kitty {
            spans.extend(row);
            spans.push(Span::raw("  "));
        }
        spans.extend(detail.spans);
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), area);
    if !show_kitty
        && area.width >= 64
        && let Some(client) = &app.client
    {
        let label = safe_text(&client.session);
        let label = surface::fit(&label, usize::from(area.width / 2));
        let x = area.right() - display_width(&label) as u16 - 2;
        frame.buffer_mut().set_span(
            x,
            area.y + 1,
            &Span::styled(label, surface::quiet()),
            area.right() - x,
        );
    }
}

fn effort(client: &crate::acp::Client) -> &str {
    match client.selected("effort").and_then(|value| value.as_str()) {
        Some("xhigh") => "extra high",
        Some("max") => "maximum",
        Some("off") | None => "default",
        Some(value) => value,
    }
}

fn model_alias(model: &str) -> &str {
    model.split_once('/').map_or(model, |(_, alias)| alias)
}

fn status(frame: &mut Frame<'_>, app: &App<'_>, status: Rect, note: Rect) {
    let mut labels = Vec::new();
    let mut usage_hint = None;
    if let Some(client) = &app.client {
        let provider = safe_text(&app.options.accounts[app.active].name);
        let model = model_alias(&client.model);
        let effort = effort(client);
        let permission = match client.selected("tools").and_then(|value| value.as_str()) {
            Some("auto") => "Auto",
            Some("configured" | "manual") => "Manual",
            Some("read-only") => "Read only",
            Some("none") => "No tools",
            _ => "",
        };
        let settings = match status.width {
            60.. => format!("  ·  Effort {effort}  ·  {permission}"),
            44.. => format!(" · {effort} · {permission}"),
            18.. if !permission.is_empty() => format!(" · {permission}"),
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
        } else if status.width >= 28
            && let Some(context) = usage
                .as_deref()
                .and_then(|value| value.strip_prefix("Context "))
        {
            format!(" · {context}")
        } else {
            usage_hint = usage;
            String::new()
        };
        let provider = if status.width >= 44 {
            format!("  {provider}  ")
        } else {
            "  ".to_owned()
        };
        let remaining = usize::from(status.width).saturating_sub(
            display_width(&provider) + display_width(&settings) + display_width(&indicator),
        );
        labels.push(Span::styled(provider, surface::accent()));
        labels.push(Span::raw(surface::fit(&safe_text(model), remaining)));
        labels.push(Span::styled(settings, surface::quiet()));
        let usage_style = if client
            .usage
            .as_ref()
            .and_then(|usage| usage.context)
            .is_some_and(|context| {
                context.size > 0 && context.used.saturating_mul(100) >= u64::from(context.size) * 90
            }) {
            surface::warning()
        } else {
            surface::quiet()
        };
        labels.push(Span::styled(indicator, usage_style));
    } else {
        labels.push(Span::styled(
            "  /accounts to choose a provider",
            surface::quiet(),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(labels)), status);
    let caption = if !app.status.is_empty() && app.retry_prompt.is_some() {
        format!("  {} · Ctrl+R Retry", app.status)
    } else if !app.status.is_empty() {
        format!("  {}", app.status)
    } else if app.transcript.activity_focused() {
        render_hint(
            frame,
            note,
            &[
                "  ↑↓ Calls · Enter Toggle · ←→ Close/Open · Esc Back",
                "  ↑↓ Move · Enter Toggle · Esc Back",
                "  Enter Toggle · Esc Back",
            ],
        );
        return;
    } else if let Some(usage) = usage_hint {
        format!("  / Commands    /effort    {usage}")
    } else {
        render_hint(
            frame,
            note,
            &[
                "  / Commands    Ctrl+P Palette    Wheel Scroll    F4 Calls    Shift+Tab Permissions    Ctrl+T Transcript",
                "  / Commands    Ctrl+P Palette    Wheel Scroll    F4 Calls    Ctrl+T Transcript",
                "  / Commands    /effort    Ctrl+P Search    Shift+Tab Permissions",
                "  / Commands    /effort    Ctrl+P Search",
                "  / Commands    /effort",
                "  / Commands",
            ],
        );
        return;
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

fn catalog(
    frame: &mut Frame<'_>,
    kind: CatalogKind,
    items: &[CatalogItem],
    selected: usize,
    query: &str,
) {
    let title = kind.title();
    if items.is_empty() {
        let body = match kind {
            CatalogKind::Skills => "No skills are available to add in this session.",
            CatalogKind::Mcp => "No MCP tools are available in this session.",
        };
        message(frame, title, body, "Esc Close", 6);
        return;
    }
    if kind == CatalogKind::Mcp {
        mcp_catalog(frame, items, selected, query);
        return;
    }
    let items = items
        .iter()
        .map(|item| {
            let mut line = Line::from(item.id.as_str());
            if !item.description.is_empty() {
                line.push_span(Span::styled(
                    format!("  {}", item.description),
                    surface::quiet(),
                ));
            }
            ListItem::new(line)
        })
        .collect();
    menu(
        frame,
        title,
        items,
        selected,
        "↑↓ Move · Enter Add to prompt · Esc Close",
    );
}

fn mcp_catalog(frame: &mut Frame<'_>, items: &[CatalogItem], selected: usize, query: &str) {
    let mut totals = BTreeMap::new();
    for item in items {
        *totals.entry(item.server.as_deref()).or_insert(0_usize) += 1;
    }
    let matches = CatalogItem::matches(items, query);
    let title = format!(
        "MCP tools  ·  {} {}  ·  {} {}",
        totals.len(),
        if totals.len() == 1 {
            "server"
        } else {
            "servers"
        },
        items.len(),
        if items.len() == 1 { "tool" } else { "tools" }
    );
    let preferred_height = (matches.len() + totals.len()).clamp(3, 15) as u16 + 9;
    let area = panel_at_bottom(frame.area(), preferred_height);
    let inner = dialog(
        frame,
        area,
        &title,
        "↑↓ Move · Enter Add to prompt · Esc Close",
    );
    let [filter, results, details] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(4),
    ])
    .areas(inner);
    let search = if query.is_empty() {
        Line::styled(
            "  /  Filter by server, tool or description",
            surface::quiet(),
        )
    } else {
        Line::from(vec![
            Span::styled("  /  ", surface::accent()),
            Span::raw(query),
        ])
    };
    frame.render_widget(Paragraph::new(search), filter);
    if matches.is_empty() {
        frame.render_widget(
            Paragraph::new("  No matching tools").style(surface::quiet()),
            results,
        );
        return;
    }

    let mut rows = Vec::new();
    let mut server = None;
    let mut selected_row = 0;
    for (index, item) in matches.iter().enumerate() {
        if index == 0 || server != item.server.as_deref() {
            server = item.server.as_deref();
            let count = totals[&server];
            let label = server.unwrap_or("Tools");
            rows.push(ListItem::new(Line::from(vec![
                Span::styled(format!("  {label}"), surface::accent()),
                Span::styled(
                    format!("  {count} {}", if count == 1 { "tool" } else { "tools" }),
                    surface::quiet(),
                ),
            ])));
        }
        if index == selected {
            selected_row = rows.len();
        }
        rows.push(ListItem::new(format!(
            "  {}",
            item.name.as_deref().unwrap_or(&item.id)
        )));
    }
    list(frame, results, rows, selected_row);
    if let Some(item) = matches.get(selected) {
        let inner = Rect {
            x: details.x + 2,
            y: details.y + 1,
            width: details.width.saturating_sub(4),
            height: details.height.saturating_sub(1),
        };
        let lines = vec![
            Line::styled(item.id.as_str(), surface::accent()),
            Line::styled(item.description.as_str(), surface::quiet()),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
    }
}

fn settings(frame: &mut Frame<'_>, app: &App<'_>, setting: Setting, index: usize, query: &str) {
    let title = match (setting, &app.client) {
        (Setting::Effort, Some(client)) => {
            format!("{} · {}", setting.title(), safe_text(&client.model))
        }
        _ => setting.title().to_owned(),
    };
    let choices = app
        .client
        .as_ref()
        .map_or_else(Vec::new, |client| setting.choices(client, query));
    if choices.is_empty() && query.is_empty() {
        let text = match (app.client.is_some(), setting) {
            (true, Setting::Effort) => "The selected model uses its default reasoning effort.",
            (true, Setting::Model) => "This session offers no model choices.",
            (false, Setting::Model) => "Open a session from /accounts to select a model.",
            _ => "Open a session to change this setting.",
        };
        message(frame, &title, text, "Esc Close", 6);
        return;
    }
    let current = app
        .client
        .as_ref()
        .and_then(|client| client.selected(setting.key()));
    let items: Vec<ListItem<'_>> = choices
        .into_iter()
        .map(|(value, name)| {
            let marker = if Some(&value) == current {
                if matches!(setting, Setting::Permissions) {
                    "  ✓ Current"
                } else {
                    "  ✓"
                }
            } else {
                ""
            };
            let mut line = Line::from(format!("{}{marker}", safe_text(&name)));
            if let Some(description) = app
                .client
                .as_ref()
                .and_then(|client| client.choice_description(setting.key(), &value))
            {
                let remaining = usize::from(frame.area().width).saturating_sub(line.width() + 4);
                if remaining >= 16 {
                    line.push_span(Span::styled(
                        format!("  {}", surface::fit(&safe_text(description), remaining)),
                        surface::quiet(),
                    ));
                }
            }
            ListItem::new(line)
        })
        .collect();
    let hint = "↑↓ Move · Enter Apply · Esc Close";
    if matches!(setting, Setting::Model) {
        let area = panel_at_bottom(frame.area(), items.len().clamp(1, 18) as u16 + 4);
        let inner = dialog(frame, area, &title, hint);
        let [search, results] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        let search_line = if query.is_empty() {
            Line::styled(" Type to filter", surface::quiet())
        } else {
            Line::from(format!(" / {query}"))
        };
        frame.render_widget(Paragraph::new(search_line), search);
        if items.is_empty() {
            frame.render_widget(
                Paragraph::new(" No matching models").style(surface::quiet()),
                results,
            );
        } else {
            list(frame, results, items, index);
        }
    } else if matches!(setting, Setting::Permissions) {
        let area = panel_at_bottom(frame.area(), items.len().clamp(1, 4) as u16 + 3);
        let inner = dialog(frame, area, &title, hint);
        frame.render_widget(
            ratatui::widgets::Block::default().style(surface::raised()),
            inner,
        );
        list(frame, inner, items, index);
    } else {
        menu(frame, &title, items, index, hint);
    }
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
    } else {
        rows.push("Estimated cost unavailable".to_owned());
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
