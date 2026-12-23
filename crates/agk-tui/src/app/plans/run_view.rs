//! The Run and Script views of a plan.
//!
//! Run shows each step of the script in order: a group's letter with one
//! square per task, a line per task, a line per check, and then the cards
//! the run waits on, answered with `1`–`9` or a click.

use std::time::{SystemTime, UNIX_EPOCH};

use agenkitty_core::plan::{
    CheckRunState, PlanRunStatus, RunCard, RunState, RunStep, RunTask, TaskRunState, TaskStatus,
};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use crate::selection::{Join, RowCopy};
use crate::surface;
use crate::text::{safe_text, width::display_width};
use crate::transcript::highlight::code_lines;
use crate::ui::section::pad_between;

use super::click::PaneClick;
use super::state::PlanViewTab;
use super::store::PlanEntry;
use super::view::{
    DocLines, DocTarget, SPINNER_FRAMES, TASK_PENDING_DARK, fit_spans, group_style,
    inline_markdown, state_and_switcher_line, switcher_targets, wrap_text,
};

/// The spinner's frame now: one a tenth of a second, or a still grid when
/// motion is reduced.
pub(super) fn spinner() -> char {
    if surface::motion_reduced() {
        return '⣿';
    }
    let tenths = now_ms() / 100;
    SPINNER_FRAMES[usize::try_from(tenths % SPINNER_FRAMES.len() as u64).unwrap_or_default()]
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

/// "45s", "3m", "1h 20m".
pub(super) fn took(from_ms: u64, to_ms: u64) -> String {
    let seconds = to_ms.saturating_sub(from_ms) / 1000;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
    }
}

pub(super) fn square_style(state: TaskRunState, group: char) -> Style {
    match state {
        TaskRunState::Working | TaskRunState::Checking | TaskRunState::Finished => {
            group_style(group)
        }
        TaskRunState::NeedsYou => surface::accent_plain(),
        TaskRunState::Failed => surface::fault(),
        TaskRunState::Taken => surface::ok(),
        TaskRunState::Dropped => surface::dim(),
        TaskRunState::Waiting => {
            if !surface::color_enabled() || surface::light_background() {
                surface::dim()
            } else {
                Style::new().fg(surface::rgb(TASK_PENDING_DARK))
            }
        }
    }
}

/// A task's square in the list: like [`square_style`], blinking while its
/// agent works.
fn bullet_style(state: TaskRunState, group: char) -> Style {
    let style = square_style(state, group);
    if state == TaskRunState::Working {
        super::blink::blinking(style)
    } else {
        style
    }
}

pub(super) fn letter(group: &str) -> char {
    group.chars().next().unwrap_or('A')
}

fn state_text(run: Option<&PlanRunStatus>, entry: &PlanEntry) -> String {
    let Some(run) = run else {
        return match &entry.content {
            Ok(plan) if !plan.open_questions.is_empty() => {
                "Not started · answer its questions first".to_owned()
            }
            Ok(_) => "Not started · s in Doc starts it".to_owned(),
            Err(_) => "Invalid plan · cannot start".to_owned(),
        };
    };
    let working = run.working();
    match run.state {
        RunState::Running if !run.cards.is_empty() => "Running · needs you".to_owned(),
        RunState::Running if working > 0 => format!("Running · {working} at work"),
        RunState::Running => "Running".to_owned(),
        RunState::Pausing => "Pausing · agents finishing".to_owned(),
        RunState::Paused => "Paused".to_owned(),
        RunState::Done => "Done".to_owned(),
        RunState::Stopped => "Stopped".to_owned(),
        RunState::Failed => "Failed".to_owned(),
    }
}

