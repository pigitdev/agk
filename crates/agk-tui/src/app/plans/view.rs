use std::time::Duration;

use agenkitty_core::plan::{Plan, PlanRunStatus, PlanState, RunState, TaskStatus};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::selection::{Lines, RowCopy, Selector};
use crate::surface::{self, Rgb};
use crate::text::{lines::prefix_lines, safe_text, width::display_width, wrapping::word_wrap_line};
use crate::transcript::markdown;
use crate::ui::section::pad_between;

use super::click::PaneClick;
use super::eval_view::TaskPick;
use super::progress::NoteCursor;
use super::state::{DocView, PaneTab, PlanPane, PlanViewTab, is_draft};
use super::store::{PlanEntry, PlanListStatus};

/// What clicking a part of the pane does, by where it was drawn.
type Hits = Vec<(Rect, PaneClick)>;

/// A click target inside a document line, before scrolling places it.
pub(super) struct DocTarget {
    pub line: usize,
    pub x: usize,
    pub width: usize,
    pub click: PaneClick,
}

/// Plan diamond glyph colour (`#C9A5F5` from BOARD.md).
const PLAN_GLYPH_DARK: Rgb = (0xC9, 0xA5, 0xF5);
/// Not-started task square (`#4A4C52` from BOARD.md).
pub(super) const TASK_PENDING_DARK: Rgb = (0x4A, 0x4C, 0x52);
/// Running state square (`#5ED9E6` from BOARD.md).
const RUNNING_SQUARE: Rgb = (0x5E, 0xD9, 0xE6);

/// Group colours from RFC-122 and BOARD.md (cycles for groups beyond E).
const GROUP_COLORS: [Rgb; 5] = [
    (0xC4, 0xA4, 0xFE), // A
    (0x5E, 0xD9, 0xE6), // B
    (0xFE, 0xA6, 0x68), // C
    (0xF3, 0x87, 0xC7), // D
    (0xBC, 0xE1, 0x77), // E
];

pub(super) const SPINNER_FRAMES: [char; 8] = ['⣾', '⣽', '⣻', '⢿', '⡿', '⣟', '⣯', '⣷'];

pub(crate) fn plan_glyph_style() -> Style {
    if !surface::color_enabled() {
        return Style::default();
    }
    if surface::light_background() {
        Style::new().fg(surface::rgb(surface::palette().syntax.keyword))
    } else {
        Style::new().fg(surface::rgb(PLAN_GLYPH_DARK))
    }
}

pub(crate) fn group_style(letter: char) -> Style {
    if !surface::color_enabled() {
        return Style::default();
    }
    let idx = if letter.is_ascii_uppercase() {
        usize::from(letter as u8 - b'A') % GROUP_COLORS.len()
    } else {
        0
    };
    let color = GROUP_COLORS[idx];
    if surface::light_background() {
        // Darken slightly on light backgrounds for legibility.
        let bg = surface::palette().foreground;
        Style::new().fg(surface::rgb(surface::blend(color, bg, 0.55)))
    } else {
        Style::new().fg(surface::rgb(color))
    }
}

fn task_square_style(status: TaskStatus) -> Style {
    match status {
        TaskStatus::Pending => {
            if !surface::color_enabled() || surface::light_background() {
                surface::dim()
            } else {
                Style::new().fg(surface::rgb(TASK_PENDING_DARK))
            }
        }
        TaskStatus::Taken => surface::ok(),
        TaskStatus::Dropped => surface::dim(),
    }
}

/// The square of a plan at work, which blinks.
pub(crate) fn running_square_style() -> Style {
    if surface::color_enabled() {
        super::blink::blinking(Style::new().fg(surface::rgb(RUNNING_SQUARE)))
    } else {
        Style::default()
    }
}

fn list_status_styles(status: PlanListStatus) -> (Style, Style) {
    match status {
        PlanListStatus::NeedsYou => (surface::accent_plain(), surface::accent_plain()),
        PlanListStatus::Failed => (surface::fault(), surface::fault()),
        PlanListStatus::Running => (running_square_style(), surface::quiet()),
        PlanListStatus::Done => (surface::ok(), surface::quiet()),
        PlanListStatus::Paused | PlanListStatus::NotStarted | PlanListStatus::Stopped => {
            (surface::line(), surface::quiet())
        }
    }
}

/// Draw the 1-column full-height vertical divider between the main conversation
/// and the side pane. It lights up while the pointer is on it or dragging it.
pub(crate) fn render_divider(frame: &mut Frame<'_>, area: Rect, lit: bool) {
    let style = if lit {
        surface::accent_plain()
    } else {
        surface::line()
    };
    let buf = frame.buffer_mut();
    for y in area.top()..area.bottom() {
        if let Some(cell) = buf.cell_mut((area.x, y)) {
            cell.set_symbol("│").set_style(style);
        }
    }
}

