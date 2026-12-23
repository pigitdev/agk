//! A task's eval, read from the Run view (RFC-129): the task picked with
//! ↑↓, and over the view, on `o`, the output of its eval, a try at a time.

use std::path::Path;

use agenkitty_core::plan::{EvalResult, PlanRunStatus, RunEval, RunTask, TaskRunState};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::surface::{self, Rgb};
use crate::text::{safe_text, width::display_width};
use crate::ui::section::pad_between;

use super::run_view::{letter, now_ms, spinner, square_style, took};
use super::state::{PaneTab, PlanKeyAction, PlanPane, PlanViewTab};
use super::view::group_style;

/// Evals and tests, as board 22 draws them.
const EVAL_TEAL: Rgb = (0x5C, 0xD6, 0xC8);

pub(super) fn eval_style() -> Style {
    if !surface::color_enabled() {
        Style::default()
    } else if surface::light_background() {
        let text = surface::palette().foreground;
        Style::new().fg(surface::rgb(surface::blend(EVAL_TEAL, text, 0.55)))
    } else {
        Style::new().fg(surface::rgb(EVAL_TEAL))
    }
}

/// The eval open over a plan's Run view.
#[derive(Clone, Debug)]
pub(crate) struct EvalView {
    pub slug: String,
    pub task: u32,
    /// Which try, from 0; the latest, as they come, when none is chosen.
    pub at: Option<usize>,
    /// Rows up from the end; 0 follows the end.
    pub back: usize,
}

/// The task picked in the Run view.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TaskPick {
    pub task: Option<u32>,
    /// Bring it into view in the next frame.
    pub reveal: bool,
}

/// One try as the view shows it: ended, or under way.
struct Shown<'a> {
    commit: &'a str,
    result: Option<EvalResult>,
    command: Option<&'a str>,
    said: String,
    log: Option<&'a str>,
}

fn tries(eval: &RunEval) -> usize {
    eval.tries.len() + usize::from(eval.now.is_some())
}

fn shown(eval: &RunEval, at: usize) -> Option<Shown<'_>> {
    if let Some(tried) = eval.tries.get(at) {
        let ending = match (&tried.ending, tried.result) {
            (Some(ending), _) => safe_text(ending),
            (None, EvalResult::Passed) => "passed".to_owned(),
            (None, _) => "no answer".to_owned(),
        };
        let said = match tried.result {
            EvalResult::CouldntRun => ending,
            _ => format!("{ending} · {}", took(0, tried.took_ms)),
        };
        return Some(Shown {
            commit: &tried.commit,
            result: Some(tried.result),
            command: tried.command.as_deref(),
            said,
            log: tried.logs.last().map(String::as_str),
        });
    }
    let now = eval.now.as_ref()?;
    let said = match now.log {
        Some(_) => format!("{} running {}", spinner(), took(now.since_ms, now_ms())),
        None => "waits for a slot".to_owned(),
    };
    Some(Shown {
        commit: &now.commit,
        result: None,
        command: None,
        said,
        log: now.log.as_deref(),
    })
}

/// How a task's row ends for its eval: `None` for one that has nothing to
/// say of it.
pub(super) fn row_status(task: &RunTask) -> Option<Vec<Span<'static>>> {
    let eval = task.eval.as_ref()?;
    let unchecked = || vec![Span::styled("unchecked", surface::accent_plain())];
    match task.state {
        TaskRunState::Checking => Some(match &eval.now {
            Some(now) if now.log.is_some() => vec![Span::styled(
                format!("{} eval {}", spinner(), took(now.since_ms, now_ms())),
                eval_style(),
            )],
            _ => vec![Span::styled("eval queued", surface::quiet())],
        }),
        TaskRunState::Finished | TaskRunState::Taken if eval.unchecked => Some(unchecked()),
        TaskRunState::Finished if passed(eval) => Some(vec![
            Span::styled("finished ", surface::quiet()),
            Span::styled("✓", surface::ok()),
        ]),
        _ => None,
    }
}

fn passed(eval: &RunEval) -> bool {
    eval.tries
        .last()
        .is_some_and(|tried| tried.result == EvalResult::Passed)
}