/// The Run view's rows.
pub(super) fn build_run_lines(
    entry: &PlanEntry,
    run: Option<&PlanRunStatus>,
    picked: Option<u32>,
    width: u16,
    height: usize,
) -> DocLines {
    let w = usize::from(width);
    let mut lines = vec![state_and_switcher_line(
        &state_text(run, entry),
        PlanViewTab::Run,
        width,
    )];
    let mut targets = Vec::new();
    switcher_targets(width, &mut targets);
    let Some(run) = run else {
        // Not run yet: the tasks by group, all waiting.
        if let Ok(plan) = &entry.content {
            lines.push(Line::default());
            for group in &plan.groups {
                let tasks: Vec<RunTask> = group
                    .tasks
                    .iter()
                    .map(|task| RunTask {
                        number: task.number,
                        group: group.letter.to_string(),
                        title: task.title.clone(),
                        model: String::new(),
                        effort: String::new(),
                        state: match task.status {
                            TaskStatus::Taken => TaskRunState::Taken,
                            TaskStatus::Dropped => TaskRunState::Dropped,
                            TaskStatus::Pending => TaskRunState::Waiting,
                        },
                        attempt: 0,
                        started_at_ms: None,
                        finished_at_ms: None,
                        thread: None,
                        note: None,
                        timeline: Vec::new(),
                        machine: None,
                        moved: None,
                        waits_for: None,
                        eval: None,
                    })
                    .collect();
                group_lines(
                    &mut lines,
                    None,
                    None,
                    &group.letter.to_string(),
                    &tasks,
                    None,
                    false,
                    w,
                );
            }
        }
        return finish(lines, targets, None);
    };
    let mut picked_row = picked.map(|task| (task, None));
    if let Some(branch) = &run.branch {
        let tally = run.tally();
        let room = w.saturating_sub(display_width(&tally) + 1);
        let mut row = vec![Span::styled(
            surface::fit(&safe_text(branch), room),
            surface::quiet(),
        )];
        pad_between(&mut row, vec![Span::styled(tally, surface::quiet())], width);
        lines.push(Line::from(row));
    }
    let before = lines.len();
    super::timeline::agent_lines(&mut lines, run, w, now_ms());
    machine_lines(&mut lines, run, w);
    if run.state == RunState::Done {
        super::eval_view::summary_lines(&mut lines, run, w);
    }
    lines.push(Line::default());
    if lines.len() > before + 1 {
        lines.push(Line::styled("TASKS", surface::quiet()));
    }
    // Where the failed check's log goes, once the rest is laid out.
    let mut failed_log = None;
    for (index, step) in run.steps.iter().enumerate() {
        let current = index == run.step && !run.state.is_over();
        match step {
            RunStep::Group { name, commit } => {
                let tasks: Vec<RunTask> = run
                    .tasks
                    .iter()
                    .filter(|task| &task.group == name)
                    .cloned()
                    .collect();
                group_lines(
                    &mut lines,
                    Some(&mut targets),
                    picked_row.as_mut(),
                    name,
                    &tasks,
                    commit.as_deref(),
                    !run.machines.is_empty(),
                    w,
                );
            }
            RunStep::Check {
                command,
                state,
                log,
                fixer,
                machine,
                moved,
            } => {
                if fixer.is_some() {
                    targets.push(DocTarget {
                        line: lines.len(),
                        x: 0,
                        width: w,
                        click: PaneClick::Fixer(index),
                    });
                }
                let place = place_text(
                    machine.as_deref(),
                    moved.is_some(),
                    !run.machines.is_empty(),
                );
                check_lines(&mut lines, command, *state, current, &place, w);
                if *state == CheckRunState::Failed
                    && let Some(log) = log
                {
                    failed_log = Some((lines.len(), log.clone()));
                }
            }
        }
    }
    if let Some(error) = &run.error {
        lines.push(Line::default());
        lines.push(Line::styled("COULD NOT GO ON", surface::fault()));
        for wrapped in wrap_text(&safe_text(error), w) {
            lines.push(Line::styled(wrapped, surface::fault()));
        }
    }
    // Why the run waits on the person, such as a plan its coordinator
    // rewrote.
    if let Some(note) = &run.note {
        lines.push(Line::default());
        lines.push(Line::styled("THE PLAN CHANGED", surface::accent_plain()));
        for wrapped in wrap_text(&safe_text(note), w) {
            lines.push(Line::styled(wrapped, surface::foreground()));
        }
    }
    moved_lines(&mut lines, run, w);
    // A new task's card is its draft, further down.
    let new_task = run.adding.as_ref().and_then(|adding| adding.card);
    let cards = || run.cards.iter().filter(|card| Some(card.id) != new_task);
    if cards().next().is_some() {
        lines.push(Line::default());
        lines.push(Line::styled("NEEDS YOU", surface::accent_plain()));
        for card in cards() {
            card_lines(&mut lines, &mut targets, card, w);
        }
    }
    super::adding::adding_lines(&mut lines, &mut targets, run, w);
    if let Some((at, log)) = failed_log {
        log_lines(&mut lines, &mut targets, at, &log, height, w);
    }
    finish(lines, targets, picked_row.and_then(|(_, row)| row))
}