/// Render the plan side pane into `area`.
pub(crate) fn render(
    frame: &mut Frame<'_>,
    pane: &mut PlanPane,
    area: Rect,
    split: bool,
    main_busy: bool,
) {
    pane.hits.clear();
    pane.tab_strip = Rect::ZERO;
    if area.width < 4 || area.height < 3 {
        return;
    }
    frame.render_widget(Block::default().style(surface::screen_style()), area);

    let tab_area = Rect::new(area.x, area.y, area.width, 1);
    let footer_area = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    let body_area = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(2),
    );

    pane.tab_strip = tab_area;
    let mut hits = render_tab_strip(frame, pane, tab_area);

    let active_kind = pane.active().cloned();
    match active_kind {
        Some(PaneTab::List { selected }) => {
            render_list(frame, &pane.entries, selected, body_area, &mut hits);
            render_footer(
                frame,
                FooterMode::List,
                pane.zoomed,
                split,
                main_busy,
                footer_area,
                &mut hits,
            );
        }
        Some(PaneTab::Recipes { file, mut scroll }) => {
            super::recipes::render_recipes(frame, &file, &mut scroll, body_area);
            let missing = matches!(file, super::recipes::RecipesFile::Missing);
            if let Some(PaneTab::Recipes { scroll: kept, .. }) = pane.tabs.get_mut(pane.active_tab)
            {
                *kept = scroll;
            }
            render_footer(
                frame,
                FooterMode::Recipes { missing },
                pane.zoomed,
                split,
                main_busy,
                footer_area,
                &mut hits,
            );
        }
        Some(PaneTab::Ships { selected }) => {
            super::ships::render_ships(frame, &pane.ships, selected, body_area, &mut hits);
            render_footer(
                frame,
                FooterMode::Ship(vec![("↑↓", "choose"), ("⏎", "open"), ("x", "close")]),
                pane.zoomed,
                split,
                main_busy,
                footer_area,
                &mut hits,
            );
        }
        Some(PaneTab::Ship(mut tab)) => {
            let mut body_area = body_area;
            if let Some(words) = &tab.reply
                && body_area.height > super::adding::ADD_ROWS
            {
                body_area.height -= super::adding::ADD_ROWS;
                let line = Rect::new(
                    body_area.x,
                    body_area.bottom(),
                    body_area.width,
                    super::adding::ADD_ROWS,
                );
                super::adding::render_line(frame, " SEND IT BACK".to_owned(), words, line);
            }
            super::ships::render_ship(frame, &pane.ships, &mut tab, body_area, &mut hits);
            render_footer(
                frame,
                FooterMode::Ship(pane.ship_hints(&tab)),
                pane.zoomed,
                split,
                main_busy,
                footer_area,
                &mut hits,
            );
            if let Some(PaneTab::Ship(kept)) = pane.tabs.get_mut(pane.active_tab) {
                kept.scroll = tab.scroll;
            }
        }
        Some(PaneTab::Drafting {
            prompt,
            started_at,
            error,
            ..
        }) => {
            render_drafting(
                frame,
                &prompt,
                started_at.elapsed(),
                error.as_deref(),
                body_area,
            );
            render_footer(
                frame,
                FooterMode::Drafting {
                    has_error: error.is_some(),
                },
                pane.zoomed,
                split,
                main_busy,
                footer_area,
                &mut hits,
            );
        }
        Some(PaneTab::Plan {
            view,
            mut scroll,
            entry,
            slug,
            mut notes,
        }) => {
            let run = pane.runs.get(&slug).cloned();
            let answers = match view {
                PlanViewTab::Doc => entry
                    .content
                    .as_ref()
                    .is_ok_and(|plan| !plan.open_questions.is_empty()),
                PlanViewTab::Run => run.as_ref().is_some_and(|run| !run.cards.is_empty()),
                PlanViewTab::Script => false,
            };
            if pane.shown_agent().is_some()
                && let Some(agent) = pane.agent.as_mut()
            {
                super::agent_view::render_agent(frame, agent, body_area);
                render_footer(
                    frame,
                    FooterMode::Agent { answers },
                    pane.zoomed,
                    split,
                    main_busy,
                    footer_area,
                    &mut hits,
                );
                pane.hits = hits;
                return;
            }
            if pane.shown_eval().is_some()
                && let Some(eval) = pane.eval.as_mut()
            {
                super::eval_view::render_eval(frame, eval, run.as_ref(), body_area);
                render_footer(
                    frame,
                    FooterMode::Eval,
                    pane.zoomed,
                    split,
                    main_busy,
                    footer_area,
                    &mut hits,
                );
                pane.hits = hits;
                return;
            }
            let tab = Some((pane.active_tab, view));
            if pane.doc.tab != tab {
                pane.selector.clear();
            }
            let from_elsewhere = pane.came_from_elsewhere(&slug);
            let add = pane.shown_add().cloned();
            let mut body_area = body_area;
            if let Some(add) = &add
                && body_area.height > super::adding::ADD_ROWS
            {
                body_area.height -= super::adding::ADD_ROWS;
                let line = Rect::new(
                    body_area.x,
                    body_area.bottom(),
                    body_area.width,
                    super::adding::ADD_ROWS,
                );
                super::adding::render_add(frame, add, line);
            }
            pane.doc = render_doc(
                frame,
                &entry,
                view,
                run.as_ref(),
                from_elsewhere,
                &mut scroll,
                &mut notes,
                &mut pane.pick,
                body_area,
                &mut hits,
                &mut pane.selector,
            );
            pane.doc.tab = tab;
            let at_end = notes.at_end;
            let note_keys = (view == PlanViewTab::Doc && !notes.rows.is_empty()).then(|| {
                let task = notes.selected.and_then(|at| {
                    entry
                        .content
                        .as_ref()
                        .ok()
                        .and_then(|plan| plan.progress.get(at))
                        .and_then(super::progress::task_of)
                });
                NoteKeys {
                    picked: notes.selected.is_some(),
                    open: notes.open.is_some(),
                    task,
                    at_end,
                }
            });
            if let Some(PaneTab::Plan {
                scroll: stored_scroll,
                notes: stored_notes,
                ..
            }) = pane.tabs.get_mut(pane.active_tab)
            {
                *stored_scroll = scroll;
                *stored_notes = notes;
            }
            if add.is_some() {
                render_footer(
                    frame,
                    FooterMode::Add,
                    pane.zoomed,
                    split,
                    main_busy,
                    footer_area,
                    &mut hits,
                );
                pane.hits = hits;
                return;
            }
            render_footer(
                frame,
                FooterMode::Plan {
                    view,
                    answers,
                    adds: view == PlanViewTab::Run && super::adding::offers(run.as_ref()),
                    run: run_key(view, run.as_ref().map(|run| run.state)),
                    wait: run
                        .as_ref()
                        .filter(|_| view == PlanViewTab::Run)
                        .and_then(|run| run.moved_task())
                        .map(|task| match task.waits_for {
                            Some(_) => "don't wait",
                            None => "wait instead",
                        }),
                    agents: run
                        .as_ref()
                        .is_some_and(|run| run.tasks.iter().any(|task| task.thread.is_some())),
                    evals: view == PlanViewTab::Run
                        && run.as_ref().is_some_and(|run| {
                            run.tasks
                                .iter()
                                .filter_map(|task| task.eval.as_ref())
                                .any(|eval| eval.now.is_some() || !eval.tries.is_empty())
                        }),
                    stops: view == PlanViewTab::Run
                        && run.as_ref().is_some_and(|run| {
                            matches!(run.state, RunState::Running | RunState::Pausing)
                        }),
                    from_elsewhere,
                    revises: view != PlanViewTab::Run && run.is_none() && is_draft(&entry),
                    notes: note_keys,
                },
                pane.zoomed,
                split,
                main_busy,
                footer_area,
                &mut hits,
            );
        }
        None => {
            render_list(frame, &pane.entries, 0, body_area, &mut hits);
            render_footer(
                frame,
                FooterMode::List,
                pane.zoomed,
                split,
                main_busy,
                footer_area,
                &mut hits,
            );
        }
    }
    pane.hits = hits;
}

