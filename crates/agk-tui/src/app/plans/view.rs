use std::time::Duration;

use agenkitty_core::plan::{Plan, PlanState, TaskStatus};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use crate::surface::{self, Rgb};
use crate::text::{safe_text, width::display_width, wrapping::word_wrap_line};
use crate::ui::section::pad_between;

use super::state::{PaneTab, PlanPane, PlanViewTab};
use super::store::{PlanEntry, PlanListStatus};

/// Plan diamond glyph colour (`#C9A5F5` from BOARD.md).
const PLAN_GLYPH_DARK: Rgb = (0xC9, 0xA5, 0xF5);
/// Not-started task square (`#4A4C52` from BOARD.md).
const TASK_PENDING_DARK: Rgb = (0x4A, 0x4C, 0x52);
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

const SPINNER_FRAMES: [char; 8] = ['⣾', '⣽', '⣻', '⢿', '⡿', '⣟', '⣯', '⣷'];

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

fn group_style(letter: char) -> Style {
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

fn list_status_styles(status: PlanListStatus) -> (Style, Style) {
    match status {
        PlanListStatus::NeedsYou => (surface::accent_plain(), surface::accent_plain()),
        PlanListStatus::Failed => (surface::fault(), surface::fault()),
        PlanListStatus::Running => {
            let square = if surface::color_enabled() {
                Style::new().fg(surface::rgb(RUNNING_SQUARE))
            } else {
                Style::default()
            };
            (square, surface::quiet())
        }
        PlanListStatus::Done => (surface::ok(), surface::quiet()),
        PlanListStatus::Paused | PlanListStatus::NotStarted | PlanListStatus::Stopped => {
            (surface::line(), surface::quiet())
        }
    }
}

/// Draw the 1-column full-height vertical divider between the main conversation
/// and the side pane.
pub(crate) fn render_divider(frame: &mut Frame<'_>, area: Rect) {
    let style = surface::line();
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

    render_tab_strip(frame, pane, tab_area);

    let active_kind = pane.active().cloned();
    match active_kind {
        Some(PaneTab::List { selected }) => {
            render_list(frame, &pane.entries, selected, body_area);
            render_footer(
                frame,
                FooterMode::List,
                pane.zoomed,
                split,
                main_busy,
                footer_area,
            );
        }
        Some(PaneTab::Drafting {
            prompt,
            started_at,
            error,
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
            );
        }
        Some(PaneTab::Plan {
            view,
            mut scroll,
            entry,
            ..
        }) => {
            let has_questions = entry
                .content
                .as_ref()
                .is_ok_and(|plan| !plan.open_questions.is_empty());
            render_doc(frame, &entry, view, &mut scroll, body_area);
            if let Some(PaneTab::Plan {
                scroll: stored_scroll,
                ..
            }) = pane.tabs.get_mut(pane.active_tab)
            {
                *stored_scroll = scroll;
            }
            render_footer(
                frame,
                FooterMode::Doc { has_questions },
                pane.zoomed,
                split,
                main_busy,
                footer_area,
            );
        }
        None => {
            render_list(frame, &pane.entries, 0, body_area);
            render_footer(
                frame,
                FooterMode::List,
                pane.zoomed,
                split,
                main_busy,
                footer_area,
            );
        }
    }
}

fn render_tab_strip(frame: &mut Frame<'_>, pane: &PlanPane, area: Rect) {
    frame.render_widget(Block::default().style(surface::raised()), area);
    let inner_width = area.width.saturating_sub(2);
    if inner_width == 0 {
        return;
    }
    let chevron = if pane.zoomed { "‹" } else { "›" };
    let is_list = matches!(pane.active(), Some(PaneTab::List { .. }) | None);

    let mut right = Vec::new();
    if !is_list {
        right.push(Span::styled("+  ", surface::quiet()));
    }
    right.push(Span::styled(chevron, surface::quiet()));
    let right_width: usize = right.iter().map(Span::width).sum();

    let mut left = vec![
        Span::raw(" "),
        Span::styled("◇", plan_glyph_style()),
        Span::raw(" "),
    ];
    let title = match pane.active() {
        Some(PaneTab::List { .. }) | None => "Plans".to_owned(),
        Some(PaneTab::Drafting { .. }) => "Drafting plan".to_owned(),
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
    left.push(Span::styled(
        surface::fit(&title, title_budget),
        surface::foreground().add_modifier(Modifier::BOLD),
    ));
    if !multi_suffix.is_empty() {
        left.push(Span::styled(multi_suffix, surface::quiet()));
    }
    if !is_list {
        left.push(Span::styled("  ×", surface::quiet()));
    }
    right.push(Span::raw(" "));
    pad_between(&mut left, right, area.width);
    frame.render_widget(
        Paragraph::new(Line::from(left)).style(surface::raised()),
        area,
    );
}

fn render_list(frame: &mut Frame<'_>, entries: &[PlanEntry], selected: usize, area: Rect) {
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
    let visible: Vec<_> = lines.into_iter().skip(offset).take(height).collect();
    frame.render_widget(Paragraph::new(visible), area);
}

fn selected_background(selected: bool) -> Style {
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
        let spinner = if surface::color_enabled() {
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

fn render_doc(
    frame: &mut Frame<'_>,
    entry: &PlanEntry,
    view: PlanViewTab,
    scroll: &mut usize,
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
    let lines = match &entry.content {
        Ok(plan) => build_doc_lines(plan, view, padded.width),
        Err(err) => build_parse_error_lines(entry, view, err.line, &err.message, padded.width),
    };
    let height = usize::from(padded.height);
    let max_scroll = lines.len().saturating_sub(height);
    *scroll = (*scroll).min(max_scroll);
    let visible: Vec<_> = lines.into_iter().skip(*scroll).take(height).collect();
    frame.render_widget(Paragraph::new(visible), padded);
}

fn state_and_switcher_line(state_text: &str, active: PlanViewTab, width: u16) -> Line<'static> {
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
        // Not built yet, so never the active view.
        Span::styled("Run", surface::dim()),
        Span::raw(" "),
        Span::styled("Script", surface::dim()),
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

fn build_doc_lines(plan: &Plan, view: PlanViewTab, width: u16) -> Vec<Line<'static>> {
    let w = usize::from(width);
    let fm = &plan.front_matter;
    let state_text = match fm.state {
        PlanState::Planning => "Planning · nothing runs",
        PlanState::Running => "Running",
        PlanState::Paused => "Paused",
        PlanState::Done => "Done",
        PlanState::Stopped => "Stopped",
    };

    let mut lines = Vec::new();
    lines.push(state_and_switcher_line(state_text, view, width));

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

    // GOAL section.
    lines.push(Line::default());
    lines.push(Line::styled("GOAL", surface::quiet()));
    for paragraph_line in plan.goal.lines() {
        if paragraph_line.trim().is_empty() {
            lines.push(Line::default());
        } else {
            for wrapped in wrap_text(paragraph_line, w) {
                lines.push(Line::styled(wrapped, surface::foreground()));
            }
        }
    }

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
            lines.push(Line::from(vec![
                Span::styled("▌", g_style),
                Span::raw(" "),
                Span::styled("▪", task_square_style(task.status)),
                Span::raw(" "),
                Span::styled(num, surface::quiet()),
                Span::raw(" "),
                Span::styled(
                    surface::fit(&safe_text(&task.title), title_budget),
                    surface::foreground(),
                ),
            ]));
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
        for question in &plan.open_questions {
            let q_wrapped = wrap_text(&safe_text(&question.question), w.saturating_sub(2).max(1));
            for (idx, part) in q_wrapped.into_iter().enumerate() {
                if idx == 0 {
                    lines.push(Line::from(vec![
                        Span::styled("? ", surface::accent_plain()),
                        Span::styled(part, surface::foreground()),
                    ]));
                } else {
                    lines.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(part, surface::foreground()),
                    ]));
                }
            }
            // Render numbered choices compactly on one row if they fit, else one per row.
            let inline_len: usize = 2 + question
                .choices
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    (if i > 0 { 3 } else { 0 })
                        + c.number.to_string().len()
                        + 1
                        + display_width(&safe_text(&c.text))
                })
                .sum::<usize>();
            if inline_len <= w {
                let mut spans = vec![Span::raw("  ")];
                for (i, choice) in question.choices.iter().enumerate() {
                    if i > 0 {
                        spans.push(Span::raw("   "));
                    }
                    spans.push(Span::styled(
                        choice.number.to_string(),
                        surface::accent_plain(),
                    ));
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(safe_text(&choice.text), surface::foreground()));
                }
                lines.push(Line::from(spans));
            } else {
                for choice in &question.choices {
                    let num = choice.number.to_string();
                    let choice_budget = w.saturating_sub(3 + num.len()).max(1);
                    lines.push(Line::from(vec![
                        Span::raw("  "),
                        Span::styled(num, surface::accent_plain()),
                        Span::raw(" "),
                        Span::styled(
                            surface::fit(&safe_text(&choice.text), choice_budget),
                            surface::foreground(),
                        ),
                    ]));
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
            for (idx, wrapped) in wrap_text(&safe_text(&text), w.saturating_sub(2).max(1))
                .into_iter()
                .enumerate()
            {
                let prefix = if idx == 0 { "· " } else { "  " };
                lines.push(Line::from(vec![
                    Span::styled(prefix, surface::quiet()),
                    Span::styled(wrapped, surface::foreground()),
                ]));
            }
        }
    }

    // PROGRESS section.
    if !plan.progress.is_empty() {
        lines.push(Line::default());
        lines.push(Line::styled("PROGRESS", surface::quiet()));
        for note in &plan.progress {
            let mut text = String::new();
            if let Some(time) = &note.time {
                text.push_str(time);
                text.push(' ');
            }
            text.push_str(note.kind.as_str());
            text.push_str(&note.rest);
            for wrapped in wrap_text(&safe_text(&text), w) {
                lines.push(Line::styled(wrapped, surface::quiet()));
            }
        }
    }

    lines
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

