//! Clicks in the side pane. Each target does what its key does, so a click
//! and a key press can't disagree.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::state::{PaneTab, PlanKeyAction, PlanPane, PlanViewTab};
use super::store::answer_question;

/// Something in the side pane that a click acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PaneClick {
    /// Does what this key does in the pane.
    Key(KeyCode),
    /// Opens this row of the plan list. Row 0 is "+ New plan".
    Row(usize),
    /// Answers an open question with one of its choices.
    Answer { question: usize, choice: u32 },
    /// Answers a run's card; choices count from 1.
    Card { card: u64, choice: usize },
    /// Shows this view of the plan.
    View(PlanViewTab),
    /// Shows this view of the ship.
    ShipView(super::ships::ShipView),
    /// Picks a finding of the ship's review, or opens the picked one.
    Finding(usize),
    /// Moves to the conversation.
    FocusMain,
    /// Opens this task's agent.
    Agent(u32),
    /// Opens the agent that fixed the check at this step.
    Fixer(usize),
}

impl PlanPane {
    pub(crate) fn click(&mut self, click: PaneClick, workspace: &Path) -> PlanKeyAction {
        self.focused = true;
        match click {
            PaneClick::Key(code) => self.key(KeyEvent::new(code, KeyModifiers::NONE), workspace),
            PaneClick::Row(row) => {
                match self.tabs.get_mut(self.active_tab) {
                    Some(PaneTab::List { selected }) => *selected = row.min(self.entries.len()),
                    Some(PaneTab::Ships { selected }) => *selected = row,
                    _ => {}
                }
                self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), workspace)
            }
            PaneClick::Answer { question, choice } => self.answer(question, choice, workspace),
            PaneClick::Card { card, choice } => match self.tabs.get(self.active_tab) {
                Some(PaneTab::Plan { slug, .. }) => PlanKeyAction::AnswerCard {
                    slug: slug.clone(),
                    card,
                    choice,
                },
                Some(PaneTab::Ship(tab)) => PlanKeyAction::Ship(
                    tab.id.clone(),
                    super::ships::ShipAct::Answer { card, choice },
                ),
                _ => PlanKeyAction::None,
            },
            PaneClick::ShipView(view) => self.show_ship_view(view),
            PaneClick::Finding(finding) => {
                if let Some(PaneTab::Ship(tab)) = self.tabs.get_mut(self.active_tab) {
                    tab.unfolded = tab.picked != Some(finding) || !tab.unfolded;
                    tab.picked = Some(finding);
                }
                PlanKeyAction::None
            }
            PaneClick::View(wanted) => {
                if let Some(PaneTab::Plan { view, scroll, .. }) = self.tabs.get_mut(self.active_tab)
                    && *view != wanted
                {
                    *view = wanted;
                    *scroll = 0;
                }
                PlanKeyAction::None
            }
            PaneClick::FocusMain => {
                self.focused = false;
                self.zoomed = false;
                PlanKeyAction::FocusMain
            }
            PaneClick::Agent(_) | PaneClick::Fixer(_) => {
                let Some(PaneTab::Plan { slug, .. }) = self.tabs.get(self.active_tab) else {
                    return PlanKeyAction::None;
                };
                let slug = slug.clone();
                let agent = self.runs.get(&slug).and_then(|run| match click {
                    PaneClick::Agent(task) => super::agent_view::task_agent(run, task),
                    PaneClick::Fixer(step) => super::agent_view::fixer_agent(run, step),
                    _ => None,
                });
                agent.map_or(PlanKeyAction::None, |agent| self.open_agent(&slug, agent))
            }
        }
    }

    /// Answer open question `question` (0-based) of the active plan with
    /// choice `choice` (1-based).
    pub(crate) fn answer(
        &mut self,
        question: usize,
        choice: u32,
        workspace: &Path,
    ) -> PlanKeyAction {
        let Some(PaneTab::Plan { entry, .. }) = self.tabs.get(self.active_tab) else {
            return PlanKeyAction::None;
        };
        let asked = entry
            .content
            .as_ref()
            .ok()
            .and_then(|plan| plan.open_questions.get(question));
        let Some(asked) = asked else {
            return PlanKeyAction::None;
        };
        if !asked.choices.iter().any(|offered| offered.number == choice) {
            return PlanKeyAction::Flash(format!(
                "Question {} has no choice {choice}",
                question + 1
            ));
        }
        // The file is read again and edited as text, so changes made outside
        // Snout and the person's own layout stay.
        let path = entry.path.clone();
        let message = match answer_question(&path, question, choice, "You") {
            Ok(()) => "Answer recorded in the plan file".to_owned(),
            Err(error) => format!("Could not record the answer: {error:#}"),
        };
        self.refresh(workspace);
        PlanKeyAction::Flash(message)
    }
}