/// Whether the task's last try failed and nothing since put it right.
pub(super) fn failing(task: &RunTask) -> bool {
    let over = matches!(
        task.state,
        TaskRunState::Finished | TaskRunState::Taken | TaskRunState::Dropped
    );
    !over
        && task
            .eval
            .as_ref()
            .and_then(|eval| eval.tries.last())
            .is_some_and(|tried| tried.result == EvalResult::Failed)
}

/// A failed eval's two rows under its task: the command, then how it ended
/// and where it went.
pub(super) fn failure_rows(task: &RunTask, group: char, w: usize) -> Vec<Line<'static>> {
    let Some(tried) = task
        .eval
        .as_ref()
        .and_then(|eval| eval.tries.last())
        .filter(|_| failing(task))
    else {
        return Vec::new();
    };
    let room = w.saturating_sub(6).max(1);
    let command = safe_text(tried.command.as_deref().unwrap_or_default());
    let went = match task.state {
        TaskRunState::Working | TaskRunState::NeedsYou => " · back with its agent",
        TaskRunState::Waiting => " · goes back to its agent",
        TaskRunState::Checking => " · its next try runs",
        _ => "",
    };
    let ended = format!(
        "{} after {}{went}",
        safe_text(tried.ending.as_deref().unwrap_or("failed")),
        took(0, tried.took_ms)
    );
    vec![
        Line::from(vec![
            Span::styled("▌", group_style(group)),
            Span::raw("   "),
            Span::styled("✗ ", surface::fault()),
            Span::styled(surface::fit(&command, room), surface::foreground()),
        ]),
        Line::from(vec![
            Span::styled("▌", group_style(group)),
            Span::raw("     "),
            Span::styled(surface::fit(&ended, room), surface::quiet()),
        ]),
    ]
}

/// A finished plan's evals, those without a pass first.
pub(super) fn summary_lines(lines: &mut Vec<Line<'static>>, run: &PlanRunStatus, w: usize) {
    let mut tasks: Vec<_> = run
        .tasks
        .iter()
        .filter(|task| task.state != TaskRunState::Dropped)
        .filter_map(|task| task.eval.as_ref().map(|eval| (task, eval)))
        .collect();
    if tasks.is_empty() {
        return;
    }
    tasks.sort_by_key(|(_, eval)| !eval.unchecked);
    let unchecked = tasks.iter().filter(|(_, eval)| eval.unchecked).count();
    let mut heading = format!("EVALS · {} passed", tasks.len() - unchecked);
    if unchecked > 0 {
        heading.push_str(&format!(" · {unchecked} unchecked"));
    }
    lines.push(Line::default());
    lines.push(Line::styled(surface::fit(&heading, w), surface::quiet()));
    for (task, eval) in tasks {
        let group = letter(&task.group);
        let last = eval.tries.last();
        let right = if eval.unchecked {
            vec![Span::styled("unchecked", surface::accent_plain())]
        } else {
            let time = last.map(|tried| took(0, tried.took_ms)).unwrap_or_default();
            vec![
                Span::styled("✓", surface::ok()),
                Span::styled(format!(" {time}"), surface::quiet()),
            ]
        };
        let end: usize = right.iter().map(Span::width).sum();
        let number = task.number.to_string();
        let room = w.saturating_sub(number.len() + end + 6).max(1);
        let mut row = vec![
            Span::styled("▌", group_style(group)),
            Span::raw(" "),
            Span::styled("▪ ", square_style(task.state, group)),
            Span::styled(format!("{number} "), surface::quiet()),
            Span::styled(
                surface::fit(&safe_text(&task.title), room),
                surface::foreground(),
            ),
        ];
        pad_between(&mut row, right, u16::try_from(w).unwrap_or(u16::MAX));
        lines.push(Line::from(row));
        if let Some(why) = last.filter(|_| eval.unchecked).map(|tried| {
            (
                tried.result,
                safe_text(tried.ending.as_deref().unwrap_or_default()),
            )
        }) {
            let why = match why {
                (EvalResult::CouldntRun, _) => "it couldn't run, and you took it".to_owned(),
                (EvalResult::Failed, ending) => format!("{ending}, and you took it"),
                (_, ending) => ending,
            };
            lines.push(Line::from(vec![
                Span::styled("▌", group_style(group)),
                Span::raw("     "),
                Span::styled(surface::fit(&why, w.saturating_sub(6)), surface::quiet()),
            ]));
        }
    }
}

