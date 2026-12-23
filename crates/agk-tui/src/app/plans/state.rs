use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use agenkitty_core::plan::{PlanRunStatus, PlanState, RunState};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;

use crate::bindings::Action;
use crate::selection::Selector;

use super::click::PaneClick;
use super::divider::DividerDrag;
use super::progress::NoteCursor;
use super::store::{PlanCounts, PlanEntry, PlanListStatus, load_plan, scan_plans};

/// Which view of a plan its tab shows, switched with `⇥`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanViewTab {
    /// The plan file, rendered.
    Doc,
    /// How its run goes, and the cards it waits on.
    Run,
    /// The script, with line numbers.
    Script,
}

impl PlanViewTab {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Doc => Self::Run,
            Self::Run => Self::Script,
            Self::Script => Self::Doc,
        }
    }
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
        /// The draft Snout saved and runs.
        draft: String,
    },
    Plan {
        slug: String,
        view: PlanViewTab,
        scroll: usize,
        entry: Box<PlanEntry>,
        /// Where the reader is among the plan's progress notes.
        notes: NoteCursor,
    },
    /// `.agenkitty/recipes.toml`, from `/recipes`.
    Recipes {
        file: super::recipes::RecipesFile,
        scroll: usize,
    },
    /// A pushed branch on its way to its merge.
    Ship(super::ships::ShipTab),
    /// Every ship of this workspace.
    Ships { selected: usize },
}

/// Outcome of handling a key while the side pane has focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlanKeyAction {
    None,
    FocusMain,
    NewPlan,
    EditPlan(PathBuf),
    EditRecipes(PathBuf),
    /// Ask the agent to write the recipes a repository doesn't have.
    WriteRecipes,
    Flash(String),
    RetryDraft(String),
    DismissDraft(String),
    /// Plan on with this draft in the session.
    Revise(String),
    /// Start the plan, or carry on its run.
    StartRun(String),
    /// Start a plan from elsewhere, which the person held `s` to trust.
    StartTrusted(String),
    PauseRun(String),
    /// Have a moved task wait for its machine, or a waiting one run where
    /// it can.
    WaitForMachine {
        slug: String,
        task: u32,
    },
    /// Have the coordinator draft one more task from these words.
    AddTask(Box<super::adding::AddLine>),
    /// Stop the run now: its agents stop where they are.
    StopRun(String),
    /// Delete the plan, its worktrees and its branches with no work.
    DeletePlan(String),
    /// Answer a run's card; choices count from 1.
    AnswerCard {
        slug: String,
        card: u64,
        choice: usize,
    },
    /// Read the thread of one of a run's agents.
    LoadTranscript {
        slug: String,
        thread: String,
    },
    /// Do this to the ship with this id.
    Ship(String, super::ships::ShipAct),
    /// Copy this text, such as a progress note.
    Copy(String),
}

/// A key pressed once that does something hard to undo, waiting for the
/// same key again. Any other key lets it go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Confirm {
    Stop(String),
    Delete(String),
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
    /// Requests to retry or let go of a draft, whose failure is shown.
    pub draft_actions: Vec<u64>,
    /// The last state Snout sent of each of this workspace's plan runs.
    pub runs: HashMap<String, PlanRunStatus>,
    /// Requests to start, pause, stop or answer a run, whose failure is
    /// shown.
    pub run_requests: Vec<(u64, String)>,
    pub ships: super::ships::ShipBook,
    /// Requests to delete a plan, by the plan they delete.
    pub delete_requests: Vec<(u64, String)>,
    /// A key that waits to be pressed again.
    pub confirm: Option<Confirm>,
    /// A plan that began waiting on the person while they were elsewhere:
    /// `^/` shows its Run view.
    pub waiting: Option<String>,
    /// One of a run's agents, open over its Run view.
    pub agent: Option<super::agent_view::AgentView>,
    /// The output of a task's eval, open over its Run view.
    pub eval: Option<super::eval_view::EvalView>,
    /// The task picked in the Run view with `↑↓`.
    pub pick: super::eval_view::TaskPick,
    /// The line a new task is written on, over the foot of the Run view.
    pub add: Option<super::adding::AddLine>,
    /// The words Snout was asked to draft from, until it takes them.
    pub add_sent: Option<(u64, super::adding::AddLine)>,
    /// Whether each plan runs as it stands, as Snout last said.
    pub trust: HashMap<String, super::trust::Trust>,
    /// Plans Snout was asked about since their files were last read, with
    /// the request while it is out.
    pub trust_asked: HashMap<String, Option<u64>>,
    /// `s` held on a plan from elsewhere.
    pub(super) hold: Option<super::trust::Hold>,
    /// The share of the screen the person dragged the pane to, if they did.
    pub width_share: Option<f64>,
    pub(super) drag: Option<DividerDrag>,
    pub divider_hover: bool,
    /// What each part of the last frame does when clicked.
    pub hits: Vec<(Rect, PaneClick)>,
    /// Where the last frame drew the tab strip, for the wheel.
    pub tab_strip: Rect,
    /// The selection in the open plan's doc.
    pub selector: Selector,
    /// Where the last frame drew the open plan's doc.
    pub doc: DocView,
}

