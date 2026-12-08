use std::time::Instant;

use agk_core::{SessionUsage, Usage};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Clear, ListItem, Paragraph, Wrap},
};

use super::choice_panels::command_rows;
use super::footer_hint::first_fitting_line;
use super::layout::{
    ChatLayout, Header, editor_width, max_dock_rows, max_editor_rows, render_composer,
    show_welcome_kitty,
};
use super::picker::{ListRows, list};
use super::search::Query;
use super::status::{activity_dot, fmt_elapsed_compact, shimmer_tool, summary_shimmer};
use super::workflows::StatusField;
use super::{App, MenuClick, Panel, PickerPanel, TranscriptClick, commands::BuiltIn};
use crate::bindings::Action;
use crate::kitty;
use crate::surface;
use crate::terminal::links::Links;
use crate::text::{safe_text, width::display_width};
use crate::theme;

pub(super) fn draw(frame: &mut Frame<'_>, app: &mut App<'_>, links: &mut Links) {
    let theme = app.displayed_theme();
    app.transcript.set_theme(theme);
    theme::with_theme(theme, || draw_themed(frame, app, links));
}

fn draw_themed(frame: &mut Frame<'_>, app: &mut App<'_>, links: &mut Links) {
    let area = frame.area();
    frame.buffer_mut().set_style(area, surface::screen_style());
    app.transcript_area = Rect::ZERO;
    app.composer_area = Rect::ZERO;
    app.transcript_hits.clear();
    app.menu_hits.clear();
    if area.width < 8 || area.height < 5 {
        return;
    }
    if app.permissions.is_empty()
        && let Panel::Help(view) = &mut app.panel
    {
        view.render_help(frame);
        return;
    }
    if app.permissions.is_empty()
        && let Panel::Pager { view, diffs_only } = &mut app.panel
    {
        let paths = app.transcript.link_paths();
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        if *diffs_only {
            let lines = app.transcript.diff_lines(area.width);
            view.render_diff(frame, &lines);
            let (area, visible) = view.visible(&lines);
            links.collect(area, visible, &app.options.workspace, &paths);
        } else {
            let rows = app.transcript.viewport(area.width, true);
            view.render_transcript(frame, rows);
            let (area, visible) = view.visible(&rows.lines);
            links.collect(area, visible, &app.options.workspace, &paths);
        }
        return;
    }
    let working = app.turn_started_at.filter(|_| app.is_turn());
    let image_row = u16::from(app.has_attachments());
    let header_style = if show_welcome_kitty(area, app.transcript.is_empty()) {
        Header::Welcome
    } else if app.transcript.has_completed_turn() {
        Header::Compact
    } else {
        Header::Details
    };
    let (rows, caret) = app.composer.viewport(
        editor_width(area.width),
        max_editor_rows(area, header_style)
            .saturating_sub(image_row as usize)
            .max(1),
    );
    let workspace = app.options.workspace.to_string_lossy();
    let dock_height = app
        .permissions
        .front_mut()
        .map(|permission| permission.height(area, &workspace, max_dock_rows(area, header_style)));
    let layout = ChatLayout::new(
        area,
        rows.len() as u16 + image_row,
        dock_height,
        header_style,
    );
    let modal = !matches!(app.panel, Panel::Compose) || !app.permissions.is_empty();

    header(frame, app, layout.header, header_style);
    conversation(frame, app, &layout, !modal, working, links);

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
                .map(|image| image.name.as_str())
                .chain(app.files.iter().map(|file| file.name.as_str()))
                .map(safe_text)
                .collect::<Vec<_>>()
                .join(" · ");
            let label = surface::fit(&format!("  Attachments · {names}"), composer.width as usize);
            frame.render_widget(
                Paragraph::new(label).style(surface::raised()),
                Rect::new(composer.x, composer.y, composer.width, 1),
            );
            composer.y += 1;
            composer.height -= 1;
        }
        app.composer_area = render_composer(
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

    if let Panel::Models(picker) = &mut app.panel {
        picker.render(frame, app.client.as_ref(), &app.models.history);
        return;
    }
    let mut menu_hits = std::mem::take(&mut app.menu_hits);
    match &app.panel {
        Panel::Compose if let Some(query) = &app.mentions.query => {
            let keep_activity = u16::from(app.is_turn());
            let mut area =
                layout.command_popup(app.mentions.choices.len().max(1) as u16 + 1 + keep_activity);
            area.height = area.height.saturating_sub(keep_activity);
            if area.height > 1 {
                clear_themed(frame, area);
                let [results, hint] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
                let matcher = Query::new(query);
                let items = app
                    .mentions
                    .choices
                    .iter()
                    .map(|file| {
                        let name = surface::fit(
                            &safe_text(file),
                            usize::from(results.width.saturating_sub(2)),
                        );
                        ListItem::new(Line::from(matcher.spans(&name, Style::default())))
                    })
                    .collect();
                if app.mentions.choices.is_empty() {
                    let status = if app.mentions.scan.is_some() {
                        "  Indexing workspace files…"
                    } else {
                        "  No matching workspace files"
                    };
                    frame.render_widget(Paragraph::new(status).style(surface::quiet()), results);
                }
                menu_hits.extend(
                    list(frame, results, items, app.mentions.selected).hits(MenuClick::Mention),
                );
                render_hint(
                    frame,
                    hint,
                    &[
                        "  ↑↓ Move   Tab/Enter Attach   Esc Close",
                        "  Tab Attach   Esc Close",
                    ],
                );
            }
        }
        Panel::Compose if app.slash_open() => {
            let commands = BuiltIn::matching(app.composer.text(), false);
            let keep_activity = u16::from(app.is_turn());
            let mut area = layout.command_popup(commands.len().max(1) as u16 + 1 + keep_activity);
            area.height = area.height.saturating_sub(keep_activity);
            if area.height > 1 {
                clear_themed(frame, area);
                let [list, hint] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
                menu_hits.extend(
                    command_rows(
                        frame,
                        list,
                        commands,
                        app.slash_selected,
                        app.composer.text(),
                    )
                    .hits(MenuClick::Slash),
                );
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
        Panel::Compose | Panel::Help(_) | Panel::Pager { .. } => {}
        Panel::Accounts(picker) => menu_hits.extend(
            picker
                .render(frame, app)
                .hits(MenuClick::rows(PickerPanel::Account)),
        ),
        Panel::Key(input) => {
            let account = &app.options.accounts[input.account];
            let hint = account.key_variable.as_deref().unwrap_or("API key");
            let storage = if app.save_key.is_some() {
                "Saved in the system keyring when available."
            } else {
                "Held in memory until AGK exits."
            };
            let text = format!("{hint}\n\n{}\n\n{storage}", input.mask());
            message(
                frame,
                &format!("{} API key", account.name),
                &text,
                "Enter Connect · Esc Cancel",
                9,
            );
        }
        Panel::Settings(panel) => menu_hits.extend(
            panel
                .render(frame, app.client.as_ref())
                .hits(MenuClick::rows(PickerPanel::Setting)),
        ),
        Panel::Models(_) => {}
        Panel::Usage => usage(frame, app),
        Panel::Status => session_status(frame, app),
        Panel::Theme(panel) => menu_hits.extend(
            panel
                .render(frame, app.theme)
                .hits(MenuClick::rows(PickerPanel::Theme)),
        ),
        Panel::Statusline(panel) => panel.render(frame),
        Panel::TextCommand(panel) => panel.render(frame),
        Panel::Copy(panel) => {
            menu_hits.extend(panel.render(frame).hits(MenuClick::rows(PickerPanel::Copy)))
        }
        Panel::Queue(panel) => menu_hits.extend(
            panel
                .render(frame, &app.followups)
                .hits(MenuClick::rows(PickerPanel::Queue)),
        ),
        Panel::Catalog(panel) => menu_hits.extend(panel.render(frame)),
        Panel::Commands(panel) => menu_hits.extend(
            panel
                .render(frame)
                .hits(MenuClick::rows(PickerPanel::Command)),
        ),
        Panel::Resume(input) => input.render_session_id(frame),
        Panel::Sessions(picker) => menu_hits.extend(
            picker
                .render(frame, app)
                .hits(MenuClick::rows(PickerPanel::Session)),
        ),
        Panel::Attach(panel) => {
            menu_hits.extend(panel.render(frame, app).hits(MenuClick::Attachment))
        }
    }
    app.menu_hits = menu_hits;
}

fn conversation(
    frame: &mut Frame<'_>,
    app: &mut App<'_>,
    layout: &ChatLayout,
    interactive: bool,
    working: Option<Instant>,
    links: &mut Links,
) {
    let area = layout.transcript;
    if app.transcript.is_empty() && interactive {
        welcome(frame, app, area);
        return;
    }
    let live_answer = app.transcript.has_live_answer();
    let paths = if interactive && !app.slash_open() && app.mentions.query.is_none() {
        Some(app.transcript.link_paths())
    } else {
        None
    };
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
        if interactive
            && let (Some(row), Some(id)) = (tool.disclosure, &tool.expandable)
            && window.contains(&row)
        {
            let row = row - window.start;
            let target = Rect::new(area.x, area.y + row as u16, area.width, 1);
            if app.transcript_pointer.hovers(target) {
                visible[row] =
                    std::mem::take(&mut visible[row]).patch_style(surface::activity_hover());
            }
            app.transcript_hits
                .push((target, TranscriptClick::Tool(id.clone())));
        }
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
    if let Some(paths) = paths {
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        links.collect(area, &visible, &app.options.workspace, &paths);
    }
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
        let y = if app.slash_open() {
            layout.working.y
        } else {
            activity_y
        };
        let row = Rect::new(area.x, y, area.width, 1);
        frame.render_widget(Paragraph::new(activity_line(app, area.width, started)), row);
    }
}

fn welcome(frame: &mut Frame<'_>, app: &mut App<'_>, area: Rect) {
    const TIPS: [&str; 4] = [
        "Type / to see the available commands.",
        "Use @ to attach a workspace file.",
        "Use Shift+Tab to change permission mode.",
        "Use /model to switch models.",
    ];
    let client = app.client.as_ref();
    let current = client.map_or("", |client| client.session.as_str());
    let fresh_draft = app.composer.text().is_empty() && !app.has_attachments();
    let sessions: Vec<_> = app.welcome_sessions.recent(current).collect();
    let width = usize::from(area.width);
    let mut rows = vec![Line::default()];
    if !sessions.is_empty() && area.height >= 5 {
        let mut heading = Line::styled("  Recent sessions", surface::secondary().bold());
        if fresh_draft {
            heading.push_span(Span::styled(" · ↓ Select · Enter Resume", surface::quiet()));
        }
        rows.push(heading);
        for (index, session) in sessions
            .iter()
            .take(usize::from(area.height.saturating_sub(4)))
            .enumerate()
        {
            let title = session.title.as_deref().unwrap_or(&session.id);
            let selected = fresh_draft && app.welcome_sessions.picker.selected == index;
            let style = if selected {
                surface::accent().bold()
            } else {
                surface::quiet()
            };
            if fresh_draft {
                app.menu_hits.push((
                    Rect::new(area.x, area.y + rows.len() as u16, area.width, 1),
                    MenuClick::Welcome(index),
                ));
            }
            let age = session
                .age()
                .map_or_else(String::new, |age| format!(" · {age}"));
            rows.push(Line::styled(
                surface::fit(
                    &format!(
                        "  {} {}{age}",
                        if selected { "›" } else { " " },
                        safe_text(title)
                    ),
                    width,
                ),
                style,
            ));
        }
        rows.push(Line::default());
    }
    rows.push(Line::styled(
        surface::fit(&format!("  {}", TIPS[app.welcome_tip % TIPS.len()]), width),
        surface::quiet(),
    ));
    frame.render_widget(Paragraph::new(rows), area);
}

fn activity_line(app: &App<'_>, width: u16, started: Instant) -> Line<'static> {
    let (label, phase) = app.summary.label().unwrap_or(("Working", started));
    let turn_time = started.elapsed();
    let elapsed = fmt_elapsed_compact(turn_time.as_secs());
    let hint = if width >= 36 {
        format!("  {elapsed} · Esc interrupt")
    } else {
        format!("  {elapsed}")
    };
    let label = surface::fit(
        label,
        usize::from(width).saturating_sub(display_width(&hint) + 2),
    );
    let mut spans = vec![activity_dot(turn_time)];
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

fn header(frame: &mut Frame<'_>, app: &App<'_>, area: Rect, header: Header) {
    if area.is_empty() {
        return;
    }
    if header == Header::Compact {
        let client = app.client.as_ref();
        let title = client
            .and_then(|client| client.title.as_deref())
            .unwrap_or("AGK");
        let id = client.map_or("", |client| client.session.as_str());
        let width = usize::from(area.width);
        let id = surface::fit(&safe_text(id), width / 2);
        let title = surface::fit(
            &safe_text(title),
            width.saturating_sub(display_width(&id) + 4),
        );
        let gap = width.saturating_sub(display_width(&title) + display_width(&id) + 2);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(" "),
                Span::raw(title).bold(),
                Span::raw(" ".repeat(gap)),
                Span::styled(id, surface::quiet()),
            ])),
            area,
        );
        return;
    }
    let show_kitty = header == Header::Welcome;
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
    let indent = if show_kitty { kitty::WIDTH + 3 } else { 1 };
    let cells = usize::from(area.width.saturating_sub(indent + 1));
    let version = env!("CARGO_PKG_VERSION");
    let mut heading = vec![
        "AGK".bold(),
        Span::styled(format!(" v{version}"), surface::quiet()),
    ];
    if let Some(title) = app
        .client
        .as_ref()
        .and_then(|client| client.title.as_deref())
    {
        heading.push(Span::raw("  "));
        heading.push(Span::raw(surface::fit(&safe_text(title), cells / 2)));
    }
    let details = [
        Line::from(heading),
        Line::styled(
            surface::fit(&safe_text(&session), cells),
            surface::secondary(),
        ),
        Line::styled(surface::fit(&directory, cells), surface::quiet()),
    ];
    let mut lines = vec![Line::default()];
    if show_kitty {
        let detail_offset = (usize::from(kitty::HEIGHT).saturating_sub(details.len())) / 2;
        let mut details = details.into_iter();
        for (index, row) in kitty::mark().into_iter().enumerate() {
            let mut spans = vec![Span::raw(" ")];
            spans.extend(row);
            if index >= detail_offset
                && let Some(detail) = details.next()
            {
                spans.push(Span::raw("  "));
                spans.extend(detail.spans);
            }
            lines.push(Line::from(spans));
        }
    } else {
        for detail in details {
            let mut spans = vec![Span::raw(" ")];
            spans.extend(detail.spans);
            lines.push(Line::from(spans));
        }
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

pub(super) fn model_alias(model: &str) -> &str {
    model.split_once('/').map_or(model, |(_, alias)| alias)
}

fn session_status(frame: &mut Frame<'_>, app: &App<'_>) {
    let Some(client) = &app.client else {
        message(frame, "Session status", "No open session", "Esc Close", 6);
        return;
    };
    let mut lines = vec![
        format!("Session     {}", safe_text(&client.session)),
        format!(
            "Workspace   {}",
            safe_text(&app.options.workspace.display().to_string())
        ),
        format!("Model       {}", safe_text(&client.model)),
        format!("Effort      {}", effort(client)),
        format!("Permissions {}", permission_label(client)),
    ];
    if let Some(title) = &client.title {
        lines.insert(0, format!("Title       {}", safe_text(title)));
    }
    if let Some(usage) = &client.usage {
        lines.push(String::new());
        lines.push(usage_text(usage, frame.area().width));
    }
    let text = lines.join("\n");
    let height = (text.lines().count() as u16 + 4).min(frame.area().height);
    message(frame, "Session status", &text, "Esc Close", height);
}

fn permission_label(client: &crate::acp::Client) -> &'static str {
    match client.selected("tools").and_then(|value| value.as_str()) {
        Some("auto") => "Auto",
        Some("configured" | "manual") => "Manual",
        Some("read-only") => "Read only",
        Some("none") => "No tools",
        _ => "",
    }
}

