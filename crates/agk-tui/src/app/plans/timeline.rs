//! The Run view's agents and the light across working titles.
//!
//! Each row is an agent at work: one square per slot of time, coloured as
//! its task stood then, in the group's colour while it worked, amber while
//! it waited on the person, red once it failed, and dark when idle. Tasks
//! that never overlap share a row, so there are as many rows as agents
//! were at work at once.

use agenkitty_core::plan::{PlanRunStatus, RunTask, TaskRunState};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use crate::surface;
use crate::text::safe_text;
use crate::text::width::display_width;

use super::run_view::{letter, square_style, took};

/// Slot lengths in seconds, shortest first. The timeline takes the first
/// that fits the whole run in the pane, and doubles the last past them.
const SLOTS: [u64; 13] = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600];

/// Cells per slot: a square and a space.
const SLOT_CELLS: usize = 2;

/// When a task's agent was at work: from its first start to when it last
/// stopped, or `now` while it is still at it.
fn span(task: &RunTask, now: u64) -> Option<(u64, u64)> {
    let start = task
        .timeline
        .iter()
        .find(|mark| mark.state.is_active())?
        .at_ms;
    let end = match task.timeline.last() {
        Some(last) if !last.state.is_active() => last.at_ms,
        _ => now,
    };
    Some((start, end.max(start)))
}

/// What matters most of what a task did in `from..to`, with its rank:
/// waiting on the person, then failing, then working.
fn state_in(task: &RunTask, from: u64, to: u64) -> Option<(u8, TaskRunState)> {
    let rank = |state: TaskRunState| match state {
        TaskRunState::NeedsYou => 3,
        TaskRunState::Failed => 2,
        TaskRunState::Working => 1,
        _ => 0,
    };
    let before = task
        .timeline
        .iter()
        .rev()
        .find(|mark| mark.at_ms <= from)
        .map(|mark| mark.state);
    let during = task
        .timeline
        .iter()
        .filter(|mark| mark.at_ms > from && mark.at_ms < to)
        .map(|mark| mark.state);
    before
        .into_iter()
        .chain(during)
        .filter(|state| state.is_active())
        .map(|state| (rank(state), state))
        .max_by_key(|(rank, _)| *rank)
}

/// The tasks of each row, oldest first: a task takes the first row free
/// when it starts.
fn lanes(tasks: &[RunTask], now: u64) -> Vec<Vec<(usize, u64, u64)>> {
    let mut spans: Vec<(usize, u64, u64)> = tasks
        .iter()
        .enumerate()
        .filter_map(|(index, task)| span(task, now).map(|(start, end)| (index, start, end)))
        .collect();
    spans.sort_by_key(|&(index, start, _)| (start, index));
    let mut lanes: Vec<Vec<(usize, u64, u64)>> = Vec::new();
    for span in spans {
        match lanes
            .iter_mut()
            .find(|lane| lane.last().is_some_and(|&(_, _, end)| end <= span.1))
        {
            Some(lane) => lane.push(span),
            None => lanes.push(vec![span]),
        }
    }
    lanes
}

/// The shortest slot, in milliseconds, that fits `length` in `slots`.
fn slot_ms(length: u64, slots: usize) -> u64 {
    let slots = u64::try_from(slots.max(1)).unwrap_or(u64::MAX);
    let fits = |seconds: u64| seconds.saturating_mul(1000).saturating_mul(slots) >= length;
    let mut seconds = SLOTS
        .into_iter()
        .find(|&seconds| fits(seconds))
        .unwrap_or(SLOTS[SLOTS.len() - 1]);
    while !fits(seconds) {
        seconds = seconds.saturating_mul(2);
    }
    seconds.saturating_mul(1000)
}

/// The short name of a model: what follows its provider.
fn short_model(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model)
}