fn render_tab_strip(frame: &mut Frame<'_>, pane: &PlanPane, area: Rect) -> Hits {
    let mut hits = Hits::new();
    frame.render_widget(Block::default().style(surface::raised()), area);
    let inner_width = area.width.saturating_sub(2);
    if inner_width == 0 {
        return hits;
    }
    let chevron = if pane.zoomed { "‹" } else { "›" };
    let is_list = matches!(pane.active(), Some(PaneTab::List { .. }) | None);

    let mut right = Vec::new();
    if !is_list {
        right.push(Span::styled("+  ", surface::quiet()));
    }
    right.push(Span::styled(chevron, surface::quiet()));
    let right_width: usize = right.iter().map(Span::width).sum();

    let glyph = match pane.active() {
        Some(PaneTab::Recipes { .. }) => Span::styled("≡", super::recipes::recipes_glyph_style()),
        Some(PaneTab::Ship(_) | PaneTab::Ships { .. }) => {
            Span::styled("⇡", super::ships::glyph_style())
        }
        _ => Span::styled("◇", plan_glyph_style()),
    };
    let mut left = vec![Span::raw(" "), glyph, Span::raw(" ")];
    let title = match pane.active() {
        Some(PaneTab::List { .. }) | None => "Plans".to_owned(),
        Some(PaneTab::Drafting { .. }) => "Drafting plan".to_owned(),
        Some(PaneTab::Recipes { .. }) => super::recipes::TAB_TITLE.to_owned(),
        Some(PaneTab::Ships { .. }) => "Ships".to_owned(),
        Some(PaneTab::Ship(tab)) => pane.ship_title(tab),
        Some(PaneTab::Plan { entry, .. }) => safe_text(&entry.title),
    };
    let close_suffix_width = if is_list { 0 } else { 3 };
    let multi_suffix = if pane.tabs.len() > 1 {
        format!(" ({}/{})", pane.active_tab + 1, pane.tabs.len())
    } else {
        String::new()
    };
    let multi_width = display_width(&multi_suffix);
    let left_used = 3 + close_suffix_width + multi_width + right_width + 2;
    let title_budget = usize::from(area.width).saturating_sub(left_used).max(1);
    let title = surface::fit(&title, title_budget);
    // The tab count steps to the next tab and × closes this one.
    let mut x = 3 + display_width(&title);
    left.push(Span::styled(
        title,
        surface::foreground().add_modifier(Modifier::BOLD),
    ));
    if !multi_suffix.is_empty() {
        hits.push((
            span_rect(area, x, multi_width),
            PaneClick::Key(KeyCode::Char(']')),
        ));
        x += multi_width;
        left.push(Span::styled(multi_suffix, surface::quiet()));
    }
    if !is_list {
        hits.push((
            span_rect(area, x + 1, 3),
            PaneClick::Key(KeyCode::Char('x')),
        ));
        left.push(Span::styled("  ×", surface::quiet()));
    }
    // From the right: the chevron zooms, and + opens the plan list.
    let width = usize::from(area.width);
    hits.push((
        span_rect(area, width.saturating_sub(3), 3),
        PaneClick::Key(KeyCode::Char('z')),
    ));
    if !is_list {
        hits.push((
            span_rect(area, width.saturating_sub(6), 3),
            PaneClick::Key(KeyCode::Char('l')),
        ));
    }
    right.push(Span::raw(" "));
    pad_between(&mut left, right, area.width);
    frame.render_widget(
        Paragraph::new(Line::from(left)).style(surface::raised()),
        area,
    );
    hits
}

/// The cells `x..x + width` of a one-row `area`, clipped to it.
fn span_rect(area: Rect, x: usize, width: usize) -> Rect {
    let x = u16::try_from(x).unwrap_or(u16::MAX).min(area.width);
    let width = u16::try_from(width).unwrap_or(u16::MAX).min(area.width - x);
    Rect::new(area.x + x, area.y, width, 1)
}

fn render_list(
    frame: &mut Frame<'_>,
    entries: &[PlanEntry],
    selected: usize,
    area: Rect,
    hits: &mut Hits,
) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    let inner = usize::from(area.width.saturating_sub(2));
    // Row 1: + New plan  /plan <what to do>
    let new_selected = selected == 0;
    let new_bg = selected_background(new_selected);
    let mut new_row = vec![
        Span::styled(" ", new_bg),
        Span::styled("+", surface::accent_plain().patch(new_bg)),
        Span::styled(" New plan", surface::foreground().patch(new_bg)),
    ];
    let hint = "  /plan <what to do>";
    if 10 + display_width(hint) <= inner {
        new_row.push(Span::styled(hint, surface::quiet().patch(new_bg)));
    }
    lines.push(Line::from(new_row).style(new_bg));

    if entries.is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                surface::fit("No plans in .agenkitty/plans/ yet", inner),
                surface::quiet(),
            ),
        ]));
    } else {
        for (index, entry) in entries.iter().enumerate() {
            let is_selected = index + 1 == selected;
            let (square_style, label_style) = list_status_styles(entry.status);
            let status_text = entry.status.label();
            let status_width = display_width(status_text);
            let name_budget = inner.saturating_sub(status_width + 3).max(1);
            let name = surface::fit(&safe_text(&entry.title), name_budget);

            let row_bg = selected_background(is_selected);
            let name_style = if is_selected {
                surface::foreground()
                    .add_modifier(Modifier::BOLD)
                    .patch(row_bg)
            } else {
                surface::foreground()
            };

            let mut left = vec![
                Span::styled(" ", row_bg),
                Span::styled("▪", square_style.patch(row_bg)),
                Span::styled(" ", row_bg),
                Span::styled(name, name_style),
            ];
            let right = vec![
                Span::styled(status_text, label_style.patch(row_bg)),
                Span::styled(" ", row_bg),
            ];
            pad_between(&mut left, right, area.width);
            lines.push(Line::from(left).style(row_bg));
        }
    }

    // Scroll so the selected row stays on screen; row `n` is line `n`.
    let height = usize::from(area.height);
    let offset = selected.saturating_sub(height.saturating_sub(1));
    let rows = if entries.is_empty() {
        1
    } else {
        entries.len() + 1
    };
    for (line, row) in (offset..rows).take(height).enumerate() {
        let y = area.y + u16::try_from(line).unwrap_or(u16::MAX);
        hits.push((Rect::new(area.x, y, area.width, 1), PaneClick::Row(row)));
    }
    let visible: Vec<_> = lines.into_iter().skip(offset).take(height).collect();
    frame.render_widget(Paragraph::new(visible), area);
}

