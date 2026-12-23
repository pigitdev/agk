use std::time::Instant;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, ListItem, Paragraph, Wrap},
};

use super::footer_hint::first_fitting_line;
use super::layout::{
    ChatLayout, Header, editor_width, max_dock_rows, max_editor_rows, render_composer,
    show_welcome_kitty,
};
use super::picker::{ListRows, list};
use super::plans::{self, PaneLayout};
use super::search::Query;
use super::status::shimmer_tool;
use super::status_line::{self};
use super::{App, MenuClick, Panel, PickerPanel, TranscriptClick};
use super::{account_panels, header, status_panel, usage_panel};
use super::{attachments, tray};
use crate::surface;
use crate::terminal::links::Links;
use crate::text::{safe_text, width::display_width};
use crate::theme;
use crate::ui::{self, keys::Keys, pane::Pane};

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
    app.side_pane_area = Rect::ZERO;
    app.divider_area = Rect::ZERO;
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
    let modal = !matches!(app.panel, Panel::Compose) || !app.permissions.is_empty();
    let pane_layout = if modal {
        PaneLayout::MainOnly(area)
    } else {
        PaneLayout::compute(
            area,
            app.plans.open,
            app.plans.focused,
            app.plans.zoomed,
            app.plans.preferred_width(area.width),
        )
    };
    let (main_area, split_side) = match pane_layout {
        PaneLayout::SideOnly(side) => {
            app.side_pane_area = side;
            let main_busy = app.is_turn();
            plans::render_side_pane(frame, &mut app.plans, side, false, main_busy);
            status_line::flash_over_keys(frame, app);
            return;
        }
        PaneLayout::MainOnly(main) => (main, None),
        PaneLayout::Split {
            main,
            divider,
            side,
        } => {
            app.side_pane_area = side;
            app.divider_area = divider;
            (main, Some((divider, side)))
        }
    };
    let main_focused = !app.plans.open || !app.plans.focused;
    let working = app.turn_started_at.filter(|_| app.is_turn());
    let image_row = u16::from(app.has_attachments());
    let tray_focused = app.tray_focus.is_some();
    let header_style = if show_welcome_kitty(main_area, app.transcript.is_empty()) {
        Header::Welcome
    } else {
        Header::Bare
    };
    let (rows, caret) = app.composer.viewport(
        editor_width(main_area.width),
        max_editor_rows(main_area, header_style)
            .saturating_sub(image_row as usize)
            .max(1),
    );
    let workspace = app.workspace_label.clone();
    let dock_height = app.permissions.front_mut().map(|permission| {
        permission.height(
            main_area,
            &workspace,
            max_dock_rows(main_area, header_style),
        )
    });
    let layout = ChatLayout::new(
        main_area,
        rows.len() as u16 + image_row,
        dock_height,
        header_style,
    );

    header::render(frame, app, layout.header, header_style);
    conversation(frame, app, &layout, !modal && main_focused, working, links);

    if !modal {
        let draft = if app.composer.text().is_empty() {
            let planning = app.client.as_ref().is_some_and(|client| client.planning);
            let placeholder = if app.is_turn() {
                "Add to the task, or queue a follow-up"
            } else if planning {
                "What should change in the plan?"
            } else {
                "What should we work on?"
            };
            vec![Line::styled(placeholder, surface::quiet())]
        } else if app.slash_open()
            && main_focused
            && let [row] = rows.as_slice()
            && let Some(query) = row.strip_prefix('/')
        {
            vec![Line::from(vec![
                Span::styled("/", surface::accent().add_modifier(Modifier::BOLD)),
                Span::raw(query.to_owned()),
            ])]
        } else {
            rows.iter().map(|row| draft_row(app, row)).collect()
        };
        let mut composer = layout.composer;
        if image_row > 0 && composer.height > 1 {
            let tray_area = Rect::new(composer.x, composer.y, composer.width, 1);
            frame.render_widget(Block::default().style(surface::raised()), tray_area);
            tray::render_tray(frame, app, tray_area);
            composer.y += 1;
            composer.height -= 1;
        }
        let dim_composer = tray_focused || !main_focused;
        let draft = draft
            .into_iter()
            .map(|row| {
                if dim_composer {
                    row.patch_style(surface::dim())
                } else {
                    row
                }
            })
            .collect();
        app.composer_area = render_composer(
            frame,
            composer,
            draft,
            (main_focused && !tray_focused && !app.transcript.activity_focused()).then_some(caret),
            surface::prompt_style(false),
        );
        if main_focused && app.slash_open() {
            ghost_completion(frame, app, caret);
        }
        if main_focused {
            composer_hints(frame, app, composer);
        }
    }
    status_line::render(frame, app, layout.status, main_focused);
    status_line::footer(frame, app, layout.footer);
    if let Some((divider, side)) = split_side {
        let main_busy = app.is_turn();
        let lit = app.plans.divider_hover || app.plans.is_dragging();
        plans::render_divider(frame, divider, lit);
        plans::render_side_pane(frame, &mut app.plans, side, true, main_busy);
    }
    let queued = app.permissions.len();
    if let Some(permission) = app.permissions.front_mut() {
        permission.render(frame, layout.composer, &app.workspace_label, queued);
        return;
    }

    if let Panel::Models(picker) = &mut app.panel {
        picker.render(frame, app.client.as_ref(), &app.models.history);
        return;
    }
    let mut menu_hits = std::mem::take(&mut app.menu_hits);
    match &app.panel {
        Panel::Compose if main_focused && let Some(query) = &app.mentions.query => {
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
        Panel::Compose if main_focused && app.slash_open() => {
            let menu = app.command_menu();
            let keep_activity = u16::from(app.is_turn());
            // The list may cover the transcript but its last few rows, so the
            // latest reply stays in view above it.
            let free = layout
                .command_popup(u16::MAX)
                .height
                .saturating_sub(keep_activity);
            let keep_transcript = if free > 12 { 2 } else { 0 };
            // Padding above and below the rows, and a gap before the composer.
            let rows = usize::from(free.saturating_sub(keep_transcript + 3));
            let width = layout.composer.width.saturating_sub(5);
            if rows > 0 && width > 0 {
                let (lines, hits) = menu.lines(app.slash_selected, width, rows);
                let height = lines.len() as u16 + 3;
                let mut area = layout.command_popup(height + keep_activity);
                area.height = area.height.saturating_sub(keep_activity);
                clear_themed(frame, area);
                let panel = Rect::new(area.x, area.y, area.width, area.height - 1);
                frame.render_widget(Block::default().style(surface::raised()), panel);
                let inner = Rect::new(panel.x + 2, panel.y + 1, width, panel.height - 2);
                frame.render_widget(Paragraph::new(lines), inner);
                menu_hits.extend(hits.into_iter().map(|(line, index)| {
                    (
                        Rect::new(inner.x, inner.y + line as u16, inner.width, 1),
                        MenuClick::Slash(index),
                    )
                }));
            }
        }
        Panel::Compose | Panel::Help(_) | Panel::Pager { .. } => {}
        Panel::Preview { title, body } => {
            let lines: Vec<_> = body.iter().map(|line| Line::raw(safe_text(line))).collect();
            preview(frame, title, &lines);
        }
        Panel::Accounts(panel) => menu_hits.extend(panel.render(frame, app)),
        Panel::Region(panel) => menu_hits.extend(panel.render(frame, app)),
        Panel::Key(input) => account_panels::render_key(frame, app, input),
        Panel::AddAccount(panel) => menu_hits.extend(panel.render(frame, app)),
        Panel::AccountForm(form) => form.render(frame, app),
        Panel::Machines(panel) => menu_hits.extend(panel.render(frame, app)),
        Panel::MachineForm(form) => form.render(frame, app),
        Panel::Settings(panel) => menu_hits.extend(
            panel
                .render(frame, app.client.as_ref())
                .hits(MenuClick::rows(PickerPanel::Setting)),
        ),
        Panel::Models(_) => {}
        Panel::Usage(panel) => usage_panel::render(
            frame,
            app.client.as_ref(),
            panel,
            &app.options.accounts[app.active].name,
        ),
        Panel::Status => status_panel::render(frame, app),
        Panel::Theme(panel) => menu_hits.extend(
            panel
                .render(frame, app.theme)
                .hits(MenuClick::rows(PickerPanel::Theme)),
        ),
        Panel::Test(panel) => {
            menu_hits.extend(panel.render(frame).hits(MenuClick::rows(PickerPanel::Test)))
        }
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
        Panel::Resume(input) => input.render_session_id(frame),
        Panel::Sessions(picker) => menu_hits.extend(picker.render(frame, app)),
        Panel::Attach(panel) => {
            menu_hits.extend(panel.render(frame, app).hits(MenuClick::Attachment))
        }
    }
    if !matches!(app.panel, Panel::Compose) {
        status_line::flash_over_keys(frame, app);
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
        header::welcome(frame, app, area);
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
    if interactive {
        for button in &transcript.plan_buttons {
            if !window.contains(&button.row) {
                continue;
            }
            let row = button.row - window.start;
            let start = button.columns.start.min(area.width);
            let target = Rect::new(
                area.x + start,
                area.y + row as u16,
                button.columns.end.min(area.width).saturating_sub(start),
                1,
            );
            app.transcript_hits
                .push((target, TranscriptClick::Plan(button.button.clone())));
        }
    }
    app.transcript_first = window.start;
    App::draw_conversation_selection(
        &mut app.selector,
        &mut app.selection_base,
        transcript,
        &mut visible,
        window.start,
    );
    // The message that started what is on screen stays on the top row once
    // its first line has scrolled away.
    if let Some(prompt) = app.transcript.prompt_above(window.start)
        && let Some(top) = visible.first_mut()
    {
        *top = header::pinned_prompt(prompt, area.width);
        app.transcript_hits.retain(|(target, _)| target.y != area.y);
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
        frame.render_widget(
            Paragraph::new(header::turn_strip(app, area.width, started)),
            row,
        );
    }
}

pub(super) use super::status_line::model_alias;
pub(crate) use crate::ui::number::compact as compact_count;

/// Keys that act on the draft, at the bottom right of the composer: while a
/// turn runs, Enter steers it and Tab queues the draft for later.
/// One visual row of the draft, with each `[image N]` mark in amber. A mark
/// whose image cannot go turns fault red; the chosen attachment's mark is
/// underlined while the tray has focus, so you see what goes with it.
fn draft_row(app: &App<'_>, row: &str) -> Line<'static> {
    let blocked = app.blocked_attachments();
    let chosen_mark = app.tray_focus.as_ref().and_then(|focus| {
        app.tray
            .items
            .get(focus.selected)
            .filter(|attachment| attachment.image().is_some())
            .map(|_| focus.selected + 1)
    });
    let mut line = Line::default();
    let mut rest = row;
    while let Some(mark) = attachments::marks(rest).first().copied() {
        if mark.start > 0 {
            line.spans.push(Span::raw(rest[..mark.start].to_owned()));
        }
        let fault = blocked.iter().any(|(index, _)| *index + 1 == mark.number);
        let mut style = if fault {
            surface::fault()
        } else {
            surface::accent_plain()
        };
        if chosen_mark == Some(mark.number) {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        line.spans
            .push(Span::styled(rest[mark.start..mark.end].to_owned(), style));
        rest = &rest[mark.end..];
    }
    line.spans.push(Span::raw(rest.to_owned()));
    line
}

fn composer_hints(frame: &mut Frame<'_>, app: &App<'_>, composer: Rect) {
    if composer.height < 3 || composer.width < 40 || app.mentions.query.is_some() {
        return;
    }
    if app.slash_open() {
        let summary = app.command_menu().summary();
        let width = display_width(&summary) as u16;
        if width + 4 <= composer.width {
            frame.render_widget(
                Paragraph::new(Span::styled(summary, surface::quiet())),
                Rect::new(
                    composer.right() - width - 1,
                    composer.bottom() - 1,
                    width,
                    1,
                ),
            );
        }
        return;
    }
    let steer = app.is_turn()
        && !app.has_attachments()
        && app
            .client
            .as_ref()
            .is_some_and(|client| client.supports_steering);
    let keys = match (app.is_turn(), steer, app.composer.text().is_empty()) {
        (true, true, false) => Keys::new(&[("⏎", "steer"), ("⇥", "queue")]),
        (true, false, false) => Keys::new(&[("⇥", "queue")]),
        (true, _, true) => Keys::new(&[("esc", "interrupt")]),
        (false, _, _) => Keys::new(&[("@", "file"), ("/", "commands")]),
    };
    let line = keys.line();
    let width = line.width() as u16;
    if width + 4 > composer.width {
        return;
    }
    let row = Rect::new(
        composer.right() - width - 2,
        composer.bottom() - 1,
        width,
        1,
    );
    frame.render_widget(Paragraph::new(line), row);
}

/// The rest of the selected command after what has been typed, in dim text
/// at the cursor, so Tab's result shows before it is pressed.
fn ghost_completion(frame: &mut Frame<'_>, app: &App<'_>, caret: (usize, usize)) {
    let draft = app.composer.text();
    let Some(rest) = app.command_menu().completion(app.slash_selected, draft) else {
        return;
    };
    let editor = app.composer_area;
    let x = editor.x + caret.1 as u16;
    let y = editor.y + caret.0 as u16;
    if caret.0 > 0 || x >= editor.right() || y >= editor.bottom() {
        return;
    }
    let width = (editor.right() - x).min(display_width(rest) as u16);
    frame.render_widget(
        Paragraph::new(Span::styled(rest, surface::dim())),
        Rect::new(x, y, width, 1),
    );
}

/// A panel area sized for the old dialog chrome: one title row over the body.
pub(super) fn panel_at_bottom(screen: Rect, height: u16) -> Rect {
    ui::pane::at_bottom(screen, height + 1)
}

/// Frame a panel and return its body. Key hints go to the footer row.
pub(super) fn dialog(frame: &mut Frame<'_>, area: Rect, title: &str, footer: &str) -> Rect {
    Pane::new(title)
        .keys(Keys::parse(footer))
        .render(frame, area)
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

/// An attachment opened from the tray: its lines in a panel, under a title,
/// with the keys that close it.
fn preview(frame: &mut Frame<'_>, title: &str, lines: &[Line<'static>]) {
    let height = lines.len().clamp(1, 12) as u16 + 3;
    let area = panel_at_bottom(frame.area(), height);
    let inner = dialog(frame, area, title, "⏎ Close · Esc Close");
    frame.render_widget(
        Paragraph::new(lines.to_vec()).wrap(Wrap { trim: false }),
        inner,
    );
}