/// Where work runs, as its line names it: `build-box`, `here`, or `↩ here`
/// when it moved. Empty in a plan that uses no machine.
fn place_text(machine: Option<&str>, moved: bool, machines: bool) -> String {
    let name = match machine {
        Some(machine) => safe_text(machine),
        None if moved || machines => "here".to_owned(),
        None => return String::new(),
    };
    if moved { format!("↩ {name}") } else { name }
}

/// The machines the run has looked at: how many of its tasks each has, and
/// why it takes no work, when it doesn't.
fn machine_lines(lines: &mut Vec<Line<'static>>, run: &PlanRunStatus, w: usize) {
    if run.machines.is_empty() || run.state.is_over() {
        return;
    }
    lines.push(Line::default());
    lines.push(Line::styled("MACHINES", surface::quiet()));
    let here = (None, "this computer".to_owned(), None);
    let machines = run.machines.iter().map(|machine| {
        (
            Some(machine.name.as_str()),
            safe_text(&machine.name),
            machine.problem.as_deref(),
        )
    });
    let rows: Vec<_> = machines.chain(std::iter::once(here)).collect();
    let widest = rows
        .iter()
        .map(|(_, name, _)| display_width(name))
        .max()
        .unwrap_or_default();
    for (machine, name, problem) in rows {
        let tasks = run
            .tasks
            .iter()
            .filter(|task| {
                matches!(task.state, TaskRunState::Working | TaskRunState::NeedsYou)
                    && task.machine.as_deref() == machine
            })
            .count();
        let count = match tasks {
            0 => String::new(),
            1 => "1 task".to_owned(),
            tasks => format!("{tasks} tasks"),
        };
        let gap = " ".repeat(widest - display_width(&name) + 2);
        let mut row = vec![
            Span::styled(name, surface::foreground()),
            Span::styled(format!("{gap}{count}"), surface::quiet()),
        ];
        let style = if problem == Some("offline") {
            surface::fault()
        } else {
            surface::accent_plain()
        };
        let problem = problem.map(safe_text).unwrap_or_default();
        pad_between(
            &mut row,
            vec![Span::styled(problem, style)],
            u16::try_from(w).unwrap_or(u16::MAX),
        );
        lines.push(Line::from(row));
    }
}

/// The task that moved last and why, with the key that has it wait for its
/// machine instead.
fn moved_lines(lines: &mut Vec<Line<'static>>, run: &PlanRunStatus, w: usize) {
    let Some(task) = run.moved_task() else {
        return;
    };
    let mark = || Span::styled("↩ ", surface::accent_plain());
    lines.push(Line::default());
    if let Some(machine) = &task.waits_for {
        lines.push(Line::from(vec![
            mark(),
            Span::styled(
                format!("Task {} waits for {}", task.number, safe_text(machine)),
                surface::foreground(),
            ),
        ]));
        lines.push(Line::from(vec![
            Span::styled("  w", surface::foreground()),
            Span::styled(" run it where it can", surface::quiet()),
        ]));
        return;
    }
    let Some(moved) = &task.moved else {
        return;
    };
    let place = match &task.machine {
        Some(machine) => format!("to {}", safe_text(machine)),
        None => "here".to_owned(),
    };
    lines.push(Line::from(vec![
        mark(),
        Span::styled(
            format!("Task {} moved {place}", task.number),
            surface::foreground(),
        ),
    ]));
    for wrapped in wrap_text(&safe_text(&moved.why), w.saturating_sub(2).max(1)) {
        lines.push(Line::styled(format!("  {wrapped}"), surface::quiet()));
    }
    lines.push(Line::from(vec![
        Span::styled("  w", surface::foreground()),
        Span::styled(
            format!(" wait for {} instead", safe_text(&moved.from)),
            surface::quiet(),
        ),
    ]));
}