pub(super) fn selected_background(selected: bool) -> Style {
    if selected && surface::color_enabled() {
        Style::new().bg(surface::rgb(surface::palette().accent_background))
    } else if selected {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    }
}

fn render_drafting(
    frame: &mut Frame<'_>,
    prompt: &str,
    elapsed: Duration,
    error: Option<&str>,
    area: Rect,
) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    let padded = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    let width = usize::from(padded.width);
    let mut lines = Vec::new();
    let state_label = if error.is_some() {
        "Drafting failed"
    } else {
        "Drafting · nothing runs"
    };
    lines.push(state_and_switcher_line(
        state_label,
        PlanViewTab::Doc,
        padded.width,
    ));
    lines.push(Line::default());
    lines.push(Line::styled("PROMPT", surface::quiet()));
    for wrapped in wrap_text(prompt, width) {
        lines.push(Line::styled(wrapped, surface::foreground()));
    }
    lines.push(Line::default());
    if let Some(err) = error {
        lines.push(Line::styled("ERROR", surface::fault()));
        for wrapped in wrap_text(err, width) {
            lines.push(Line::styled(wrapped, surface::fault()));
        }
    } else {
        let spinner = if !surface::motion_reduced() {
            let idx = (elapsed.as_millis() / 100) as usize % SPINNER_FRAMES.len();
            SPINNER_FRAMES[idx]
        } else {
            '⣿'
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{spinner} "), surface::accent_plain()),
            Span::styled(
                surface::fit(
                    "Reading repository and drafting plan…",
                    width.saturating_sub(2),
                ),
                surface::quiet(),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), padded);
}

#[expect(clippy::too_many_arguments)]
fn render_doc(
    frame: &mut Frame<'_>,
    entry: &PlanEntry,
    view: PlanViewTab,
    run: Option<&PlanRunStatus>,
    from_elsewhere: bool,
    scroll: &mut usize,
    notes: &mut NoteCursor,
    pick: &mut TaskPick,
    area: Rect,
    hits: &mut Hits,
    selector: &mut Selector,
) -> DocView {
    if area.height == 0 || area.width < 4 {
        return DocView::default();
    }
    let padded = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    let DocLines {
        lines,
        mut targets,
        copies,
        notes: note_rows,
        picked,
    } = match (&entry.content, view) {
        (_, PlanViewTab::Run) => super::run_view::build_run_lines(
            entry,
            run,
            pick.task,
            padded.width,
            usize::from(padded.height),
        ),
        (_, PlanViewTab::Script) => super::run_view::build_script_lines(entry, run, padded.width),
        (Ok(plan), PlanViewTab::Doc) => {
            build_doc_lines(plan, view, padded.width, from_elsewhere, Some(notes))
        }
        (Err(err), PlanViewTab::Doc) => DocLines {
            lines: build_parse_error_lines(entry, view, err.line, &err.message, padded.width),
            targets: Vec::new(),
            copies: Vec::new(),
            notes: Vec::new(),
            picked: None,
        },
    };
    let height = usize::from(padded.height);
    let max_scroll = lines.len().saturating_sub(height);
    let mut lines = lines;
    if view == PlanViewTab::Doc {
        follow_notes(notes, note_rows, scroll, max_scroll, height);
        // Above the end, the last row holds a way back to the newest note.
        if !notes.at_end && !notes.rows.is_empty() && height > 1 {
            let label = match notes.new_notes() {
                0 => " ↓ newest  End ".to_owned(),
                count => format!(" ↓ {count} new  End "),
            };
            let row = (*scroll + height - 1).min(lines.len().saturating_sub(1));
            let width = usize::from(padded.width);
            let label_width = display_width(&label);
            if let Some(line) = lines.get_mut(row)
                && width > label_width + 2
            {
                let mut kept = fit_spans(line.clone(), width - label_width - 1);
                let used: usize = kept.iter().map(Span::width).sum();
                kept.push(Span::raw(" ".repeat(width - label_width - used)));
                kept.push(Span::styled(label, surface::chip(surface::Tone::Beam)));
                *line = Line::from(kept).style(line.style);
                targets.push(DocTarget {
                    line: row,
                    x: width - label_width,
                    width: label_width,
                    click: PaneClick::Key(KeyCode::End),
                });
            }
        }
    } else {
        if std::mem::take(&mut pick.reveal)
            && let Some(rows) = picked
        {
            if rows.end > *scroll + height {
                *scroll = rows.end - height;
            }
            *scroll = (*scroll).min(rows.start);
        }
        *scroll = (*scroll).min(max_scroll);
    }
    for target in targets {
        let Some(line) = target
            .line
            .checked_sub(*scroll)
            .filter(|line| *line < height)
        else {
            continue;
        };
        let row = Rect::new(
            padded.x,
            padded.y + u16::try_from(line).unwrap_or(u16::MAX),
            padded.width,
            1,
        );
        hits.push((span_rect(row, target.x, target.width), target.click));
    }
    let mut visible: Vec<_> = lines.iter().skip(*scroll).take(height).cloned().collect();
    let rows = Lines {
        lines: &lines,
        copies: &copies,
    };
    selector.draw(&rows, &mut visible, *scroll, surface::selected());
    frame.render_widget(Paragraph::new(visible), padded);
    DocView {
        area: padded,
        first: *scroll,
        max_scroll,
        tab: None,
    }
}