impl PlanPane {
    /// Pick the next or previous task of the Run view. `false` past either
    /// end, or with no task, so the key scrolls instead.
    pub(super) fn pick_task(&mut self, slug: &str, down: bool) -> bool {
        let numbers: Vec<u32> = self
            .runs
            .get(slug)
            .map(|run| run.tasks.iter().map(|task| task.number).collect())
            .unwrap_or_default();
        let at = self
            .pick
            .task
            .and_then(|task| numbers.iter().position(|number| *number == task));
        let next = match (at, down) {
            (None, true) => numbers.first(),
            (Some(at), true) => numbers.get(at + 1),
            (Some(at), false) => at.checked_sub(1).and_then(|at| numbers.get(at)),
            (None, false) => None,
        };
        if next.is_none() && !down {
            self.pick.task = None;
        }
        let Some(next) = next else {
            return false;
        };
        self.pick = TaskPick {
            task: Some(*next),
            reveal: true,
        };
        true
    }

    /// Open the output of the picked task's eval, or of the one the run is
    /// most about: under way, then failing, then the last to end.
    pub(super) fn open_eval(&mut self, slug: &str) -> PlanKeyAction {
        let Some(run) = self.runs.get(slug) else {
            return PlanKeyAction::Flash("This plan hasn't run yet".to_owned());
        };
        let has = |task: &&RunTask| task.eval.as_ref().is_some_and(|eval| tries(eval) > 0);
        let task = match self.pick.task {
            Some(number) => {
                let task = run.tasks.iter().find(|task| task.number == number);
                match task {
                    Some(task) if has(&task) => Some(task),
                    Some(task) => {
                        let why = match &task.eval {
                            None => format!("Task {number} has no eval"),
                            Some(_) => format!("Task {number}'s eval hasn't run yet"),
                        };
                        return PlanKeyAction::Flash(why);
                    }
                    None => None,
                }
            }
            None => {
                let tasks = || run.tasks.iter().filter(has);
                tasks()
                    .find(|task| task.state == TaskRunState::Checking)
                    .or_else(|| tasks().find(|task| failing(task)))
                    .or_else(|| {
                        tasks().max_by_key(|task| {
                            let last = task.eval.as_ref().and_then(|eval| eval.tries.last());
                            last.map(|tried| tried.at_ms)
                        })
                    })
            }
        };
        let Some(task) = task else {
            return PlanKeyAction::Flash("No eval has run yet".to_owned());
        };
        self.eval = Some(EvalView {
            slug: slug.to_owned(),
            task: task.number,
            at: None,
            back: 0,
        });
        PlanKeyAction::None
    }

    /// The eval shown now: open, and over the active tab.
    pub(crate) fn shown_eval(&self) -> Option<&EvalView> {
        let eval = self.eval.as_ref()?;
        match self.active() {
            Some(PaneTab::Plan {
                slug,
                view: PlanViewTab::Run,
                ..
            }) if *slug == eval.slug => Some(eval),
            _ => None,
        }
    }

    /// A key for the eval's output, or `None` to handle it as the Run view
    /// does.
    pub(super) fn eval_key(&mut self, code: KeyCode, plain: bool) -> Option<PlanKeyAction> {
        self.shown_eval()?;
        let view = self.eval.as_mut()?;
        let eval = self
            .runs
            .get(&view.slug)
            .and_then(|run| run.tasks.iter().find(|task| task.number == view.task))
            .and_then(|task| task.eval.as_ref());
        let count = eval.map_or(0, tries);
        let at = view.at.unwrap_or(count.saturating_sub(1));
        match code {
            KeyCode::Esc | KeyCode::Char('o') => self.eval = None,
            KeyCode::Left => {
                view.at = Some(at.saturating_sub(1));
                view.back = 0;
            }
            KeyCode::Right => {
                view.at = Some(at + 1).filter(|next| next + 1 < count);
                view.back = 0;
            }
            KeyCode::Up | KeyCode::Char('k') if plain => view.back = view.back.saturating_add(1),
            KeyCode::Down | KeyCode::Char('j') if plain => view.back = view.back.saturating_sub(1),
            KeyCode::PageUp => view.back = view.back.saturating_add(10),
            KeyCode::PageDown => view.back = view.back.saturating_sub(10),
            KeyCode::End | KeyCode::Char('G') => view.back = 0,
            KeyCode::Char('c') if plain => {
                let log = eval
                    .and_then(|eval| shown(eval, at))
                    .and_then(|try_| try_.log);
                return Some(match log.map(std::fs::read) {
                    Some(Ok(bytes)) => {
                        PlanKeyAction::Copy(safe_text(&String::from_utf8_lossy(&bytes)))
                    }
                    _ => PlanKeyAction::Flash("There is no output to copy".to_owned()),
                });
            }
            KeyCode::Tab | KeyCode::Char('x' | 'l' | 'n') => {
                self.eval = None;
                return None;
            }
            _ => return None,
        }
        Some(PlanKeyAction::None)
    }
}