/// A failed check's log under its line: its path, then as much of its end
/// as the pane has room for.
fn log_lines(
    lines: &mut Vec<Line<'static>>,
    targets: &mut [DocTarget],
    at: usize,
    log: &str,
    height: usize,
    w: usize,
) {
    let room = height.saturating_sub(lines.len() + 1);
    let mut rows = vec![Line::styled(
        surface::fit(&format!("  log {}", safe_text(log)), w),
        surface::quiet(),
    )];
    for row in super::log_tail::last_lines(std::path::Path::new(log), room) {
        rows.push(Line::styled(
            surface::fit(&format!("  {}", safe_text(&row)), w),
            surface::dim(),
        ));
    }
    let added = rows.len();
    for target in targets.iter_mut() {
        if target.line >= at {
            target.line += added;
        }
    }
    lines.splice(at..at, rows);
}

fn finish(
    lines: Vec<Line<'static>>,
    targets: Vec<DocTarget>,
    picked: Option<std::ops::Range<usize>>,
) -> DocLines {
    let copies = vec![RowCopy::default(); lines.len()];
    DocLines {
        lines,
        targets,
        copies,
        notes: Vec::new(),
        picked,
    }
}

/// Lay the picked row's background over the whole of `line`.
fn highlight(line: &mut Line<'static>, w: usize) {
    let style = super::view::selected_background(true);
    let room = w.saturating_sub(line.width());
    line.spans.push(Span::raw(" ".repeat(room)));
    for span in &mut line.spans {
        span.style = span.style.patch(style);
    }
}

/// The task picked, and the rows it turned out to have.
type Picked = (u32, Option<std::ops::Range<usize>>);