/// The width of "Doc Run Script".
const SWITCHER_WIDTH: usize = 14;

/// Each view's name in the switcher at the end of the first line, where a
/// click shows it.
pub(super) fn switcher_targets(width: u16, targets: &mut Vec<DocTarget>) {
    if let Some(start) = usize::from(width).checked_sub(SWITCHER_WIDTH) {
        for (offset, label, view) in [
            (0, "Doc", PlanViewTab::Doc),
            (4, "Run", PlanViewTab::Run),
            (8, "Script", PlanViewTab::Script),
        ] {
            targets.push(DocTarget {
                line: 0,
                x: start + offset,
                width: label.len(),
                click: PaneClick::View(view),
            });
        }
    }
}

pub(super) fn state_and_switcher_line(
    state_text: &str,
    active: PlanViewTab,
    width: u16,
) -> Line<'static> {
    let tab_style = |tab: PlanViewTab| {
        if tab == active {
            surface::accent_plain().add_modifier(Modifier::UNDERLINED)
        } else {
            surface::dim()
        }
    };
    let switcher = vec![
        Span::styled("Doc", tab_style(PlanViewTab::Doc)),
        Span::raw(" "),
        Span::styled("Run", tab_style(PlanViewTab::Run)),
        Span::raw(" "),
        Span::styled("Script", tab_style(PlanViewTab::Script)),
    ];
    let switcher_width: usize = switcher.iter().map(Span::width).sum();
    let left_budget = usize::from(width).saturating_sub(switcher_width + 1);
    let mut left = vec![Span::styled(
        surface::fit(state_text, left_budget),
        surface::quiet(),
    )];
    pad_between(&mut left, switcher, width);
    Line::from(left)
}

fn build_parse_error_lines(
    entry: &PlanEntry,
    view: PlanViewTab,
    line: usize,
    message: &str,
    width: u16,
) -> Vec<Line<'static>> {
    let w = usize::from(width);
    let mut lines = vec![
        state_and_switcher_line("Invalid plan · cannot start", view, width),
        Line::default(),
        Line::styled("PARSE ERROR", surface::fault()),
    ];
    for wrapped in wrap_text(&format!("Line {line}: {message}"), w) {
        lines.push(Line::styled(wrapped, surface::fault()));
    }
    lines.push(Line::default());
    for wrapped in wrap_text(
        &format!(
            "File: {}. Press e to fix it in $EDITOR.",
            entry.path.display()
        ),
        w,
    ) {
        lines.push(Line::styled(wrapped, surface::quiet()));
    }
    lines
}

/// A plan's rows, where each can be clicked, and how to copy each.
pub(super) struct DocLines {
    pub lines: Vec<Line<'static>>,
    pub targets: Vec<DocTarget>,
    pub copies: Vec<RowCopy>,
    /// Each progress note's rows.
    pub notes: Vec<std::ops::Range<usize>>,
    /// The rows of the task picked in Run.
    pub picked: Option<std::ops::Range<usize>>,
}

/// Markdown rows after a two-cell marker, as copies to put next to them.
fn marked(
    lines: &[Line<'static>],
    copies: &mut Vec<RowCopy>,
    rendered: markdown::Rendered,
) -> Vec<Line<'static>> {
    copies.resize(lines.len(), RowCopy::default());
    copies.extend(markdown::gutter_copies(&rendered.joins));
    rendered.lines
}

/// Keep the doc where the reader put it, bring a picked note into view, and
/// at the end let a new note scroll in and take the pick.
fn follow_notes(
    notes: &mut NoteCursor,
    rows: Vec<std::ops::Range<usize>>,
    scroll: &mut usize,
    max_scroll: usize,
    height: usize,
) {
    // End asks for the very bottom.
    *scroll = (*scroll).min(max_scroll);
    let count = rows.len();
    let before = notes.rows.len();
    notes.rows = rows;
    let seen = *notes.seen.get_or_insert(count);
    // Reading an older note isn't interrupted: only a reader at the end
    // with the newest note, or none, picked follows new notes.
    let on_newest = notes.selected.is_none_or(|at| at + 1 == before);
    if notes.at_end && on_newest && count > before && before > 0 {
        *scroll = max_scroll;
        if notes.selected.is_some() {
            notes.selected = Some(count - 1);
            notes.open = None;
        }
    }
    if notes.selected.is_some_and(|at| at >= count) {
        notes.selected = count.checked_sub(1);
        notes.open = None;
    }
    if std::mem::take(&mut notes.reveal)
        && let Some(range) = notes.selected.and_then(|at| notes.rows.get(at))
    {
        if range.end > *scroll + height {
            *scroll = range.end.saturating_sub(height).min(range.start);
        }
        if range.start < *scroll {
            *scroll = range.start;
        }
    }
    *scroll = (*scroll).min(max_scroll);
    notes.at_end = *scroll >= max_scroll;
    if notes.at_end || seen > count {
        notes.seen = Some(count);
    }
}