/// The AGENTS block: a row per agent and the time under them. Nothing
/// until an agent has started.
pub(super) fn agent_lines(lines: &mut Vec<Line<'static>>, run: &PlanRunStatus, w: usize, now: u64) {
    let lanes = lanes(&run.tasks, now);
    if lanes.is_empty() {
        return;
    }
    let labels: Vec<String> = lanes
        .iter()
        .map(|lane| {
            let task = lane.last().and_then(|&(index, _, _)| run.tasks.get(index));
            task.map_or_else(String::new, |task| {
                safe_text(&format!("{} {}", task.number, short_model(&task.model)))
            })
        })
        .collect();
    let label_width = labels
        .iter()
        .map(|label| display_width(label))
        .max()
        .unwrap_or_default()
        .min(w / 3);
    let slots = w.saturating_sub(label_width + 2) / SLOT_CELLS;
    if slots == 0 {
        return;
    }
    let start = lanes
        .iter()
        .filter_map(|lane| lane.first().map(|&(_, start, _)| start))
        .min()
        .unwrap_or(now);
    let end = if run.state.is_over() {
        lanes
            .iter()
            .flat_map(|lane| lane.iter().map(|&(_, _, end)| end))
            .max()
            .unwrap_or(now)
    } else {
        now
    };
    let length = end.saturating_sub(start);
    let slot = slot_ms(length, slots);
    let used = usize::try_from(length.div_ceil(slot))
        .unwrap_or(slots)
        .clamp(1, slots);

    lines.push(Line::default());
    lines.push(Line::styled("AGENTS", surface::quiet()));
    for (lane, label) in lanes.iter().zip(&labels) {
        let mut spans = vec![
            Span::styled(surface::fit(label, label_width), surface::quiet()),
            Span::raw(" ".repeat(label_width.saturating_sub(display_width(label)) + 2)),
        ];
        for at in 0..used {
            let from = start + slot * u64::try_from(at).unwrap_or(u64::MAX);
            let to = from.saturating_add(slot);
            let shown = lane
                .iter()
                .filter(|&&(_, began, ended)| began < to && ended >= from)
                .filter_map(|&(index, _, _)| {
                    let task = run.tasks.get(index)?;
                    state_in(task, from, to).map(|(rank, state)| (rank, state, letter(&task.group)))
                })
                .max_by_key(|&(rank, _, _)| rank);
            let style = match shown {
                Some((_, state, group)) => square_style(state, group),
                None => square_style(TaskRunState::Waiting, 'A'),
            };
            spans.push(Span::styled("▪ ", style));
        }
        lines.push(Line::from(spans));
    }
    // The time under the squares: how long ago they start, and now.
    let left = if run.state.is_over() {
        format!("took {}", took(start, end))
    } else {
        format!("{} ago", took(start, end))
    };
    let right = if run.state.is_over() { "" } else { "now" };
    let squares = used * SLOT_CELLS - 1;
    let gap = squares.saturating_sub(display_width(&left) + display_width(right));
    let axis = if gap > 0 || right.is_empty() {
        format!("{left}{}{right}", " ".repeat(gap.max(1)))
    } else {
        left
    };
    lines.push(Line::styled(
        format!("{}{}", " ".repeat(label_width + 2), axis.trim_end()),
        surface::dim(),
    ));
}

/// Cells in the light that runs across a working title.
const BAND: usize = 3;

/// Cells of rest between one pass of the light and the next.
const REST: usize = 6;