fn permission_badge(label: &str, changed: bool) -> Span<'static> {
    let (light, dark) = match label {
        "Auto" => ((206, 239, 221), (28, 73, 55)),
        "Manual" => ((255, 235, 188), (96, 61, 22)),
        "Read only" => ((213, 231, 253), (32, 59, 90)),
        _ => ((235, 218, 239), (72, 49, 79)),
    };
    let mut style = Style::new().bold();
    if surface::color_enabled() {
        let (r, g, b) = if surface::light_background() {
            light
        } else {
            dark
        };
        style = surface::ink(Color::Rgb(24, 29, 36), Color::Rgb(250, 250, 250))
            .bold()
            .bg(Color::Rgb(r, g, b));
    }
    if changed {
        style = style.add_modifier(Modifier::REVERSED);
    }
    Span::styled(format!(" {label} "), style)
}

fn context_percent(client: &crate::acp::Client) -> Option<u64> {
    let context = client
        .usage
        .as_ref()?
        .context
        .filter(|context| context.size > 0)?;
    Some(context.used.saturating_mul(100) / u64::from(context.size))
}

fn usage_indicator(client: &crate::acp::Client) -> Option<String> {
    client.usage.as_ref().map(|usage| {
        if let Some(percent) = context_percent(client) {
            let filled = ((percent.min(100) * 4 + 50) / 100) as usize;
            format!(
                "Context {}{} {percent}%",
                "▰".repeat(filled),
                "▱".repeat(4 - filled)
            )
        } else {
            format!(
                "{} tokens",
                compact_count(usage.turns.merge(usage.compaction).total())
            )
        }
    })
}