fn build_doc_lines(
    plan: &Plan,
    view: PlanViewTab,
    width: u16,
    from_elsewhere: bool,
    cursor: Option<&NoteCursor>,
) -> DocLines {
    let w = usize::from(width);
    let mut targets = Vec::new();
    let mut copies = Vec::new();
    let fm = &plan.front_matter;
    let state_text = match fm.state {
        _ if from_elsewhere => "From elsewhere · hold s",
        PlanState::Planning => "Planning · nothing runs",
        PlanState::Running => "Running",
        PlanState::Paused => "Paused",
        PlanState::Done => "Done",
        PlanState::Stopped => "Stopped",
    };

    let mut lines = Vec::new();
    lines.push(state_and_switcher_line(state_text, view, width));
    switcher_targets(width, &mut targets);

    // Limits block (rows 3–6 in Step A).
    let coord_model = short_model(&fm.coordinator.model);
    lines.push(limit_row(
        "coordinator ",
        &format!("{coord_model} · {}", fm.coordinator.effort),
        w,
    ));

    let workers_models = fm
        .workers
        .models
        .iter()
        .map(|model| short_worker_pattern(model))
        .collect::<Vec<_>>()
        .join(" · ");
    lines.push(limit_row(
        "workers     ",
        &format!("{workers_models} · ≤ {}", fm.workers.effort),
        w,
    ));

    let at_once_line = {
        let mut spans = vec![
            Span::styled("at once     ", surface::quiet()),
            Span::styled(fm.at_once.to_string(), surface::foreground()),
            Span::raw("   "),
            Span::styled("answers ", surface::quiet()),
            Span::styled(fm.answers.display_label(), surface::foreground()),
        ];
        let total: usize = spans.iter().map(Span::width).sum();
        if total > w {
            spans = vec![
                Span::styled("at once     ", surface::quiet()),
                Span::styled(
                    surface::fit(
                        &format!("{} · {}", fm.at_once, fm.answers.display_label()),
                        w.saturating_sub(12),
                    ),
                    surface::foreground(),
                ),
            ];
        }
        Line::from(spans)
    };
    lines.push(at_once_line);

    if let Some(budget) = fm.budget {
        lines.push(limit_row("budget      ", &format!("${budget:.2}"), w));
    }
    if !fm.machines.is_empty() {
        lines.push(limit_row("machines    ", &fm.machines.join(" · "), w));
    }

    // GOAL section, in Markdown like the conversation.
    lines.push(Line::default());
    lines.push(Line::styled("GOAL", surface::quiet()));
    copies.resize(lines.len(), RowCopy::default());
    let goal = markdown::render_rows(&safe_text(&plan.goal), w, false);
    copies.extend(goal.joins.iter().map(|&join| RowCopy { gutter: 0, join }));
    lines.extend(goal.lines);

    // TASKS section.
    lines.push(Line::default());
    let group_word = if plan.group_count() == 1 {
        "GROUP"
    } else {
        "GROUPS"
    };
    lines.push(Line::styled(
        format!(
            "TASKS · {} IN {} {group_word}",
            plan.task_count(),
            plan.group_count()
        ),
        surface::quiet(),
    ));
    let judged = plan
        .groups
        .iter()
        .flat_map(|group| &group.tasks)
        .any(|task| !task.evals().is_empty());
    for group in &plan.groups {
        let g_style = group_style(group.letter);
        let desc_budget = w.saturating_sub(3);
        lines.push(Line::from(vec![
            Span::styled(
                group.letter.to_string(),
                g_style.add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                surface::fit(&safe_text(&group.starts_when), desc_budget),
                surface::quiet(),
            ),
        ]));
        for task in &group.tasks {
            let num = task.number.to_string();
            let prefix_width = 4 + num.len() + 1; // "▌ ▪ <n> "
            let title_budget = w.saturating_sub(prefix_width).max(1);
            let mut spans = vec![
                Span::styled("▌", g_style),
                Span::raw(" "),
                Span::styled("▪", task_square_style(task.status)),
                Span::raw(" "),
                Span::styled(num, surface::quiet()),
                Span::raw(" "),
            ];
            spans.extend(fit_spans(inline_markdown(&task.title), title_budget));
            lines.push(Line::from(spans));
            let commands = task.evals();
            if commands.is_empty() && judged {
                lines.push(Line::from(vec![
                    Span::styled("▌", g_style),
                    Span::styled("     no eval", surface::dim()),
                ]));
            }
            // Whole, however long: Start agrees to run them.
            for command in commands {
                let rows = wrap_text(&safe_text(&command), w.saturating_sub(11).max(1));
                for (index, row) in rows.into_iter().enumerate() {
                    let label = if index == 0 {
                        "     eval "
                    } else {
                        "          "
                    };
                    lines.push(Line::from(vec![
                        Span::styled("▌", g_style),
                        Span::styled(label, super::eval_view::eval_style()),
                        Span::styled(row, surface::quiet()),
                    ]));
                }
            }
        }
    }

    // OPEN QUESTION(S) section.
    if !plan.open_questions.is_empty() {
        lines.push(Line::default());
        let heading = if plan.open_questions.len() == 1 {
            "OPEN QUESTION"
        } else {
            "OPEN QUESTIONS"
        };
        lines.push(Line::styled(heading, surface::quiet()));
        for (question_index, question) in plan.open_questions.iter().enumerate() {
            let rendered = markdown::render_rows(
                &safe_text(&question.question),
                w.saturating_sub(2).max(1),
                false,
            );
            lines.extend(prefix_lines(
                marked(&lines, &mut copies, rendered),
                Span::styled("? ", surface::accent_plain()),
                Span::raw("  "),
            ));
            // Render numbered choices compactly on one row if they fit, else
            // one per row. Each choice answers its question when clicked.
            let choices: Vec<_> = question
                .choices
                .iter()
                .map(|choice| (choice.number, inline_markdown(&choice.text)))
                .collect();
            let inline_len: usize = 2 + choices
                .iter()
                .enumerate()
                .map(|(i, (number, text))| {
                    (if i > 0 { 3 } else { 0 }) + number.to_string().len() + 1 + text.width()
                })
                .sum::<usize>();
            let answer = |choice| PaneClick::Answer {
                question: question_index,
                choice,
            };
            if inline_len <= w {
                let mut spans = vec![Span::raw("  ")];
                let mut x = 2;
                for (i, (number, text)) in choices.into_iter().enumerate() {
                    if i > 0 {
                        spans.push(Span::raw("   "));
                        x += 3;
                    }
                    let num = number.to_string();
                    let width = num.len() + 1 + text.width();
                    targets.push(DocTarget {
                        line: lines.len(),
                        x,
                        width,
                        click: answer(number),
                    });
                    x += width;
                    spans.push(Span::styled(num, surface::accent_plain()));
                    spans.push(Span::raw(" "));
                    spans.extend(text.spans);
                }
                lines.push(Line::from(spans));
            } else {
                for (number, text) in choices {
                    let num = number.to_string();
                    let choice_budget = w.saturating_sub(3 + num.len()).max(1);
                    targets.push(DocTarget {
                        line: lines.len(),
                        x: 2,
                        width: w.saturating_sub(2),
                        click: answer(number),
                    });
                    let mut spans = vec![
                        Span::raw("  "),
                        Span::styled(num, surface::accent_plain()),
                        Span::raw(" "),
                    ];
                    spans.extend(fit_spans(text, choice_budget));
                    lines.push(Line::from(spans));
                }
            }
        }
    }

    // DECISIONS section.
    if !plan.decisions.is_empty() {
        lines.push(Line::default());
        lines.push(Line::styled("DECISIONS", surface::quiet()));
        for decision in &plan.decisions {
            let mut text = String::new();
            if let Some(time) = &decision.time {
                text.push_str(time);
                text.push(' ');
            }
            if let Some(author) = &decision.author {
                text.push_str(author);
                text.push_str(": ");
            }
            text.push_str(&decision.text);
            let rendered =
                markdown::render_rows(&safe_text(&text), w.saturating_sub(2).max(1), false);
            lines.extend(prefix_lines(
                marked(&lines, &mut copies, rendered),
                Span::styled("· ", surface::quiet()),
                Span::raw("  "),
            ));
        }
    }

    // PROGRESS section (board 19).
    let mut notes = Vec::new();
    if !plan.progress.is_empty() {
        lines.push(Line::default());
        let at = lines.len();
        let section = super::progress::section(plan, w, cursor);
        notes = section
            .notes
            .into_iter()
            .map(|rows| rows.start + at..rows.end + at)
            .collect();
        lines.extend(section.lines);
    }

    copies.resize(lines.len(), RowCopy::default());
    DocLines {
        lines,
        targets,
        copies,
        picked: None,
        notes,
    }
}