/// The light across a working title: a band of brighter cells, one cell
/// further each tick. Still when motion is reduced.
pub(super) fn shimmer(spans: Vec<Span<'static>>, tick: u64) -> Vec<Span<'static>> {
    if surface::motion_reduced() {
        return spans;
    }
    let width: usize = spans.iter().map(Span::width).sum();
    let period = u64::try_from(width + BAND + REST)
        .unwrap_or(u64::MAX)
        .max(1);
    // The band's right edge: it comes in at the left and leaves past the end.
    let edge = usize::try_from(tick % period).unwrap_or_default();
    light_cells(spans, edge.saturating_sub(BAND), edge)
}

/// `spans` with the cells in `from..to` brighter.
fn light_cells(spans: Vec<Span<'static>>, from: usize, to: usize) -> Vec<Span<'static>> {
    if from >= to {
        return spans;
    }
    let light = light();
    let mut out = Vec::new();
    let mut cell = 0;
    for span in spans {
        let mut plain = String::new();
        let mut lit = String::new();
        for ch in span.content.chars() {
            let cells = display_width(ch.encode_utf8(&mut [0; 4]));
            let on = cell < to && cell + cells > from;
            if on {
                if !plain.is_empty() {
                    out.push(Span::styled(std::mem::take(&mut plain), span.style));
                }
                lit.push(ch);
            } else {
                if !lit.is_empty() {
                    out.push(Span::styled(
                        std::mem::take(&mut lit),
                        span.style.patch(light),
                    ));
                }
                plain.push(ch);
            }
            cell += cells;
        }
        if !lit.is_empty() {
            out.push(Span::styled(lit, span.style.patch(light)));
        }
        if !plain.is_empty() {
            out.push(Span::styled(plain, span.style));
        }
    }
    out
}

/// Brighter than the text it runs across.
fn light() -> Style {
    let toward = if surface::light_background() {
        (0, 0, 0)
    } else {
        (0xFF, 0xFF, 0xFF)
    };
    Style::new()
        .fg(surface::rgb(surface::blend(
            toward,
            surface::palette().foreground,
            0.6,
        )))
        .add_modifier(Modifier::BOLD)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenkitty_core::plan::TaskMark;

    fn task(number: u32, marks: &[(u64, TaskRunState)]) -> RunTask {
        RunTask {
            number,
            group: "A".to_owned(),
            title: String::new(),
            model: "local/glm".to_owned(),
            effort: "low".to_owned(),
            state: marks.last().map_or(TaskRunState::Waiting, |mark| mark.1),
            attempt: 1,
            started_at_ms: None,
            finished_at_ms: None,
            thread: None,
            note: None,
            timeline: marks
                .iter()
                .map(|&(at_ms, state)| TaskMark { at_ms, state })
                .collect(),
            machine: None,
            moved: None,
            waits_for: None,
            eval: None,
        }
    }

    #[test]
    fn tasks_that_never_overlap_share_a_row() {
        let tasks = [
            task(
                1,
                &[(0, TaskRunState::Working), (10, TaskRunState::Finished)],
            ),
            task(
                2,
                &[(0, TaskRunState::Working), (20, TaskRunState::Finished)],
            ),
            task(3, &[(15, TaskRunState::Working)]),
            task(4, &[]),
        ];
        let lanes = lanes(&tasks, 30);
        let rows: Vec<Vec<usize>> = lanes
            .iter()
            .map(|lane| lane.iter().map(|&(index, _, _)| index).collect())
            .collect();
        assert_eq!(rows, [vec![0, 2], vec![1]]);
    }

    #[test]
    fn a_wait_on_the_person_shows_over_the_work_around_it() {
        let marks = [
            (0, TaskRunState::Working),
            (1_500, TaskRunState::NeedsYou),
            (1_700, TaskRunState::Working),
        ];
        let task = task(1, &marks);
        assert_eq!(
            state_in(&task, 1_000, 2_000),
            Some((3, TaskRunState::NeedsYou))
        );
        assert_eq!(
            state_in(&task, 2_000, 3_000),
            Some((1, TaskRunState::Working))
        );
    }

    #[test]
    fn the_slot_grows_until_the_whole_run_fits() {
        assert_eq!(slot_ms(10_000, 20), 1_000);
        assert_eq!(slot_ms(30 * 60_000, 20), 120_000);
        // Past the longest slot it keeps doubling.
        assert_eq!(slot_ms(100 * 3_600_000, 20), 4 * 3_600_000 * 2);
    }

    #[test]
    fn the_light_moves_one_cell_a_tick() {
        let lit = |tick| {
            shimmer(vec![Span::raw("abcdefgh")], tick)
                .iter()
                .find(|span| span.style.add_modifier.contains(Modifier::BOLD))
                .map(|span| span.content.to_string())
        };
        if surface::motion_reduced() {
            assert_eq!(lit(5), None);
            return;
        }
        assert_eq!(lit(3).as_deref(), Some("abc"));
        assert_eq!(lit(4).as_deref(), Some("bcd"));
        assert_eq!(lit(1).as_deref(), Some("a"));
    }
}