fn status_field_style(field: StatusField, context_warning: bool) -> Style {
    match field {
        StatusField::Provider => surface::accent(),
        StatusField::Model => Style::new().bold(),
        StatusField::Effort => surface::secondary(),
        StatusField::Usage if context_warning => surface::warning(),
        StatusField::Usage => surface::usage(),
        _ => surface::quiet(),
    }
}

fn status(frame: &mut Frame<'_>, app: &App<'_>, status: Rect, note: Rect) {
    let mut labels = Vec::new();
    let mut usage_hint = None;
    let mode_changed = app.mode_flash.is_some_and(|until| Instant::now() < until);
    let context_warning = app
        .client
        .as_ref()
        .and_then(context_percent)
        .is_some_and(|percent| percent >= 80);
    if let Some(client) = &app.client {
        let provider = safe_text(&app.options.accounts[app.active].name);
        let model = model_alias(&client.model);
        let effort = effort(client);
        let permission = permission_label(client);
        let show_mode = !permission.is_empty() && status.width >= 18;
        let mode_width = if show_mode {
            3 + display_width(permission) + 2
        } else {
            0
        };
        let settings = match status.width {
            60.. => format!("  ·  Effort {effort}"),
            44.. => format!(" · {effort}"),
            _ => String::new(),
        };
        let usage = usage_indicator(client);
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
            display_width(&provider)
                + display_width(&settings)
                + mode_width
                + display_width(&indicator),
        );
        labels.push(Span::styled(
            provider,
            status_field_style(StatusField::Provider, context_warning),
        ));
        labels.push(Span::styled(
            surface::fit(&safe_text(model), remaining),
            status_field_style(StatusField::Model, context_warning),
        ));
        labels.push(Span::styled(
            settings,
            status_field_style(StatusField::Effort, context_warning),
        ));
        if show_mode {
            labels.push(Span::styled(" · ", surface::quiet()));
            labels.push(permission_badge(permission, mode_changed));
        }
        labels.push(Span::styled(
            indicator,
            status_field_style(StatusField::Usage, context_warning),
        ));
    } else {
        labels.push(Span::styled(
            "  /accounts to choose a provider",
            surface::quiet(),
        ));
    }
    let line = if let (Some(client), Some(fields)) = (&app.client, &app.status_line.fields) {
        usage_hint = None;
        let values = fields.iter().filter_map(|field| {
            let text = match field {
                StatusField::Provider => Some(app.options.accounts[app.active].name.clone()),
                StatusField::Model => Some(model_alias(&client.model).to_owned()),
                StatusField::Effort => Some(format!("Effort {}", effort(client))),
                StatusField::Permissions => Some(permission_label(client).to_owned()),
                StatusField::Usage => usage_indicator(client),
                StatusField::Session => Some(client.session.clone()),
                StatusField::Workspace => Some(app.options.workspace.display().to_string()),
            }?;
            if text.is_empty() {
                return None;
            }
            Some(if *field == StatusField::Permissions {
                permission_badge(&text, mode_changed)
            } else {
                Span::styled(
                    safe_text(&text),
                    status_field_style(*field, context_warning),
                )
            })
        });
        let mut line = Line::default();
        for value in values {
            if !line.spans.is_empty() {
                line.push_span(Span::styled(" · ", surface::quiet()));
            }
            line.push_span(value);
        }
        line
    } else {
        Line::from(labels)
    };
    frame.render_widget(Paragraph::new(line).style(surface::status_line()), status);
    if app
        .quit_deadline
        .is_some_and(|deadline| Instant::now() < deadline)
    {
        let reminder = surface::fit("  Ctrl+C again to quit", usize::from(note.width));
        frame.render_widget(Paragraph::new(reminder).style(surface::warning()), note);
        return;
    }
    if let Some(notice) = &app.notice {
        let composing = matches!(app.panel, Panel::Compose) && app.permissions.is_empty();
        let ready =
            app.composer.text().is_empty() && !app.has_attachments() && app.request.is_none();
        let hint = if notice.retryable && app.retry_prompt.is_some() && ready {
            Some(if composing {
                "Ctrl+R Retry"
            } else {
                "Esc, then Ctrl+R"
            })
        } else if composing && !app.is_turn() && !app.slash_open() {
            Some("Esc Dismiss")
        } else {
            None
        };
        notice.render(frame, note, hint);
        return;
    }
    if let Some(flash) = app
        .flash
        .as_ref()
        .filter(|flash| Instant::now() < flash.expires)
    {
        frame.render_widget(
            Paragraph::new(format!("  {}", flash.text)).style(surface::secondary()),
            note,
        );
        return;
    }
    let caption = if !app.status.is_empty() {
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
    } else if matches!(app.panel, Panel::Compose)
        && app.permissions.is_empty()
        && (app.is_turn() || !app.followups.queued.is_empty())
    {
        let queue = &app.followups;
        let mut pending = Vec::new();
        if !queue.steering.is_empty() {
            pending.push(format!("{} steering", queue.steering.len()));
        }
        if !queue.queued.is_empty() {
            pending.push(format!(
                "{} queued{}",
                queue.queued.len(),
                if queue.paused { " (paused)" } else { "" }
            ));
        }
        pending.push("/queue Manage".to_owned());
        let summary = pending.join(" · ");
        let steer = app.is_turn()
            && !app.has_attachments()
            && app
                .client
                .as_ref()
                .is_some_and(|client| client.supports_steering);
        let keys = if steer {
            "Enter Steer · Tab Queue"
        } else {
            "Tab Queue"
        };
        let full = if app.is_turn() {
            format!("  {keys} · {summary}")
        } else {
            format!("  {summary}")
        };
        render_hint(frame, note, &[&full, &format!("  {summary}"), "  /queue"]);
        return;
    } else if context_warning {
        let percent = app
            .client
            .as_ref()
            .and_then(context_percent)
            .unwrap_or_default();
        render_hint(
            frame,
            note,
            &[
                &format!("  {percent}% context used · /compact Summarize older context"),
                "  /compact Summarize context",
            ],
        );
        return;
    } else if let Some(usage) = usage_hint {
        format!("  / Commands    /effort    {usage}")
    } else {
        let palette = Action::Palette.hint("Palette");
        let calls = Action::Calls.hint("Calls");
        let permissions = Action::Permissions.hint("Permissions");
        let transcript = Action::Transcript.hint("Transcript");
        render_hint(
            frame,
            note,
            &[
                &format!(
                    "  / Commands    {palette}    Wheel Scroll    {calls}    {permissions}    {transcript}"
                ),
                &format!("  / Commands    {palette}    Wheel Scroll    {calls}    {transcript}"),
                &format!("  / Commands    /effort    {palette}    {permissions}"),
                &format!("  / Commands    /effort    {palette}"),
                "  / Commands",
            ],
        );
        return;
    };
    frame.render_widget(Paragraph::new(caption).style(surface::quiet()), note);
}