/// A group's letter with one square per task, then a line per task.
#[expect(clippy::too_many_arguments)]
fn group_lines(
    lines: &mut Vec<Line<'static>>,
    mut targets: Option<&mut Vec<DocTarget>>,
    mut picked: Option<&mut Picked>,
    name: &str,
    tasks: &[RunTask],
    commit: Option<&str>,
    machines: bool,
    w: usize,
) {
    let group = letter(name);
    let mut header = vec![
        Span::styled(
            safe_text(name),
            group_style(group).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
    ];
    for task in tasks {
        header.push(Span::styled("▪", bullet_style(task.state, group)));
    }
    if let Some(commit) = commit {
        let short: String = safe_text(commit).chars().take(7).collect();
        header.push(Span::styled(format!("  taken {short}"), surface::quiet()));
    }
    lines.push(Line::from(header));
    let now = now_ms();
    for task in tasks {
        let number = task.number.to_string();
        let (status, status_style) = match task.state {
            TaskRunState::Working => {
                let elapsed = task
                    .started_at_ms
                    .map(|started| format!(" {}", took(started, now)))
                    .unwrap_or_default();
                (format!("{}{elapsed}", spinner()), group_style(group))
            }
            TaskRunState::Checking => ("eval".to_owned(), super::eval_view::eval_style()),
            TaskRunState::NeedsYou => ("needs you".to_owned(), surface::accent_plain()),
            TaskRunState::Failed => ("failed".to_owned(), surface::fault()),
            TaskRunState::Finished => ("finished".to_owned(), surface::quiet()),
            TaskRunState::Taken => ("taken".to_owned(), surface::ok()),
            TaskRunState::Dropped => ("dropped".to_owned(), surface::dim()),
            TaskRunState::Waiting => (String::new(), surface::dim()),
        };
        let status = if task.attempt > 1 && !status.is_empty() {
            format!("{status} · try {}", task.attempt)
        } else {
            status
        };
        // Where it runs, before its state, once the plan uses machines.
        let place = match (&task.waits_for, task.state) {
            (Some(machine), _) => format!("waits for {}", safe_text(machine)),
            (None, TaskRunState::Working | TaskRunState::NeedsYou) => {
                place_text(task.machine.as_deref(), task.moved.is_some(), machines)
            }
            _ => String::new(),
        };
        let status = match (place.is_empty(), status.is_empty()) {
            (true, _) => status,
            (false, true) => place,
            (false, false) => format!("{place} {status}"),
        };
        let status = match super::eval_view::row_status(task) {
            Some(status) => status,
            None if status.is_empty() => Vec::new(),
            None => vec![Span::styled(status, status_style)],
        };
        let status_width: usize = status.iter().map(Span::width).sum();
        let first = lines.len();
        let prefix = 4 + number.len() + 1;
        let title_budget = w
            .saturating_sub(prefix + status_width + usize::from(status_width > 0))
            .max(1);
        if task.thread.is_some()
            && let Some(targets) = targets.as_deref_mut()
        {
            targets.push(DocTarget {
                line: lines.len(),
                x: 0,
                width: w,
                click: PaneClick::Agent(task.number),
            });
        }
        let mut spans = vec![
            Span::styled("▌", group_style(group)),
            Span::raw(" "),
            Span::styled("▪", bullet_style(task.state, group)),
            Span::raw(" "),
            Span::styled(number, surface::quiet()),
            Span::raw(" "),
        ];
        let mut title = fit_spans(inline_markdown(&task.title), title_budget);
        if task.state == TaskRunState::Working {
            title = super::timeline::shimmer(title, now / 100);
        }
        let used: usize = prefix + title.iter().map(Span::width).sum::<usize>();
        spans.extend(title);
        if status_width > 0 {
            spans.push(Span::raw(
                " ".repeat(w.saturating_sub(used + status_width).max(1)),
            ));
            spans.extend(status);
        }
        lines.push(Line::from(spans));
        lines.extend(super::eval_view::failure_rows(task, group, w));
        // Those rows say it already.
        let note = task
            .note
            .as_ref()
            .filter(|note| !(super::eval_view::failing(task) && note.contains("Its eval failed")));
        if let Some(note) = note {
            for wrapped in wrap_text(&safe_text(note), w.saturating_sub(4).max(1)) {
                lines.push(Line::from(vec![
                    Span::styled("▌", group_style(group)),
                    Span::raw("   "),
                    Span::styled(wrapped, surface::quiet()),
                ]));
            }
        }
        if let Some((number, rows)) = picked.as_deref_mut()
            && *number == task.number
        {
            for line in &mut lines[first..] {
                highlight(line, w);
            }
            *rows = Some(first..lines.len());
        }
    }
}

fn check_lines(
    lines: &mut Vec<Line<'static>>,
    command: &str,
    state: CheckRunState,
    current: bool,
    place: &str,
    w: usize,
) {
    let (mark, style) = match state {
        CheckRunState::Passed => ("✓".to_owned(), surface::ok()),
        CheckRunState::Failed => ("✗".to_owned(), surface::fault()),
        CheckRunState::Running => (spinner().to_string(), surface::foreground()),
        CheckRunState::Fixing => (spinner().to_string(), surface::accent_plain()),
        CheckRunState::Skipped => ("–".to_owned(), surface::dim()),
        CheckRunState::Waiting if current => ("·".to_owned(), surface::quiet()),
        CheckRunState::Waiting => ("·".to_owned(), surface::dim()),
    };
    let label = if state == CheckRunState::Fixing {
        "fixing "
    } else {
        "check "
    };
    let place = if place.is_empty() {
        String::new()
    } else {
        format!("  {place}")
    };
    lines.push(Line::from(vec![
        Span::styled(mark, style),
        Span::raw(" "),
        Span::styled(label, surface::quiet()),
        Span::styled(
            surface::fit(
                &safe_text(command),
                w.saturating_sub(2 + label.len() + display_width(&place))
                    .max(1),
            ),
            surface::foreground(),
        ),
        Span::styled(place, surface::quiet()),
    ]));
}

/// A card: what it asks, why, and its numbered choices, each a click.
pub(super) fn card_lines(
    lines: &mut Vec<Line<'static>>,
    targets: &mut Vec<DocTarget>,
    card: &RunCard,
    w: usize,
) {
    let mut title = card.title.clone();
    if let Some(task) = card.task
        && !title.contains(&format!("Task {task}"))
    {
        title = format!("Task {task}: {title}");
    }
    for (index, wrapped) in wrap_text(&safe_text(&title), w.saturating_sub(2).max(1))
        .into_iter()
        .enumerate()
    {
        let mark = if index == 0 { "? " } else { "  " };
        lines.push(Line::from(vec![
            Span::styled(mark, surface::accent_plain()),
            Span::styled(wrapped, surface::foreground()),
        ]));
    }
    if let Some(detail) = &card.detail {
        for row in safe_text(detail).lines() {
            for wrapped in wrap_text(row, w.saturating_sub(2).max(1)) {
                lines.push(Line::styled(format!("  {wrapped}"), surface::quiet()));
            }
        }
    }
    card_choices(lines, targets, card, w);
}

/// A card's numbered choices, on one line when they fit.
pub(super) fn card_choices(
    lines: &mut Vec<Line<'static>>,
    targets: &mut Vec<DocTarget>,
    card: &RunCard,
    w: usize,
) {
    let choice = |number: usize| PaneClick::Card {
        card: card.id,
        choice: number,
    };
    let inline: usize = 2 + card
        .choices
        .iter()
        .enumerate()
        .map(|(index, text)| {
            (if index > 0 { 3 } else { 0 })
                + (index + 1).to_string().len()
                + 1
                + display_width(text)
        })
        .sum::<usize>();
    if inline <= w {
        let mut spans = vec![Span::raw("  ")];
        let mut x = 2;
        for (index, text) in card.choices.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("   "));
                x += 3;
            }
            let number = (index + 1).to_string();
            let text = safe_text(text);
            let width = number.len() + 1 + display_width(&text);
            targets.push(DocTarget {
                line: lines.len(),
                x,
                width,
                click: choice(index + 1),
            });
            x += width;
            spans.push(Span::styled(number, surface::accent_plain()));
            spans.push(Span::raw(" "));
            spans.push(Span::styled(text, surface::foreground()));
        }
        lines.push(Line::from(spans));
    } else {
        for (index, text) in card.choices.iter().enumerate() {
            let number = (index + 1).to_string();
            targets.push(DocTarget {
                line: lines.len(),
                x: 2,
                width: w.saturating_sub(2),
                click: choice(index + 1),
            });
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(number.clone(), surface::accent_plain()),
                Span::raw(" "),
                Span::styled(
                    surface::fit(&safe_text(text), w.saturating_sub(3 + number.len()).max(1)),
                    surface::foreground(),
                ),
            ]));
        }
    }
}