/// The task and the try, how it ended, and its output, ending at the bottom
/// unless scrolled back.
pub(super) fn render_eval(
    frame: &mut Frame<'_>,
    view: &mut EvalView,
    run: Option<&PlanRunStatus>,
    area: Rect,
) {
    let area = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    let w = usize::from(area.width);
    let task = run.and_then(|run| run.tasks.iter().find(|task| task.number == view.task));
    let Some((task, eval)) = task.and_then(|task| Some((task, task.eval.as_ref()?))) else {
        frame.render_widget(
            Paragraph::new(Line::styled("This eval is gone", surface::quiet())),
            area,
        );
        return;
    };
    let count = tries(eval);
    let at = view.at.unwrap_or(usize::MAX).min(count.saturating_sub(1));
    let group = letter(&task.group);
    let right = format!("try {} of {count}", at + 1);
    let room = w.saturating_sub(display_width(&right) + 5 + task.number.to_string().len());
    let mut title = vec![
        Span::styled("▪ ", square_style(task.state, group)),
        Span::styled(format!("{} ", task.number), surface::quiet()),
        Span::styled(
            surface::fit(&safe_text(&task.title), room.max(1)),
            surface::foreground().add_modifier(Modifier::BOLD),
        ),
    ];
    pad_between(
        &mut title,
        vec![Span::styled(right, surface::quiet())],
        area.width,
    );
    let mut lines = vec![Line::from(title)];
    let Some(tried) = shown(eval, at) else {
        lines.push(Line::styled("Its eval hasn't run yet", surface::quiet()));
        frame.render_widget(Paragraph::new(lines), area);
        return;
    };
    let (mark, style) = match tried.result {
        Some(EvalResult::Passed) => ("✓ ", surface::ok()),
        Some(EvalResult::Failed) => ("✗ ", surface::fault()),
        Some(EvalResult::TimedOut | EvalResult::CouldntRun) => ("? ", surface::accent_plain()),
        None => ("· ", eval_style()),
    };
    // A failed try names the command that ended it; the others, them all.
    let commands: Vec<&str> = match tried.command {
        Some(command) => vec![command],
        None => eval.commands.iter().map(String::as_str).collect(),
    };
    for command in commands {
        lines.push(Line::from(vec![
            Span::styled(mark, style),
            Span::styled(
                surface::fit(&safe_text(command), w.saturating_sub(2).max(1)),
                surface::foreground(),
            ),
        ]));
    }
    let mut said = tried.said.clone();
    if !tried.commit.is_empty() {
        let short: String = safe_text(tried.commit).chars().take(7).collect();
        said.push_str(&format!(" · on {short}"));
    }
    for wrapped in super::view::wrap_text(&said, w.saturating_sub(2).max(1)) {
        lines.push(Line::styled(format!("  {wrapped}"), surface::quiet()));
    }
    if let Some(log) = tried.log {
        lines.push(Line::default());
        let room = usize::from(area.height).saturating_sub(lines.len());
        let mut rows = super::log_tail::last_lines(Path::new(log), room.saturating_add(view.back));
        // Back at the first row, there is no further to go.
        view.back = view.back.min(rows.len().saturating_sub(room));
        rows.truncate(rows.len() - view.back);
        if rows.is_empty() {
            lines.push(Line::styled("It printed nothing", surface::quiet()));
        }
        let from = rows.len().saturating_sub(room);
        for row in &rows[from..] {
            lines.push(Line::styled(
                surface::fit(&safe_text(row), w),
                surface::foreground(),
            ));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}
