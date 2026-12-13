use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::bindings::Action;

use super::store::{PlanCounts, PlanEntry, answer_question, load_plan, scan_plans};

/// Which view inside a single plan tab is active. Run and Script join Doc
/// when they are built; until then the tab strip shows them inactive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanViewTab {
    Doc,
}

/// One tab in the side pane's tab strip.
#[derive(Clone, Debug)]
pub(crate) enum PaneTab {
    /// Row 0 is "+ New plan"; row `n` is plan `n - 1`.
    List { selected: usize },
    Drafting {
        prompt: String,
        started_at: Instant,
        error: Option<String>,
    },
    Plan {
        slug: String,
        view: PlanViewTab,
        scroll: usize,
        entry: Box<PlanEntry>,
    },
}

/// Outcome of handling a key while the side pane has focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlanKeyAction {
    None,
    FocusMain,
    NewPlan,
    EditPlan(PathBuf),
    Flash(String),
}

/// State of the side pane holding the plan list, drafting view, and open plan tabs.
#[derive(Default)]
pub(crate) struct PlanPane {
    pub open: bool,
    pub focused: bool,
    pub zoomed: bool,
    pub tabs: Vec<PaneTab>,
    pub active_tab: usize,
    pub entries: Vec<PlanEntry>,
    pub draft_request: Option<u64>,
}

impl PlanPane {
    pub(crate) fn refresh(&mut self, workspace: &Path) {
        self.entries = scan_plans(workspace);
        for tab in &mut self.tabs {
            match tab {
                PaneTab::List { selected } => {
                    *selected = (*selected).min(self.entries.len());
                }
                PaneTab::Plan { slug, entry, .. } => {
                    if let Some(fresh) = load_plan(workspace, slug) {
                        **entry = fresh;
                    }
                }
                PaneTab::Drafting { .. } => {}
            }
        }
    }

    pub(crate) fn counts(&self) -> PlanCounts {
        PlanCounts {
            total: self.entries.len(),
            needs_you: self
                .entries
                .iter()
                .filter(|entry| entry.status.needs_attention())
                .count(),
        }
    }

    pub(crate) fn is_drafting(&self) -> bool {
        self.draft_request.is_some()
    }

    pub(crate) fn active(&self) -> Option<&PaneTab> {
        self.tabs.get(self.active_tab)
    }

