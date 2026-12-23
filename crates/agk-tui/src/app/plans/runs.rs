//! Plan runs as the pane keeps them: Snout sends a run's whole state on every
//! change, and the pane keeps the last one of each plan of this workspace.

use std::path::Path;

use agenkitty_core::plan::{PlanRunStatus, RunState, TaskRunState};

use super::state::{PaneTab, PlanPane, PlanViewTab};

/// What a run's new state means for the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RunNews {
    None,
    /// The run waits on the person, and didn't before.
    NeedsYou {
        title: String,
        asks: String,
    },
    Done(String),
    Failed {
        title: String,
        error: String,
    },
}

pub(super) fn same_workspace(sent: &str, workspace: &Path) -> bool {
    let sent = Path::new(sent);
    sent == workspace
        || matches!(
            (sent.canonicalize(), workspace.canonicalize()),
            (Ok(sent), Ok(workspace)) if sent == workspace
        )
}

impl PlanPane {
    /// Take in a run's state from Snout.
    pub(crate) fn run_status(&mut self, workspace: &Path, status: PlanRunStatus) -> RunNews {
        if !same_workspace(&status.workspace, workspace) {
            return RunNews::None;
        }
        let previous = self.runs.insert(status.slug.clone(), status.clone());
        // The plan file changes as the run goes: its state, marks and notes.
        self.refresh(workspace);
        // Once a plan needs the person, more cards add to what the pane
        // shows: only the first is news.
        let waited = previous
            .as_ref()
            .is_some_and(|previous| !previous.cards.is_empty());
        // Nor is a card the person is looking at already.
        if !waited
            && !self.shows_run(&status.slug)
            && let Some(card) = status.cards.first()
        {
            let asks = match card.task {
                Some(task) => format!("task {task}: {}", card.title),
                None => card.title.clone(),
            };
            if !self.focused {
                self.waiting = Some(status.slug.clone());
            }
            return RunNews::NeedsYou {
                title: status.title.clone(),
                asks,
            };
        }
        if previous.as_ref().map(|previous| previous.state) == Some(status.state) {
            return RunNews::None;
        }
        match status.state {
            RunState::Done => RunNews::Done(status.title),
            RunState::Failed => RunNews::Failed {
                title: status.title,
                error: status.error.unwrap_or_default(),
            },
            _ => RunNews::None,
        }
    }

    /// Whether something on screen moves by itself: a draft, or the Run
    /// view of a plan with agents at work.
    pub(crate) fn animating(&self) -> bool {
        if self.is_drafting() {
            return true;
        }
        self.open
            && matches!(
                self.active(),
                Some(PaneTab::Plan { view: PlanViewTab::Run, slug, .. })
                    if self.runs.get(slug).is_some_and(|run| {
                        run.working() > 0
                            || run.adding.as_ref().is_some_and(|adding| adding.card.is_none())
                            || run
                                .tasks
                                .iter()
                                .any(|task| task.state == TaskRunState::Checking)
                    })
            )
    }

    /// Whether a running square is on screen, blinking: a plan is at work,
    /// on the status line if nowhere else.
    pub(crate) fn blinking(&self) -> bool {
        !crate::surface::motion_reduced() && (self.working() > 0 || self.ships.at_work())
    }

    /// Whether the person is in the pane, looking at the Run view of `slug`.
    fn shows_run(&self, slug: &str) -> bool {
        self.open
            && self.focused
            && matches!(
                self.active(),
                Some(PaneTab::Plan { view: PlanViewTab::Run, slug: shown, .. }) if shown == slug
            )
    }

    /// Plans with agents at work.
    pub(crate) fn working(&self) -> usize {
        self.runs
            .values()
            .filter(|run| matches!(run.state, RunState::Running | RunState::Pausing))
            .count()
    }

    /// Show the Run view of `slug`, opening its tab if it isn't open.
    pub(crate) fn show_run(&mut self, workspace: &Path, slug: &str) -> bool {
        if !self.open_plan(workspace, slug) {
            return false;
        }
        if let Some(PaneTab::Plan { view, scroll, .. }) = self.tabs.get_mut(self.active_tab) {
            *view = PlanViewTab::Run;
            *scroll = 0;
        }
        true
    }
}