/// One line of inline Markdown, styled like the conversation.
pub(super) fn inline_markdown(text: &str) -> Line<'static> {
    markdown::render_inline(&safe_text(text))
}

/// Keep the spans of `line` that fit in `cells`, ending with `…` when cut.
pub(super) fn fit_spans(line: Line<'static>, cells: usize) -> Vec<Span<'static>> {
    if line.width() <= cells {
        return line.spans;
    }
    let mut room = cells.saturating_sub(1);
    let mut kept = Vec::new();
    let mut last_style = Style::default();
    for span in line.spans {
        last_style = span.style;
        let mut text = String::new();
        for glyph in span.content.graphemes(true) {
            let width = display_width(glyph);
            if width > room {
                room = 0;
                break;
            }
            room -= width;
            text.push_str(glyph);
        }
        if !text.is_empty() {
            kept.push(Span::styled(text, span.style));
        }
        if room == 0 {
            break;
        }
    }
    if cells > 0 {
        kept.push(Span::styled("…", last_style));
    }
    kept
}

fn limit_row(label: &str, value: &str, width: usize) -> Line<'static> {
    let label_width = display_width(label);
    let value_budget = width.saturating_sub(label_width).max(1);
    Line::from(vec![
        Span::styled(label.to_owned(), surface::quiet()),
        Span::styled(
            surface::fit(&safe_text(value), value_budget),
            surface::foreground(),
        ),
    ])
}

fn short_model(model: &str) -> &str {
    model.split_once('/').map_or(model, |(_, alias)| alias)
}

fn short_worker_pattern(pattern: &str) -> &str {
    pattern.strip_suffix("/*").unwrap_or(pattern)
}

pub(super) fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    word_wrap_line(&Line::raw(safe_text(text)), width)
        .into_iter()
        .map(|line| line.to_string())
        .collect()
}

enum FooterMode {
    List,
    Drafting {
        has_error: bool,
    },
    Plan {
        view: PlanViewTab,
        /// Whether `1`–`9` answer something in this view.
        answers: bool,
        /// What `s` or `p` does here, if anything.
        run: Option<(&'static str, &'static str)>,
        /// What `w` does here, if anything.
        wait: Option<&'static str>,
        /// Whether an agent has started, for `⏎` in Run.
        agents: bool,
        /// Whether an eval has run, for `o` in Run.
        evals: bool,
        /// Whether `a` adds a task here.
        adds: bool,
        /// Whether `S` stops the run here.
        stops: bool,
        /// The plan came from elsewhere, so `s` is held to start it.
        from_elsewhere: bool,
        /// Whether `r` plans on with the draft.
        revises: bool,
        /// The keys of the plan's progress notes, when it has some.
        notes: Option<NoteKeys>,
    },
    /// The keys a ship, or the list of ships, has now.
    Ship(Vec<(&'static str, &'static str)>),
    /// The line a new task is written on.
    Add,
    Recipes {
        missing: bool,
    },
    /// The output of a task's eval, over the Run view.
    Eval,
    /// One of the run's agents, over its Run view.
    Agent {
        answers: bool,
    },
}

/// What the footer says while the doc follows new notes.
const AT_THE_END: &str = "at the end ";

/// What the progress notes' keys do in the footer.
#[derive(Clone, Copy)]
struct NoteKeys {
    /// A note is picked.
    picked: bool,
    /// The picked note is open.
    open: bool,
    /// The task the picked note is about.
    task: Option<u32>,
    /// The doc is at its end, following new notes.
    at_end: bool,
}

/// The run key a view offers: `s` starts in Doc and Script, `p` pauses or
/// carries on in Run.
fn run_key(view: PlanViewTab, state: Option<RunState>) -> Option<(&'static str, &'static str)> {
    match (view, state) {
        (_, Some(RunState::Done)) => None,
        (PlanViewTab::Run, Some(RunState::Running)) => Some(("p", "pause")),
        (PlanViewTab::Run, Some(RunState::Paused | RunState::Stopped | RunState::Failed)) => {
            Some(("p", "resume"))
        }
        (PlanViewTab::Run, _) => None,
        (_, Some(RunState::Running | RunState::Pausing)) => None,
        (_, Some(RunState::Paused | RunState::Stopped | RunState::Failed)) => Some(("s", "resume")),
        (_, None) => Some(("s", "start")),
    }
}