/// Where a plan's doc was drawn, so the mouse can select in it.
#[derive(Clone, Copy, Default)]
pub(crate) struct DocView {
    pub area: Rect,
    /// The doc row on the area's top row.
    pub first: usize,
    /// How far the doc can scroll.
    pub max_scroll: usize,
    /// The tab that showed it.
    pub tab: Option<(usize, PlanViewTab)>,
}

impl PlanPane {
    /// Scroll the doc one row while a selection drag is held past its top
    /// or bottom edge.
    pub(crate) fn edge_scroll(&mut self) -> bool {
        let edge = self.selector.edge();
        if edge == 0 {
            return false;
        }
        let next = self
            .doc
            .first
            .saturating_add_signed(edge)
            .min(self.doc.max_scroll);
        let moved = next as isize - self.doc.first as isize;
        if let Some(PaneTab::Plan { scroll, .. }) = self.tabs.get_mut(self.active_tab) {
            *scroll = next;
        }
        self.doc.first = next;
        self.selector.follow_edge(moved);
        true
    }
}

impl PlanPane {
    pub(crate) fn refresh(&mut self, workspace: &Path) {
        // The files may have changed: Snout is asked about them again.
        self.trust_asked.retain(|_, asked| asked.is_some());
        self.entries = scan_plans(workspace);
        for entry in &mut self.entries {
            entry.status = run_list_status(entry.status, self.runs.get(&entry.slug));
        }
        super::store::sort_entries(&mut self.entries);
        for tab in &mut self.tabs {
            match tab {
                PaneTab::List { selected } => {
                    *selected = (*selected).min(self.entries.len());
                }
                PaneTab::Plan { slug, entry, .. } => {
                    if let Some(mut fresh) = load_plan(workspace, slug) {
                        fresh.status = run_list_status(fresh.status, self.runs.get(slug.as_str()));
                        **entry = fresh;
                    }
                }
                PaneTab::Recipes { file, .. } => {
                    *file = super::recipes::RecipesFile::load(workspace);
                }
                PaneTab::Drafting { .. } | PaneTab::Ship(_) | PaneTab::Ships { .. } => {}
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
            working: self.working(),
        }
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
                notes: NoteCursor::default(),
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
    /// The plan `slug` is deleted: its tabs close and the list forgets it.
    pub(crate) fn deleted(&mut self, workspace: &Path, slug: &str) {
        self.runs.remove(slug);
        self.trust.remove(slug);
        let active = self.tabs.get(self.active_tab).cloned();
        self.tabs
            .retain(|tab| !matches!(tab, PaneTab::Plan { slug: open, .. } if open == slug));
        if self.agent.as_ref().is_some_and(|agent| agent.slug == slug) {
            self.agent = None;
        }
        self.active_tab = active
            .and_then(|active| {
                self.tabs.iter().position(|tab| match (tab, &active) {
                    (PaneTab::List { .. }, PaneTab::List { .. })
                    | (PaneTab::Recipes { .. }, PaneTab::Recipes { .. })
                    | (PaneTab::Ships { .. }, PaneTab::Ships { .. }) => true,
                    (PaneTab::Ship(a), PaneTab::Ship(b)) => a.id == b.id,
                    (PaneTab::Plan { slug: a, .. }, PaneTab::Plan { slug: b, .. }) => a == b,
                    _ => false,
                })
            })
            .unwrap_or(0);
        if self.tabs.is_empty() {
            self.open_list(workspace);
        } else {
            self.refresh(workspace);
        }
    }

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
        if !self.focused
            && let Some(id) = self.ships.waiting.take()
            && self.open_ship(&id)
        {
            return;
        }
        if !self.focused
            && let Some(slug) = self.waiting.take()
            && self.show_run(workspace, &slug)
        {
            return;
        }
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
        if let Some(
            PaneTab::Plan { scroll, .. }
            | PaneTab::Recipes { scroll, .. }
            | PaneTab::Ship(super::ships::ShipTab { scroll, .. }),
        ) = self.tabs.get_mut(self.active_tab)
        {
            if delta < 0 {
                *scroll = scroll.saturating_sub(delta.unsigned_abs());
            } else {
                *scroll = scroll.saturating_add(delta as usize);
            }
        }
    }

    /// `r`: plan on with a draft, from the composer.
    fn revise(&mut self, slug: String, drafted: bool) -> PlanKeyAction {
        if !drafted || self.runs.contains_key(&slug) {
            return PlanKeyAction::Flash(
                "Only a plan that hasn't started can go back to planning".to_owned(),
            );
        }
        self.focused = false;
        self.zoomed = false;
        PlanKeyAction::Revise(slug)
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
        if let Some(action) = self.add_key(key).or_else(|| self.reply_key(key)) {
            return action;
        }
        let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
        // A key waiting to be pressed again goes with any other key.
        let armed = self.confirm.take();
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
        if let Some(action) = self.agent_key(key.code, plain) {
            return action;
        }
        if let Some(action) = self.eval_key(key.code, plain) {
            return action;
        }
        // In Run, ↑↓ pick a task, and scroll past the first and the last.
        if plain
            && let Some(down) = match key.code {
                KeyCode::Up | KeyCode::Char('k') => Some(false),
                KeyCode::Down | KeyCode::Char('j') => Some(true),
                _ => None,
            }
            && let Some(PaneTab::Plan {
                slug,
                view: PlanViewTab::Run,
                ..
            }) = self.tabs.get(self.active_tab)
        {
            let slug = slug.clone();
            if self.pick_task(&slug, down) {
                return PlanKeyAction::None;
            }
        }

        match self.tabs.get_mut(self.active_tab) {
            Some(PaneTab::Recipes { .. }) if plain => self.recipes_key(key, workspace),
            Some(PaneTab::Ship(_)) if plain => self.ship_key(key, armed),
            Some(PaneTab::Ships { .. }) if plain => self.ships_key(key),
            Some(PaneTab::Recipes { .. } | PaneTab::Ship(_) | PaneTab::Ships { .. }) => {
                PlanKeyAction::None
            }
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
                KeyCode::Char('r') if plain => {
                    let Some(entry) = selected
                        .checked_sub(1)
                        .and_then(|index| self.entries.get(index))
                    else {
                        return PlanKeyAction::None;
                    };
                    let (slug, drafted) = (entry.slug.clone(), is_draft(entry));
                    self.revise(slug, drafted)
                }
                KeyCode::Char('d') if plain => {
                    let Some(entry) = selected
                        .checked_sub(1)
                        .and_then(|index| self.entries.get(index))
                    else {
                        return PlanKeyAction::None;
                    };
                    let slug = entry.slug.clone();
                    let title = entry.title.clone();
                    if matches!(
                        self.runs.get(&slug).map(|run| run.state),
                        Some(RunState::Running | RunState::Pausing)
                    ) {
                        return PlanKeyAction::Flash(
                            "This plan is running · stop it first with S in Run".to_owned(),
                        );
                    }
                    if armed == Some(Confirm::Delete(slug.clone())) {
                        return PlanKeyAction::DeletePlan(slug);
                    }
                    self.confirm = Some(Confirm::Delete(slug));
                    PlanKeyAction::Flash(format!(
                        "d again deletes {title} · its files and worktrees go; branches with \
                         work stay"
                    ))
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
            Some(PaneTab::Drafting { error, draft, .. }) => {
                let has_error = error.is_some();
                // A failed draft can run again, or be let go of for good.
                let draft = draft.clone();
                match key.code {
                    KeyCode::Char('x') if plain && has_error => {
                        self.close_active_tab();
                        PlanKeyAction::DismissDraft(draft)
                    }
                    KeyCode::Char('r') if plain && has_error => PlanKeyAction::RetryDraft(draft),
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
            Some(PaneTab::Plan {
                scroll,
                entry,
                view,
                slug,
                notes,
            }) => match key.code {
                // In Doc, ↑↓ pick a progress note once one is in view, and
                // scroll the rest of the doc.
                KeyCode::Up | KeyCode::Char('k') if plain => {
                    if *view != PlanViewTab::Doc || !notes.up() {
                        *scroll = scroll.saturating_sub(1);
                    }
                    PlanKeyAction::None
                }
                KeyCode::Down | KeyCode::Char('j') if plain => {
                    let height = usize::from(self.doc.area.height);
                    if *view != PlanViewTab::Doc || !notes.down(*scroll, height) {
                        *scroll = scroll.saturating_add(1);
                    }
                    PlanKeyAction::None
                }
                KeyCode::Enter
                    if key.modifiers.is_empty() && *view == PlanViewTab::Doc && notes.toggle() =>
                {
                    PlanKeyAction::None
                }
                KeyCode::End if key.modifiers.is_empty() && *view == PlanViewTab::Doc => {
                    *scroll = usize::MAX;
                    notes.newest();
                    PlanKeyAction::None
                }
                KeyCode::Home if key.modifiers.is_empty() => {
                    *scroll = 0;
                    notes.selected = None;
                    notes.open = None;
                    PlanKeyAction::None
                }
                KeyCode::Char('c') if plain && *view == PlanViewTab::Doc => {
                    let note = notes.selected.and_then(|at| {
                        entry
                            .content
                            .as_ref()
                            .ok()
                            .and_then(|plan| plan.progress.get(at))
                    });
                    match note {
                        Some(note) => PlanKeyAction::Copy(super::progress::source(note)),
                        None => PlanKeyAction::Flash("Pick a note with ↑↓ first".to_owned()),
                    }
                }
                KeyCode::Char('t') if plain && *view == PlanViewTab::Doc => {
                    let task = notes.selected.and_then(|at| {
                        entry
                            .content
                            .as_ref()
                            .ok()
                            .and_then(|plan| plan.progress.get(at))
                            .and_then(super::progress::task_of)
                    });
                    let Some(task) = task else {
                        return PlanKeyAction::Flash("This note isn't about a task".to_owned());
                    };
                    let slug = slug.clone();
                    match self
                        .runs
                        .get(&slug)
                        .and_then(|run| super::agent_view::task_agent(run, task))
                    {
                        Some(agent) => self.open_agent(&slug, agent),
                        None => PlanKeyAction::Flash(format!("Task {task}'s agent hasn't started")),
                    }
                }
                KeyCode::PageUp if key.modifiers.is_empty() => {
                    *scroll = scroll.saturating_sub(10);
                    PlanKeyAction::None
                }
                KeyCode::PageDown if key.modifiers.is_empty() => {
                    *scroll = scroll.saturating_add(10);
                    PlanKeyAction::None
                }
                KeyCode::Char('e') if plain => match view {
                    PlanViewTab::Doc => PlanKeyAction::EditPlan(entry.path.clone()),
                    PlanViewTab::Script => PlanKeyAction::EditPlan(entry.path.with_extension("js")),
                    PlanViewTab::Run => PlanKeyAction::None,
                },
                KeyCode::Char('r') if plain && *view != PlanViewTab::Run => {
                    let (slug, drafted) = (slug.clone(), is_draft(entry));
                    self.revise(slug, drafted)
                }
                KeyCode::Char('s') if plain && *view != PlanViewTab::Run => {
                    let slug = slug.clone();
                    if let Some(why) = start_refusal(entry, self.runs.get(&slug)) {
                        return PlanKeyAction::Flash(why.to_owned());
                    }
                    let action = if self.came_from_elsewhere(&slug) {
                        self.hold_to_start(&slug, Instant::now())
                    } else {
                        PlanKeyAction::StartRun(slug.clone())
                    };
                    if matches!(
                        action,
                        PlanKeyAction::StartRun(_) | PlanKeyAction::StartTrusted(_)
                    ) && let Some(PaneTab::Plan { view, scroll, .. }) =
                        self.tabs.get_mut(self.active_tab)
                    {
                        *view = PlanViewTab::Run;
                        *scroll = 0;
                    }
                    action
                }
                KeyCode::Enter if key.modifiers.is_empty() && *view == PlanViewTab::Run => {
                    let slug = slug.clone();
                    let picked = self.pick.task;
                    match self.runs.get(&slug).and_then(|run| match picked {
                        Some(task) => super::agent_view::task_agent(run, task),
                        None => super::agent_view::current_agent(run),
                    }) {
                        Some(agent) => self.open_agent(&slug, agent),
                        None if picked.is_some() => {
                            PlanKeyAction::Flash("Its agent hasn't started yet".to_owned())
                        }
                        None => PlanKeyAction::Flash("No agent has started yet".to_owned()),
                    }
                }
                KeyCode::Char('o') if plain && *view == PlanViewTab::Run => {
                    let slug = slug.clone();
                    self.open_eval(&slug)
                }
                KeyCode::Char('a') if plain && *view == PlanViewTab::Run => {
                    let slug = slug.clone();
                    self.open_add(&slug)
                }
                KeyCode::Char('w') if plain && *view == PlanViewTab::Run => {
                    let slug = slug.clone();
                    match self.runs.get(&slug).and_then(PlanRunStatus::moved_task) {
                        Some(task) => PlanKeyAction::WaitForMachine {
                            task: task.number,
                            slug,
                        },
                        None => PlanKeyAction::Flash("No task has moved".to_owned()),
                    }
                }
                KeyCode::Char('p') if plain && *view == PlanViewTab::Run => {
                    let slug = slug.clone();
                    match self.runs.get(&slug).map(|run| run.state) {
                        Some(RunState::Running) => PlanKeyAction::PauseRun(slug),
                        Some(RunState::Pausing) => {
                            PlanKeyAction::Flash("Pausing once its agents finish".to_owned())
                        }
                        // Resuming carries the run on from where it stopped.
                        Some(RunState::Paused | RunState::Stopped | RunState::Failed) => {
                            PlanKeyAction::StartRun(slug)
                        }
                        Some(RunState::Done) => {
                            PlanKeyAction::Flash("This plan is done".to_owned())
                        }
                        None => PlanKeyAction::Flash("Press s in Doc to start it".to_owned()),
                    }
                }
                KeyCode::Char('S') if plain && *view == PlanViewTab::Run => {
                    let slug = slug.clone();
                    if !matches!(
                        self.runs.get(&slug).map(|run| run.state),
                        Some(RunState::Running | RunState::Pausing)
                    ) {
                        return PlanKeyAction::Flash("This plan isn't running".to_owned());
                    }
                    if armed == Some(Confirm::Stop(slug.clone())) {
                        return PlanKeyAction::StopRun(slug);
                    }
                    self.confirm = Some(Confirm::Stop(slug));
                    PlanKeyAction::Flash(
                        "S again stops it now · its agents stop where they are, and p carries \
                         it on"
                            .to_owned(),
                    )
                }
                KeyCode::Tab if key.modifiers.is_empty() => {
                    *view = view.next();
                    *scroll = 0;
                    PlanKeyAction::None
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
                // A digit answers the first card of the run, or in Doc the
                // first open question; a click can answer any of them.
                KeyCode::Char(digit @ '1'..='9')
                    if key.modifiers.is_empty() && *view == PlanViewTab::Run =>
                {
                    let choice = usize::from(digit as u8 - b'0');
                    let slug = slug.clone();
                    let card = self
                        .runs
                        .get(&slug)
                        .and_then(|run| run.cards.first())
                        .filter(|card| choice <= card.choices.len())
                        .map(|card| card.id);
                    card.map_or(PlanKeyAction::None, |card| PlanKeyAction::AnswerCard {
                        slug,
                        card,
                        choice,
                    })
                }
                KeyCode::Char(digit @ '1'..='9')
                    if key.modifiers.is_empty() && *view == PlanViewTab::Doc =>
                {
                    self.answer(0, u32::from(digit as u8 - b'0'), workspace)
                }
                _ => PlanKeyAction::None,
            },
            None => PlanKeyAction::None,
        }
    }
}

/// Whether the plan is still a draft, which planning can go on with.
pub(super) fn is_draft(entry: &PlanEntry) -> bool {
    entry
        .content
        .as_ref()
        .is_ok_and(|plan| plan.front_matter.state == PlanState::Planning)
}

/// Why `s` can't start the plan now, if it can't.
fn start_refusal(entry: &PlanEntry, run: Option<&PlanRunStatus>) -> Option<&'static str> {
    let Ok(plan) = &entry.content else {
        return Some("Fix the plan before starting it");
    };
    match run.map(|run| run.state) {
        Some(RunState::Running | RunState::Pausing) => return Some("This plan is running"),
        Some(RunState::Done) => return Some("This plan is done"),
        _ => {}
    }
    if plan.front_matter.state == PlanState::Done {
        return Some("This plan is done");
    }
    if !plan.open_questions.is_empty() {
        return Some("Answer the open questions first");
    }
    None
}

/// The list's word for a plan, with what its run says over what its file
/// says: the run knows of cards and failures first.
pub(super) fn run_list_status(file: PlanListStatus, run: Option<&PlanRunStatus>) -> PlanListStatus {
    let Some(run) = run else {
        return file;
    };
    if !run.cards.is_empty() {
        return PlanListStatus::NeedsYou;
    }
    match run.state {
        RunState::Running | RunState::Pausing => PlanListStatus::Running,
        RunState::Paused => PlanListStatus::Paused,
        RunState::Done => PlanListStatus::Done,
        RunState::Stopped => PlanListStatus::Stopped,
        RunState::Failed => PlanListStatus::Failed,
    }
}
