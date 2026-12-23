//! One of a plan's agents, read from the Run view: `⏎` opens the agent the
//! run is most about, a click on a task opens its agent, and Esc goes back.
//! Snout sends the agent's thread as the frames loading it would replay; it
//! is read again whenever the run changes, so a working agent stays current.

use std::path::Path;

use agenkitty_core::plan::{CheckRunState, PlanRunStatus, RunStep, TaskRunState};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};
use serde_json::Value;

use crate::surface;
use crate::text::safe_text;
use crate::theme::Theme;
use crate::transcript::Transcript;

use super::state::{PaneTab, PlanKeyAction, PlanPane, PlanViewTab};

/// The agent open over a plan's Run view.
#[derive(Default)]
pub(crate) struct AgentView {
    pub slug: String,
    pub thread: String,
    pub title: String,
    pub transcript: Transcript,
    /// Rows up from the end; 0 follows the end.
    pub back: usize,
    /// The request for its thread, until Snout answers.
    pub request: Option<u64>,
    /// The run changed while a request was out, so read it again after.
    pub stale: bool,
    pub loaded: bool,
    pub error: Option<String>,
}

/// The agent the run is most about: the one a card asks for, then one at
/// work, then a check's fixer at work, then the last to start.
pub(super) fn current_agent(run: &PlanRunStatus) -> Option<(String, String)> {
    let carded = run
        .cards
        .iter()
        .filter_map(|card| card.task)
        .find_map(|number| task_agent(run, number));
    let working = || {
        run.tasks
            .iter()
            .filter(|task| matches!(task.state, TaskRunState::Working | TaskRunState::NeedsYou))
            .find_map(|task| task_agent(run, task.number))
    };
    let fixing = || {
        (0..run.steps.len())
            .filter(|&step| {
                matches!(
                    run.steps[step],
                    RunStep::Check {
                        state: CheckRunState::Fixing,
                        ..
                    }
                )
            })
            .find_map(|step| fixer_agent(run, step))
    };
    let latest = || {
        run.tasks
            .iter()
            .filter(|task| task.thread.is_some())
            .max_by_key(|task| task.timeline.last().map(|mark| mark.at_ms))
            .and_then(|task| task_agent(run, task.number))
    };
    carded.or_else(working).or_else(fixing).or_else(latest)
}

/// Task `number`'s agent, once it has started.
pub(super) fn task_agent(run: &PlanRunStatus, number: u32) -> Option<(String, String)> {
    let task = run.tasks.iter().find(|task| task.number == number)?;
    Some((task.thread.clone()?, task_title(task)))
}

/// The agent that fixed the check at `step`, if one did.
pub(super) fn fixer_agent(run: &PlanRunStatus, step: usize) -> Option<(String, String)> {
    match run.steps.get(step)? {
        RunStep::Check {
            command,
            fixer: Some(fixer),
            ..
        } => Some((fixer.clone(), format!("Fixing {command}"))),
        _ => None,
    }
}

fn task_title(task: &agenkitty_core::plan::RunTask) -> String {
    let model = task.model.rsplit('/').next().unwrap_or(&task.model);
    if model.is_empty() {
        format!("Task {}", task.number)
    } else {
        format!("Task {} · {model}", task.number)
    }
}

impl PlanPane {
    /// Open `agent` over the Run view of `slug`, and ask for its thread.
    pub(super) fn open_agent(
        &mut self,
        slug: &str,
        (thread, title): (String, String),
    ) -> PlanKeyAction {
        self.agent = Some(AgentView {
            slug: slug.to_owned(),
            thread: thread.clone(),
            title,
            ..AgentView::default()
        });
        PlanKeyAction::LoadTranscript {
            slug: slug.to_owned(),
            thread,
        }
    }

    /// The agent shown now: open, and over the active tab.
    pub(crate) fn shown_agent(&self) -> Option<&AgentView> {
        let agent = self.agent.as_ref()?;
        match self.active() {
            Some(PaneTab::Plan {
                slug,
                view: PlanViewTab::Run,
                ..
            }) if *slug == agent.slug => Some(agent),
            _ => None,
        }
    }