fn render_footer(
    frame: &mut Frame<'_>,
    mode: FooterMode,
    zoomed: bool,
    split: bool,
    main_busy: bool,
    area: Rect,
    hits: &mut Hits,
) {
    let inner = usize::from(area.width.saturating_sub(2));
    if inner == 0 {
        return;
    }
    let narrow = !split && !zoomed;
    let switch_label = if narrow { "conversation" } else { "main" };
    let narrow_state = narrow.then_some(if main_busy { " (busy)" } else { " (idle)" });

    let note_keys = match &mode {
        FooterMode::Plan { notes, .. } => *notes,
        _ => None,
    };
    let task_label = note_keys
        .and_then(|keys| keys.task)
        .map(|task| format!("task {task}"))
        .unwrap_or_default();
    let mut items: Vec<(&str, &str)> = match mode {
        FooterMode::List => vec![
            ("↑↓", "choose"),
            ("⏎", "open"),
            ("n", "new"),
            ("r", "revise"),
            ("d", "delete"),
            ("^/", switch_label),
        ],
        FooterMode::Drafting { has_error: true } => {
            vec![("r", "retry"), ("x", "let go"), ("^/", switch_label)]
        }
        FooterMode::Drafting { has_error: false } => vec![("^/", switch_label)],
        FooterMode::Recipes { missing } => {
            let mut keys = if missing {
                vec![("⏎", "ask Snout")]
            } else {
                vec![("e", "edit in $EDITOR")]
            };
            keys.extend([
                ("z", if zoomed { "back beside" } else { "wide" }),
                ("^/", switch_label),
            ]);
            keys
        }
        FooterMode::Ship(mut keys) => {
            if zoomed {
                keys.push(("z", "back beside"));
            }
            keys.push(("^/", switch_label));
            keys
        }
        FooterMode::Add => vec![("⏎", "draft it"), ("esc", "close"), ("^/", switch_label)],
        FooterMode::Eval => vec![
            ("↑↓", "scroll"),
            ("←→", "try"),
            ("c", "copy"),
            ("esc", "tasks"),
            ("^/", switch_label),
        ],
        FooterMode::Agent { answers } => {
            let mut keys = Vec::new();
            if answers {
                keys.push(("1-9", "answer"));
            }
            keys.extend([("esc", "back"), ("r", "refresh"), ("^/", switch_label)]);
            keys
        }
        FooterMode::Plan {
            view,
            answers,
            run,
            wait,
            agents,
            evals,
            adds,
            stops,
            from_elsewhere,
            revises,
            notes,
        } => {
            let mut keys = Vec::new();
            if let Some(notes) = notes {
                keys.push(("↑↓", "note"));
                if notes.picked {
                    keys.push(("⏎", if notes.open { "fold" } else { "open" }));
                }
                if notes.task.is_some() {
                    keys.push(("t", task_label.as_str()));
                }
                if notes.picked {
                    keys.push(("c", "copy"));
                }
                if !notes.at_end {
                    keys.push(("End", "newest"));
                }
            }
            if answers {
                keys.push(("1-9", "answer"));
            }
            keys.extend(wait.map(|label| ("w", label)));
            keys.extend(run.map(|(key, label)| match key {
                "s" if from_elsewhere => ("hold s", label),
                _ => (key, label),
            }));
            if revises {
                keys.push(("r", "revise"));
            }
            if stops {
                keys.push(("S", "stop"));
            }
            if agents && view == PlanViewTab::Run {
                keys.push(("⏎", "agent"));
            }
            if evals {
                keys.push(("o", "output"));
            }
            if adds {
                keys.push(("a", "add task"));
            }
            keys.push(("⇥", "view"));
            if view != PlanViewTab::Run {
                keys.push(("e", "edit"));
            }
            if zoomed {
                keys.push(("z", "back beside"));
            }
            keys.push(("^/", switch_label));
            keys
        }
    };

    // Drop middle hints if the pane is too narrow, keeping `^/ ...` at the end
    // and room for "at the end".
    let reserve = if note_keys.is_some_and(|keys| keys.at_end) {
        display_width(AT_THE_END) + 2
    } else {
        0
    };
    while items.len() > 1 && footer_width(&items, narrow_state) + reserve > inner {
        if items.len() > 2 {
            items.remove(items.len() - 2);
        } else {
            items.remove(0);
        }
    }

    let mut spans = vec![Span::raw(" ")];
    let mut x = 1;
    for (idx, (key, label)) in items.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw("  "));
            x += 2;
        }
        let width = display_width(key) + 1 + display_width(label);
        if let Some(click) = footer_click(key) {
            hits.push((span_rect(area, x, width), click));
        }
        x += width;
        spans.push(Span::styled((*key).to_owned(), surface::foreground()));
        spans.push(Span::styled(format!(" {label}"), surface::quiet()));
    }
    if let Some(state) = narrow_state {
        let used: usize = spans.iter().map(Span::width).sum();
        if used + display_width(state) <= usize::from(area.width) {
            spans.push(Span::styled(state.to_owned(), surface::dim()));
        }
    }
    // Following new notes, the footer says so at its end.
    if note_keys.is_some_and(|keys| keys.at_end) {
        let end = AT_THE_END;
        let used: usize = spans.iter().map(Span::width).sum();
        let width = usize::from(area.width);
        if used + display_width(end) + 2 <= width {
            spans.push(Span::raw(" ".repeat(width - used - display_width(end))));
            spans.push(Span::styled(end, surface::quiet()));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// What clicking a footer key does: the same as pressing it. Keys that stand
/// for a range, such as `1-9`, have nothing to click.
fn footer_click(key: &str) -> Option<PaneClick> {
    let code = match key {
        "⏎" => KeyCode::Enter,
        "⇥" => KeyCode::Tab,
        "End" => KeyCode::End,
        "esc" => KeyCode::Esc,
        "^/" => return Some(PaneClick::FocusMain),
        key => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(char), None) if char.is_ascii_alphabetic() => KeyCode::Char(char),
                _ => return None,
            }
        }
    };
    Some(PaneClick::Key(code))
}

fn footer_width(items: &[(&str, &str)], narrow_state: Option<&str>) -> usize {
    let base: usize = items
        .iter()
        .enumerate()
        .map(|(i, (k, l))| (if i > 0 { 2 } else { 0 }) + display_width(k) + 1 + display_width(l))
        .sum();
    base + narrow_state.map_or(0, display_width)
}