    /// Open (or focus) the `/plan` list tab.
    pub(crate) fn open_list(&mut self, workspace: &Path) {
        self.refresh(workspace);
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, PaneTab::List { .. }))
        {
            self.active_tab = index;
        } else {
            // The newest plan, or "+ New plan" when there are none.
            let selected = usize::from(!self.entries.is_empty());
            self.tabs.push(PaneTab::List { selected });
            self.active_tab = self.tabs.len() - 1;
        }
        self.open = true;
        self.focused = true;
    }

    /// Open the side pane in the drafting view while `/plan <prompt>` runs.
    /// Focus stays where it was: drafting is slow, and the conversation keeps
    /// its keys until the person moves to the pane.
    pub(crate) fn start_drafting(&mut self, prompt: String, request_id: u64) {
        self.draft_request = Some(request_id);
        let tab = PaneTab::Drafting {
            prompt,
            started_at: Instant::now(),
            error: None,
        };
        if let Some(index) = self
            .tabs
            .iter()
            .position(|existing| matches!(existing, PaneTab::Drafting { .. }))
        {
            self.tabs[index] = tab;
            self.active_tab = index;
        } else {
            self.tabs.push(tab);
            self.active_tab = self.tabs.len() - 1;
        }
        self.open = true;
    }

    /// Replace the drafting tab with the newly drafted plan in Doc view.
    /// Focus doesn't move: keys meant for the conversation must not land on
    /// the plan, where a digit answers a question.
    pub(crate) fn finish_draft(&mut self, workspace: &Path, slug: &str) -> Option<PlanEntry> {
        self.draft_request = None;
        self.refresh(workspace);
        let entry = load_plan(workspace, slug)?;
        let tab = PaneTab::Plan {
            slug: entry.slug.clone(),
            view: PlanViewTab::Doc,
            scroll: 0,
            entry: Box::new(entry.clone()),
        };
        if let Some(index) = self
            .tabs
            .iter()
            .position(|existing| matches!(existing, PaneTab::Drafting { .. }))
        {
            self.tabs[index] = tab;
            self.active_tab = index;
        } else if let Some(index) = self
            .tabs
            .iter()
            .position(|existing| matches!(existing, PaneTab::Plan { slug: s, .. } if s == slug))
        {
            self.tabs[index] = tab;
            self.active_tab = index;
        } else {
            self.tabs.push(tab);
            self.active_tab = self.tabs.len() - 1;
        }
        self.open = true;
        Some(entry)
    }

    /// Record a drafting error on the drafting tab so the user sees what failed.
    pub(crate) fn fail_draft(&mut self, message: String) {
        self.draft_request = None;
        if let Some(PaneTab::Drafting { error, .. }) = self
            .tabs
            .iter_mut()
            .find(|tab| matches!(tab, PaneTab::Drafting { .. }))
        {
            *error = Some(message);
        }
    }

    /// A new session replaced the one drafting. The draft's answer will never
    /// come, and the new session numbers its requests from the start again,
    /// so a reply there must not be taken for the draft's.
    pub(crate) fn session_changed(&mut self) {
        if self.is_drafting() {
            self.fail_draft(
                "The session changed, so this draft stopped. Run /plan again.".to_owned(),
            );
        }
    }

    /// Open a plan from `.agenkitty/plans/<slug>.md` as a tab in Doc view.
    pub(crate) fn open_plan(&mut self, workspace: &Path, slug: &str) -> bool {
        self.refresh(workspace);
        let Some(entry) = load_plan(workspace, slug) else {
            return false;
        };
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, PaneTab::Plan { slug: s, .. } if s == slug))
        {
            if let PaneTab::Plan { entry: current, .. } = &mut self.tabs[index] {
                **current = entry;
            }
            self.active_tab = index;
        } else {
            self.tabs.push(PaneTab::Plan {
                slug: entry.slug.clone(),
                view: PlanViewTab::Doc,
                scroll: 0,
                entry: Box::new(entry),
            });
            self.active_tab = self.tabs.len() - 1;
        }
        self.open = true;
        self.focused = true;
        true
    }

    /// Close the active tab. Closing the last tab hides the pane and returns
    /// focus to the main conversation without stopping any plan.
    pub(crate) fn close_active_tab(&mut self) {
        if self.tabs.is_empty() {
            self.open = false;
            self.focused = false;
            self.zoomed = false;
            return;
        }
        self.tabs.remove(self.active_tab);
        if self.tabs.is_empty() {
            self.active_tab = 0;
            self.open = false;
            self.focused = false;
            self.zoomed = false;
        } else {
            self.active_tab = self.active_tab.min(self.tabs.len() - 1);
        }
    }

    /// Switch focus between the main conversation and the side pane (`^/`).
    pub(crate) fn toggle_focus(&mut self, workspace: &Path) {
        if !self.open {
            if self.tabs.is_empty() {
                self.open_list(workspace);
            } else {
                self.refresh(workspace);
                self.open = true;
                self.focused = true;
            }
            return;
        }
        if self.focused {
            self.focused = false;
            self.zoomed = false;
        } else {
            self.refresh(workspace);
            self.focused = true;
        }
    }

    pub(crate) fn toggle_zoom(&mut self) {
        if self.open {
            self.zoomed = !self.zoomed;
        }
    }

    pub(crate) fn scroll_active(&mut self, delta: isize) {
        if let Some(PaneTab::Plan { scroll, .. }) = self.tabs.get_mut(self.active_tab) {
            if delta < 0 {
                *scroll = scroll.saturating_sub(delta.unsigned_abs());
            } else {
                *scroll = scroll.saturating_add(delta as usize);
            }
        }
    }

    pub(crate) fn key(&mut self, key: KeyEvent, workspace: &Path) -> PlanKeyAction {
        if key.kind != KeyEventKind::Press {
            return PlanKeyAction::None;
        }
        if Action::TogglePane.matches(key) {
            self.focused = false;
            self.zoomed = false;
            return PlanKeyAction::FocusMain;
        }
        let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
        if plain && key.code == KeyCode::Char('z') {
            self.toggle_zoom();
            return PlanKeyAction::None;
        }
        if plain && key.code == KeyCode::Char('[') && self.tabs.len() > 1 {
            self.active_tab = if self.active_tab == 0 {
                self.tabs.len() - 1
            } else {
                self.active_tab - 1
            };
            return PlanKeyAction::None;
        }
        if plain && key.code == KeyCode::Char(']') && self.tabs.len() > 1 {
            self.active_tab = (self.active_tab + 1) % self.tabs.len();
            return PlanKeyAction::None;
        }

        match self.tabs.get_mut(self.active_tab) {
            Some(PaneTab::List { selected }) => match key.code {
                KeyCode::Up | KeyCode::Char('k') if plain => {
                    *selected = selected.saturating_sub(1);
                    PlanKeyAction::None
                }
                KeyCode::Down | KeyCode::Char('j') if plain => {
                    *selected = (*selected + 1).min(self.entries.len());
                    PlanKeyAction::None
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    if let Some(slug) = selected
                        .checked_sub(1)
                        .and_then(|index| self.entries.get(index))
                        .map(|entry| entry.slug.clone())
                    {
                        self.open_plan(workspace, &slug);
                        PlanKeyAction::None
                    } else {
                        self.focused = false;
                        self.zoomed = false;
                        PlanKeyAction::NewPlan
                    }
                }
                KeyCode::Char('n') if plain => {
                    self.focused = false;
                    self.zoomed = false;
                    PlanKeyAction::NewPlan
                }
                KeyCode::Char('x') if plain => {
                    self.close_active_tab();
                    PlanKeyAction::None
                }
                KeyCode::Esc if key.modifiers.is_empty() => {
                    self.focused = false;
                    self.zoomed = false;
                    PlanKeyAction::FocusMain
                }
                _ => PlanKeyAction::None,
            },
            Some(PaneTab::Drafting { error, .. }) => {
                let has_error = error.is_some();
                match key.code {
                    KeyCode::Char('x') if plain && has_error => {
                        self.close_active_tab();
                        PlanKeyAction::None
                    }
                    KeyCode::Char('l') if plain => {
                        self.open_list(workspace);
                        PlanKeyAction::None
                    }
                    KeyCode::Esc if key.modifiers.is_empty() => {
                        self.focused = false;
                        self.zoomed = false;
                        PlanKeyAction::FocusMain
                    }
                    _ => PlanKeyAction::None,
                }
            }
            Some(PaneTab::Plan { scroll, entry, .. }) => match key.code {
                KeyCode::Up | KeyCode::Char('k') if plain => {
                    *scroll = scroll.saturating_sub(1);
                    PlanKeyAction::None
                }
                KeyCode::Down | KeyCode::Char('j') if plain => {
                    *scroll = scroll.saturating_add(1);
                    PlanKeyAction::None
                }
                KeyCode::PageUp if key.modifiers.is_empty() => {
                    *scroll = scroll.saturating_sub(10);
                    PlanKeyAction::None
                }
                KeyCode::PageDown if key.modifiers.is_empty() => {
                    *scroll = scroll.saturating_add(10);
                    PlanKeyAction::None
                }
                KeyCode::Char('e') if plain => PlanKeyAction::EditPlan(entry.path.clone()),
                KeyCode::Char('s') if plain => {
                    PlanKeyAction::Flash("Running plans isn't built yet".to_owned())
                }
                KeyCode::Tab if key.modifiers.is_empty() => {
                    PlanKeyAction::Flash("The Run and Script views aren't built yet".to_owned())
                }
                KeyCode::Char('n') if plain => {
                    self.focused = false;
                    self.zoomed = false;
                    PlanKeyAction::NewPlan
                }
                KeyCode::Char('l') if plain => {
                    self.open_list(workspace);
                    PlanKeyAction::None
                }
                KeyCode::Char('x') if plain => {
                    self.close_active_tab();
                    PlanKeyAction::None
                }
                KeyCode::Esc if key.modifiers.is_empty() => {
                    self.focused = false;
                    self.zoomed = false;
                    PlanKeyAction::FocusMain
                }
                KeyCode::Char(digit @ '1'..='9') if key.modifiers.is_empty() => {
                    let choice_number = u32::from(digit as u8 - b'0');
                    if entry
                        .content
                        .as_ref()
                        .map_or(true, |plan| plan.open_questions.is_empty())
                    {
                        return PlanKeyAction::None;
                    }
                    // The file is read again and edited as text, so changes
                    // made outside agk and the person's own layout stay.
                    let path = entry.path.clone();
                    let message = match answer_question(&path, 0, choice_number, "You") {
                        Ok(()) => "Answer recorded in the plan file".to_owned(),
                        Err(error) => format!("Could not record the answer: {error:#}"),
                    };
                    self.refresh(workspace);
                    PlanKeyAction::Flash(message)
                }
                _ => PlanKeyAction::None,
            },
            None => PlanKeyAction::None,
        }
    }
}