    /// A key for the agent view, or `None` to handle it as the Run view does.
    pub(super) fn agent_key(
        &mut self,
        code: crossterm::event::KeyCode,
        plain: bool,
    ) -> Option<PlanKeyAction> {
        use crossterm::event::KeyCode;
        self.shown_agent()?;
        let agent = self.agent.as_mut()?;
        match code {
            KeyCode::Esc | KeyCode::Left => self.agent = None,
            KeyCode::Up | KeyCode::Char('k') if plain => agent.back = agent.back.saturating_add(1),
            KeyCode::Down | KeyCode::Char('j') if plain => {
                agent.back = agent.back.saturating_sub(1)
            }
            KeyCode::PageUp => agent.back = agent.back.saturating_add(10),
            KeyCode::PageDown => agent.back = agent.back.saturating_sub(10),
            KeyCode::End | KeyCode::Char('G') => agent.back = 0,
            KeyCode::Char('r') if plain => {
                if agent.request.is_none() {
                    return Some(PlanKeyAction::LoadTranscript {
                        slug: agent.slug.clone(),
                        thread: agent.thread.clone(),
                    });
                }
            }
            KeyCode::Tab | KeyCode::Char('x' | 'l' | 'n') => {
                self.agent = None;
                return None;
            }
            _ => return None,
        }
        Some(PlanKeyAction::None)
    }

    /// The request for the open agent's thread went out as `id`.
    pub(crate) fn agent_requested(&mut self, id: u64) {
        if let Some(agent) = self.agent.as_mut() {
            agent.request = Some(id);
            agent.stale = false;
        }
    }

    /// Snout's answer with the agent's thread. True when `frame` was it.
    pub(crate) fn agent_answered(&mut self, frame: &Value, workspace: &Path, theme: Theme) -> bool {
        let Some(agent) = self.agent.as_mut() else {
            return false;
        };
        if agent.request.is_none() || frame["id"].as_u64() != agent.request {
            return false;
        }
        agent.request = None;
        if let Some(error) = frame["error"]["message"].as_str() {
            agent.error = Some(safe_text(error));
            return true;
        }
        let mut transcript = Transcript::in_workspace(workspace.to_path_buf());
        transcript.set_theme(theme);
        for replayed in frame["result"]["frames"].as_array().into_iter().flatten() {
            if replayed["method"] == "session/update" {
                transcript.update(&replayed["params"]["update"]);
            } else if replayed["method"] == agk_core::stream::SESSION_GOAL_EVENT {
                transcript.update(&crate::acp::goal_update(&replayed["params"]));
            }
        }
        transcript.finish();
        agent.transcript = transcript;
        agent.loaded = true;
        agent.error = None;
        true
    }

    /// The run of `slug` changed: the open agent's thread is read again.
    pub(crate) fn agent_run_changed(&mut self, slug: &str) {
        if let Some(agent) = self.agent.as_mut()
            && agent.slug == slug
        {
            agent.stale = true;
        }
    }

    /// The thread to read again now, if the run changed since it was read.
    pub(crate) fn agent_to_reload(&self) -> Option<(String, String)> {
        let agent = self.agent.as_ref()?;
        (agent.stale && agent.request.is_none()).then(|| (agent.slug.clone(), agent.thread.clone()))
    }
}

/// The agent's title, then its transcript, ending at the bottom unless
/// scrolled back.
pub(super) fn render_agent(frame: &mut Frame<'_>, agent: &mut AgentView, area: Rect) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let mut lines = vec![Line::from(vec![
        Span::styled("‹ ", surface::quiet()),
        Span::styled(
            surface::fit(
                &safe_text(&agent.title),
                usize::from(area.width).saturating_sub(2),
            ),
            surface::foreground().add_modifier(Modifier::BOLD),
        ),
    ])];
    let room = usize::from(area.height).saturating_sub(1);
    if let Some(error) = &agent.error {
        lines.push(Line::styled(
            surface::fit(error, usize::from(area.width)),
            surface::fault(),
        ));
    } else if !agent.loaded {
        lines.push(Line::styled("Reading its thread…", surface::quiet()));
    } else if agent.transcript.is_empty() {
        lines.push(Line::styled("Nothing in its thread yet", surface::quiet()));
    } else {
        let rows = &agent.transcript.viewport(area.width, false).lines;
        let back = agent.back.min(rows.len().saturating_sub(room));
        agent.back = back;
        let end = rows.len() - back;
        let start = end.saturating_sub(room);
        lines.extend(rows[start..end].iter().cloned());
    }
    frame.render_widget(Paragraph::new(lines), area);
}