/// The Script view's rows: the script with line numbers, highlighted.
pub(super) fn build_script_lines(
    entry: &PlanEntry,
    run: Option<&PlanRunStatus>,
    width: u16,
) -> DocLines {
    let w = usize::from(width);
    let mut lines = vec![state_and_switcher_line(
        &state_text(run, entry),
        PlanViewTab::Script,
        width,
    )];
    let mut targets = Vec::new();
    switcher_targets(width, &mut targets);
    lines.push(Line::default());
    let mut copies = vec![RowCopy::default(); lines.len()];
    match &entry.script {
        Some(script) => {
            let source = safe_text(script);
            let count = source.lines().count();
            let gutter = count.to_string().len() + 1;
            for (index, line) in code_lines(&source, "js").into_iter().enumerate() {
                let mut spans = vec![Span::styled(
                    format!("{:>width$} ", index + 1, width = gutter - 1),
                    surface::dim(),
                )];
                spans.extend(fit_spans(line, w.saturating_sub(gutter).max(1)));
                lines.push(Line::from(spans));
                copies.push(RowCopy {
                    gutter,
                    join: Join::NewLine,
                });
            }
        }
        None => {
            for wrapped in wrap_text(
                "This plan has no script yet. Its script sits beside the plan, with the \
                 same name ending in .js.",
                w,
            ) {
                lines.push(Line::styled(wrapped, surface::quiet()));
            }
        }
    }
    copies.resize(lines.len(), RowCopy::default());
    DocLines {
        lines,
        targets,
        copies,
        notes: Vec::new(),
        picked: None,
    }
}