pub(crate) fn compact_count(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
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

pub(super) fn panel_at_bottom(screen: Rect, height: u16) -> Rect {
    let end = screen.bottom().saturating_sub(2);
    let height = height.min(end.saturating_sub(screen.top()));
    Rect::new(screen.x, end - height, screen.width, height)
}

pub(super) fn dialog(frame: &mut Frame<'_>, area: Rect, title: &str, footer: &str) -> Rect {
    clear_themed(frame, area);
    let [title_area, inner, hint_area] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(format!("  {title}")).style(surface::secondary().bold()),
        title_area,
    );
    let hint = format!("  {footer}");
    render_hint(frame, hint_area, &[&hint, "  Esc Close"]);
    inner
}

fn clear_themed(frame: &mut Frame<'_>, area: Rect) {
    frame.render_widget(Clear, area);
    frame.buffer_mut().set_style(area, surface::screen_style());
}

pub(super) fn render_hint(frame: &mut Frame<'_>, area: Rect, candidates: &[&str]) {
    let lines = candidates
        .iter()
        .map(|hint| Line::styled((*hint).to_owned(), surface::quiet()));
    frame.render_widget(Paragraph::new(first_fitting_line(lines, area.width)), area);
}

pub(super) fn menu(
    frame: &mut Frame<'_>,
    title: &str,
    items: Vec<ListItem<'_>>,
    index: usize,
    footer: &str,
) -> ListRows {
    let area = panel_at_bottom(frame.area(), items.len().clamp(1, 18) as u16 + 3);
    let inner = dialog(frame, area, title, footer);
    list(frame, inner, items, index)
}

pub(super) fn message(frame: &mut Frame<'_>, title: &str, text: &str, footer: &str, height: u16) {
    let area = panel_at_bottom(frame.area(), height);
    let inner = dialog(frame, area, title, footer);
    frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), inner);
}