fn wrap_text(text: &str, width: usize) -> Vec<String> {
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
    Drafting { has_error: bool },
    Doc { has_questions: bool },
}

fn render_footer(
    frame: &mut Frame<'_>,
    mode: FooterMode,
    zoomed: bool,
    split: bool,
    main_busy: bool,
    area: Rect,
) {
    let inner = usize::from(area.width.saturating_sub(2));
    if inner == 0 {
        return;
    }
    let narrow = !split && !zoomed;
    let switch_label = if narrow { "conversation" } else { "main" };
    let narrow_state = narrow.then_some(if main_busy { " (busy)" } else { " (idle)" });

    let mut items: Vec<(&str, &str)> = match mode {
        FooterMode::List => vec![
            ("↑↓", "choose"),
            ("⏎", "open"),
            ("n", "new"),
            ("^/", switch_label),
        ],
        FooterMode::Drafting { has_error: true } => {
            vec![("x", "close"), ("^/", switch_label)]
        }
        FooterMode::Drafting { has_error: false } => vec![("^/", switch_label)],
        FooterMode::Doc { has_questions } => {
            let mut keys = Vec::new();
            if has_questions {
                keys.push(("1-9", "answer"));
            }
            if zoomed {
                keys.push(("s", "start"));
                keys.push(("e", "edit"));
                keys.push(("z", "back beside"));
                keys.push(("^/", switch_label));
            } else {
                keys.push(("s", "start"));
                keys.push(("⇥", "view"));
                keys.push(("e", "edit"));
                keys.push(("^/", switch_label));
            }
            keys
        }
    };

    // Drop middle hints if the pane is too narrow, keeping `^/ ...` at the end.
    while items.len() > 1 && footer_width(&items, narrow_state) > inner {
        if items.len() > 2 {
            items.remove(items.len() - 2);
        } else {
            items.remove(0);
        }
    }

    let mut spans = vec![Span::raw(" ")];
    for (idx, (key, label)) in items.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled((*key).to_owned(), surface::foreground()));
        spans.push(Span::styled(format!(" {label}"), surface::quiet()));
    }
    if let Some(state) = narrow_state {
        let used: usize = spans.iter().map(Span::width).sum();
        if used + display_width(state) <= usize::from(area.width) {
            spans.push(Span::styled(state.to_owned(), surface::dim()));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn footer_width(items: &[(&str, &str)], narrow_state: Option<&str>) -> usize {
    let base: usize = items
        .iter()
        .enumerate()
        .map(|(i, (k, l))| (if i > 0 { 2 } else { 0 }) + display_width(k) + 1 + display_width(l))
        .sum();
    base + narrow_state.map_or(0, display_width)
}
