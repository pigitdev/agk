//! A run's state as its log leaves it: read back from the log when the run
//! starts, and kept as the run writes each new line, so the two never
//! differ.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use super::log::{CardKind, Goal, RunEvent};
use super::records::{
    AgentId, AgentStatus, Card, NewAgent, NewTask, RunState, Status, TaskId, TaskState, TaskStatus,
};
use crate::workspaces::{Attempt, HostRecord};

/// What the run's first start wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Begun {
    pub workspace: PathBuf,
    pub line: String,
    pub key: String,
    pub session: Option<String>,
}

/// A run's state.
#[derive(Debug, Default)]
pub(crate) struct Book {
    /// The task an agent began while its preceding task was under check.
    ahead: BTreeMap<AgentId, TaskId>,
    pub(super) rounds: Vec<super::Round>,
    pub(super) receipts: BTreeMap<String, crate::Receipt>,
    pub(super) batches: super::batches::Queue,
    pub(super) landings: Vec<super::changes::Landing>,
    pub begun: Option<Begun>,
    /// Where the line stood when adopted, and where the run's folders are.
    pub adopted: Option<(String, PathBuf)>,
    pub state: Option<RunState>,
    /// Its people hold it, which a restart keeps.
    pub(super) held: Option<super::Held>,
    pub(super) direct: super::direct::DirectBook,
    pub(super) agents: BTreeMap<AgentId, AgentBook>,
    pub(super) tasks: BTreeMap<TaskId, TaskBook>,
    pub(super) cards: BTreeMap<u64, (Card, CardKind)>,
    /// The workspaces answer's records, in order.
    pub host: Vec<HostRecord>,
    pub(super) questions: BTreeMap<u64, super::Asked>,
    last_card: u64,
    pub(super) steers: BTreeMap<super::SteerId, super::steers::Steer>,
    /// Lines owed by the last decision, also after a cut between lines.
    pub(super) due: std::collections::VecDeque<RunEvent>,
}

#[derive(Debug)]
pub(crate) struct AgentBook {
    pub new: NewAgent,
    pub through: usize,
    pub thread: Option<String>,
    /// Its tasks, in the order they were assigned.
    queue: Vec<TaskId>,
    /// It was ended, and takes no task again.
    pub ended: bool,
}

#[derive(Debug)]
pub(crate) struct TaskBook {
    /// Why it landed without its eval passing, until a round settles it.
    pub(super) unchecked: Option<super::Unchecked>,
    pub new: NewTask,
    pub todos: Vec<super::Todo>,
    pub last_todo: u32,
    pub own: Vec<super::TodoId>,
    pub progress: u64,
    pub returned: Option<u64>,
    pub agent: Option<AgentId>,
    /// Which try it is on, counted from 1.
    pub attempt: u32,
    pub phase: Phase,
    /// What its try has come to so far, for the stops.
    pub(super) tried: super::stops::Tried,
    /// What its eval's commands did on the commit its try started from.
    pub(super) base: Option<super::base::Base>,
    /// Its eval passed, and its commands had passed on the base too.
    pub(super) guarded: bool,
    /// What its agent hears at its next turn, besides the task.
    pub notes: Vec<Note>,
    /// It changed during the turn under way, which hears of it next.
    pub(super) changed: bool,
    /// Its last try was set aside and the next hasn't started. Setting it
    /// aside is done again first, in case the run stopped in between.
    pub aside: bool,
    /// Its agent has been told the task in full; later turns carry on.
    pub told: bool,
    /// The card it waits on.
    pub card: Option<u64>,
    /// The try its agent had open when the agent ended: its work is kept
    /// and its folder freed before the task's next turn.
    pub released: Option<Attempt>,
    /// The branch that keeps the work of an agent that ended on it, which
    /// the next agent hears of with the task.
    pub before: Option<String>,
}

impl TaskBook {
    /// Start the try's counts again, with what its base showed.
    fn fresh_try(&mut self) {
        self.tried = super::stops::Tried::default();
        self.see_base();
    }

    /// Count each failure on the try's base as one sighting of its mark,
    /// while the base is the try's own and for its present commands.
    fn see_base(&mut self) {
        let Some(base) = self
            .base
            .as_ref()
            .filter(|b| b.attempt == self.attempt && b.commands == self.new.eval.commands)
        else {
            return;
        };
        for (mark, command) in base.failures() {
            self.tried
                .sightings
                .entry(mark.clone())
                .or_insert_with(|| (command.to_owned(), 0))
                .1 += 1;
        }
    }
}

/// Where a task is in its loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// No turn yet.
    Queued,
    /// A turn is due; its notes say why.
    Turn,
    /// A turn is under way.
    Working,
    /// The turn ended; its work is to be kept.
    Completing,
    /// Its work is kept; the eval's commands are to run.
    Evaluating,
    /// The eval passed; its work is to land.
    Landing,
    /// Stuck, for this reason, on a card.
    Waiting(String),
    /// Failed, for this reason, on a card.
    Failed(String),
    Landed(Option<String>),
    Dropped,
}

/// Why a task's agent has another turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Note {
    /// The run stopped while it worked.
    CarryOn,
    /// An eval command failed.
    EvalFailed {
        command: String,
        ending: String,
        log: PathBuf,
    },
    /// Its work conflicted with what landed meanwhile.
    SetAside { saved: String, files: Vec<String> },
    /// The workspaces answer handed it this first.
    Back(String),
    /// The task changed.
    Changed,
    /// The person asked for another go.
    Retried,
    /// The try stopped for this reason and starts afresh, in a new
    /// conversation, with what it came to.
    Restarted {
        why: super::stops::Stop,
        tried: Vec<String>,
    },
}

/// What a task's worker does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Turn,
    Complete,
    Eval,
    Land,
}

impl Book {
    pub(crate) fn read(events: impl IntoIterator<Item = RunEvent>) -> Self {
        let mut book = Self::default();
        for event in events {
            book.apply(&event);
        }
        book
    }

    pub(super) fn finish_writing(&mut self, log: &super::log::RunLog) -> anyhow::Result<()> {
        while let Some(next) = self.due.front().cloned() {
            log.add(&next)?;
            self.apply(&next);
        }
        Ok(())
    }

    pub(crate) fn apply(&mut self, event: &RunEvent) {
        if self.due.front() == Some(event) {
            self.due.pop_front();
        } else if !matches!(event, RunEvent::Host { .. }) {
            // Older logs have no to-do lines after a failure or conflict.
            self.due.clear();
        }
        if self.late(event) {
            return;
        }
        match event {
            RunEvent::WorkspaceConflict { task, paths } => {
                self.close_owed(*task, true);
                if !paths.is_empty() {
                    let files = paths
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.owe(
                        *task,
                        format!("Resolve the conflict in {files}"),
                        super::Owed::Conflict {
                            paths: paths.clone(),
                        },
                    );
                }
            }
            RunEvent::ApprovalRequired { task } => {
                self.batches.approval.insert(*task);
            }
            RunEvent::BatchStarted { tasks, number } => {
                self.batches.active.clone_from(tasks);
                self.batches.active_number = *number;
                self.batches.number = self.batches.number.max(*number);
                for id in tasks {
                    if let Some(t) = self.tasks.get_mut(id) {
                        t.phase = Phase::Landing;
                    }
                }
            }
            RunEvent::BatchChecking { tasks } => {
                self.batches.checking.clone_from(tasks);
                for task in tasks {
                    if let Some(agent) = self.task(*task).and_then(|t| t.agent) {
                        self.advance(agent);
                    }
                }
            }
            RunEvent::RoundStarted { round } => self.rounds.push(*round.clone()),
            RunEvent::RoundChecked { key, receipt } => {
                if let Some(r) = self.rounds.last_mut().filter(|r| &r.key == key) {
                    r.receipts.push(*receipt.clone());
                }
            }
            RunEvent::RoundFinished { key, result } => {
                if let Some(r) = self.rounds.last_mut().filter(|r| &r.key == key) {
                    r.result = Some(result.clone());
                }
            }
            RunEvent::RoundSettled { task, .. } => {
                if let Some(t) = self.tasks.get_mut(task) {
                    t.unchecked = None;
                }
            }
            RunEvent::BatchProposed { proposal: p } => {
                self.last_card = self.last_card.max(p.card);
                self.batches.active.clear();
                self.batches.checking.clear();
                self.batches.proposals.insert(p.task, *p.clone());
                if let Some(t) = self.tasks.get_mut(&p.task) {
                    t.phase = Phase::Waiting("Waiting for landing approval".into());
                    t.card = Some(p.card);
                }
                self.cards.insert(
                    p.card,
                    (
                        Card {
                            id: p.card,
                            task: Some(p.task),
                            title: format!("Land task {}?", p.task),
                            detail: Some(format!("Commit {}", p.receipt.commit)),
                            choices: vec!["Land".into(), "Return to the agent".into()],
                        },
                        CardKind::Approval,
                    ),
                );
            }
            RunEvent::BatchApproved { .. } => {}
            RunEvent::BatchFinished { window, results } => {
                self.batches.window = *window;

                self.batches.checking.clear();
                for id in self.batches.active.drain(..) {
                    self.batches.proposals.remove(&id);
                    if let Some(t) = self.tasks.get_mut(&id) {
                        t.phase = Phase::Evaluating;
                    }
                }
                self.due.extend(results.iter().cloned());
            }
            RunEvent::Direct { agent, change } => self.apply_direct(*agent, change),
            RunEvent::Steered {
                steer,
                agent,
                task,
                by,
                text,
            } => self.steered(*steer, *agent, *task, by, text),
            RunEvent::SteerRead { steer } | RunEvent::SteerCarried { steer, .. } => {
                self.read_steer(*steer);
            }
            RunEvent::Absorbed { steer, how } => self.absorbed(*steer, how),
            RunEvent::OwnSteps { task, steps } => self.rewrite(*task, steps),
            RunEvent::TodoAdded {
                announce,
                task,
                todo,
                text,
                from,
            } => {
                if let Some(task) = self.tasks.get_mut(task) {
                    task.progress += 1;
                    if matches!(task.phase, Phase::Completing | Phase::Evaluating) {
                        task.phase = Phase::Turn;
                    }
                    task.last_todo = task.last_todo.max(todo.0);
                    task.todos.push(super::Todo {
                        id: *todo,
                        text: text.clone(),
                        from: from.clone(),
                        state: super::TodoState::Open,
                    });
                    task.todos.sort_by_key(|item| item.id);
                }
                if *announce {
                    self.announce(*task, *todo, text);
                }
            }
            RunEvent::TodoMoved { task, todo, state } => {
                if let Some(t) = self.tasks.get_mut(task)
                    && let Some(item) = t.todos.iter_mut().find(|item| item.id == *todo)
                    && item.state != *state
                {
                    t.progress += 1;
                    item.state = state.clone();
                    if matches!(state, super::TodoState::Open | super::TodoState::Doing)
                        && matches!(t.phase, Phase::Completing | Phase::Evaluating)
                    {
                        t.phase = Phase::Turn;
                    }
                }
            }
            RunEvent::SteerRefused { .. } | RunEvent::SteerLate { .. } => {}
            RunEvent::Started {
                workspace,
                line,
                key,
                session,
            } => {
                self.begun = Some(Begun {
                    workspace: workspace.clone(),
                    line: line.clone(),
                    key: key.clone(),
                    session: session.clone(),
                });
                self.state = Some(RunState::Running);
            }
            RunEvent::Adopted { base, folder } => {
                self.adopted = Some((base.clone(), folder.clone()));
            }
            RunEvent::Resumed => {
                self.state = Some(RunState::Running);
                // A turn under way when the run stopped starts again, and
                // what it asked goes with it.
                self.cut_turns();
            }
            RunEvent::Paused => self.state = Some(RunState::Paused),
            RunEvent::Stopped => self.state = Some(RunState::Stopped),
            RunEvent::Held(held) => self.hold(held),
            RunEvent::WentOn { .. } => self.held = None,
            RunEvent::ChangeHeard { task } => {
                if let Some(task) = self.tasks.get_mut(task) {
                    task.changed = false;
                }
            }
            RunEvent::AgentAdded { agent, new } => {
                self.agents.insert(
                    *agent,
                    AgentBook {
                        new: new.clone(),
                        thread: None,
                        through: 0,
                        queue: Vec::new(),
                        ended: false,
                    },
                );
            }
            RunEvent::AgentChanged { agent, change } => {
                let Some(agent) = self.agents.get_mut(agent) else {
                    return;
                };
                if let Some(name) = &change.name {
                    agent.new.name.clone_from(name);
                }
                if let Some(model) = &change.model {
                    agent.new.model.clone_from(model);
                }
                if let Some(effort) = change.effort {
                    agent.new.effort = effort;
                }
                if let Some(profile) = change.profile {
                    agent.new.profile = profile;
                }
                if let Some(about) = &change.about {
                    agent.new.about.clone_from(about);
                }
            }
            RunEvent::AgentEnded { agent, saved } => self.end(*agent, saved.as_deref()),
            RunEvent::TaskAdded { task, new } => {
                self.tasks.insert(
                    *task,
                    TaskBook {
                        unchecked: None,
                        new: new.clone(),
                        agent: None,
                        todos: Vec::new(),
                        last_todo: 0,
                        own: Vec::new(),
                        progress: 0,
                        returned: None,
                        attempt: 1,
                        phase: Phase::Queued,
                        tried: super::stops::Tried::default(),
                        base: None,
                        guarded: false,
                        notes: Vec::new(),
                        changed: false,
                        aside: false,
                        told: false,
                        card: None,
                        released: None,
                        before: None,
                    },
                );
            }
            RunEvent::TaskChanged { task, change } => {
                let Some(task) = self.tasks.get_mut(task) else {
                    return;
                };
                if let Some(sentence) = &change.sentence {
                    task.new.sentence.clone_from(sentence);
                }
                if let Some(goal) = &change.goal {
                    task.new.goal.clone_from(goal);
                }
                if let Some(eval) = &change.eval {
                    task.new.eval = eval.clone();
                }
                if let Some(milestone) = change.milestone {
                    task.new.milestone = milestone;
                }
                if let Some(after) = change.after {
                    task.new.after = after;
                }
                if !change.says_more() {
                    return;
                }
                match task.phase {
                    Phase::Working => task.changed = true,
                    Phase::Completing | Phase::Evaluating => {
                        task.phase = Phase::Turn;
                        task.notes.push(Note::Changed);
                    }
                    Phase::Turn | Phase::Waiting(_) | Phase::Failed(_) if task.told => {
                        task.notes.push(Note::Changed);
                    }
                    _ => {}
                }
            }
            RunEvent::TaskDropped { task } => {
                self.batches.proposals.remove(task);
                self.ahead.retain(|_, t| t != task);
                if let Some(book) = self.tasks.get_mut(task) {
                    book.phase = Phase::Dropped;
                    book.card = None;
                }
                self.cards.retain(|_, (card, _)| card.task != Some(*task));
            }
            RunEvent::Assigned { task, agent } => {
                let Some(book) = self.tasks.get_mut(task) else {
                    return;
                };
                if let Some(before) = book.agent.replace(*agent)
                    && let Some(before) = self.agents.get_mut(&before)
                {
                    before.queue.retain(|queued| queued != task);
                }
                if let Some(agent) = self.agents.get_mut(agent)
                    && !agent.queue.contains(task)
                {
                    agent.queue.push(*task);
                }
                self.advance(*agent);
            }
            RunEvent::TurnStarted {
                through,
                task,
                attempt,
                agent,
                thread,
            } => {
                if let Some(agent) = self.agents.get_mut(agent) {
                    agent.through = *through;
                    agent.thread = Some(thread.clone());
                }
                if let Some(task) = self.tasks.get_mut(task) {
                    task.phase = Phase::Working;
                    task.attempt = *attempt;
                    task.notes.clear();
                    task.changed = false;
                    task.aside = false;
                    task.told = true;
                    task.released = None;
                    task.before = None;
                }
            }
            RunEvent::TurnEnded {
                task,
                goal,
                spent_ms,
            } => {
                let mut unread = self.unread(*task).next().is_some();
                for asked in self.questions.values_mut().filter(|q| q.task == *task) {
                    asked.turn_gone = true;
                    unread = true;
                }
                let Some(task) = self.tasks.get_mut(task) else {
                    return;
                };
                if matches!(task.phase, Phase::Dropped | Phase::Landed(_)) {
                    return;
                }
                task.tried.spent_ms = task.tried.spent_ms.saturating_add(*spent_ms);
                if let Goal::Unchecked { reason } = goal {
                    task.tried.reason = Some(reason.clone());
                }
                if std::mem::take(&mut task.changed) {
                    task.phase = Phase::Turn;
                    task.notes.push(Note::Changed);
                } else if unread {
                    task.phase = Phase::Turn;
                } else if task.open() && !matches!(goal, Goal::Stuck { .. }) {
                    task.returned = Some(task.progress);
                    task.phase = Phase::Turn;
                } else if let Goal::Stuck { reason } = goal {
                    task.phase = Phase::Waiting(reason.clone());
                } else {
                    task.phase = Phase::Completing;
                }
            }
            RunEvent::Back { task, message } => {
                if let Some(task) = self.tasks.get_mut(task) {
                    task.phase = Phase::Turn;
                    task.notes.push(Note::Back(message.clone()));
                }
            }
            RunEvent::Completed { task, .. } => {
                self.ahead.retain(|_, t| t != task);
                if let Some(entry) = self.tasks.get_mut(task)
                    && entry.phase == Phase::Completing
                {
                    self.batches.waiting.retain(|t| t != task);
                    self.batches.waiting.push(*task);
                    entry.phase = Phase::Evaluating;
                }
            }
            RunEvent::EvalRecorded { task, receipt } => {
                self.receipts
                    .insert(receipt.commit.clone(), *receipt.clone());
                if matches!(receipt.outcome, crate::evals::Outcome::Failed { .. })
                    && let Some(task) = self.tasks.get_mut(task)
                {
                    task.tried
                        .failed_trees
                        .insert(receipt.tree.clone(), *receipt.clone());
                }
            }
            RunEvent::BaseChecked {
                task,
                attempt,
                commands,
                results,
            } => {
                if let Some(task) = self.tasks.get_mut(task)
                    && task.attempt == *attempt
                {
                    task.base = Some(super::base::Base {
                        attempt: *attempt,
                        commands: commands.clone(),
                        results: results.clone(),
                    });
                    task.see_base();
                }
            }
            RunEvent::EvalPassed { task, .. }
            | RunEvent::EvalTimedOut { task, .. }
            | RunEvent::EvalUnchecked { task, .. } => {
                if self
                    .task(*task)
                    .is_some_and(|t| t.phase == Phase::Evaluating)
                {
                    self.close_owed(*task, false);
                }
                if let Some(task) = self.tasks.get_mut(task)
                    && task.phase == Phase::Evaluating
                {
                    task.unchecked = match event {
                        RunEvent::EvalTimedOut { .. } => Some(super::Unchecked::TimedOut),
                        RunEvent::EvalUnchecked { why, .. } => Some(why.clone()),
                        _ => None,
                    };
                    task.guarded = matches!(event, RunEvent::EvalPassed { guarded: true, .. });
                    task.phase = Phase::Landing;
                }
            }
            RunEvent::EvalFailed {
                task,
                command,
                ending,
                log,
                mark,
            } => {
                self.owe(
                    *task,
                    format!("Make `{command}` pass"),
                    super::Owed::EvalFailed {
                        command: command.clone(),
                        log: log.clone(),
                    },
                );
                if let Some(task) = self.tasks.get_mut(task) {
                    task.tried.failed_evals += 1;
                    if let Some(mark) = mark {
                        task.tried
                            .sightings
                            .entry(mark.clone())
                            .or_insert_with(|| (command.clone(), 0))
                            .1 += 1;
                    }
                    task.phase = Phase::Turn;
                    task.notes.push(Note::EvalFailed {
                        command: command.clone(),
                        ending: ending.clone(),
                        log: log.clone(),
                    });
                }
            }
            RunEvent::Landed {
                task,
                commit,
                files,
            } => {
                self.batches.waiting.retain(|t| t != task);
                if let Some(entry) = self.task(*task)
                    && let Some(commit) = commit
                {
                    self.landings.push(super::changes::Landing {
                        task: *task,
                        agent: entry.agent,
                        sentence: entry.new.sentence.clone(),
                        commit: commit.clone(),
                        files: files.clone(),
                    });
                }
                self.close_owed(*task, true);
                if let Some(task) = self.tasks.get_mut(task) {
                    task.phase = Phase::Landed(commit.clone());
                    task.card = None;
                }
            }
            RunEvent::SetAside { task, saved, files } => {
                self.owe(
                    *task,
                    format!("Resolve the conflict in {}", files.join(", ")),
                    super::Owed::Conflict {
                        paths: files.iter().map(PathBuf::from).collect(),
                    },
                );
                if let Some(task) = self.tasks.get_mut(task) {
                    task.attempt += 1;
                    task.fresh_try();
                    task.phase = Phase::Turn;
                    task.aside = true;
                    task.notes.push(Note::SetAside {
                        saved: saved.clone(),
                        files: files.clone(),
                    });
                }
            }
            RunEvent::TaskFailed { task, reason } => {
                if let Some(task) = self.tasks.get_mut(task) {
                    task.phase = Phase::Failed(reason.clone());
                }
            }
            RunEvent::TryStopped { .. } => {}
            RunEvent::Restarted { task, why } => self.restart(*task, why),
            RunEvent::Retried { task } => {
                self.cards.retain(|_, (c, _)| c.task != Some(*task));
                if let Some(task) = self.tasks.get_mut(task) {
                    task.phase = Phase::Turn;
                    task.fresh_try();
                    task.returned = None;
                    task.card = None;
                    task.notes.push(Note::Retried);
                }
            }
            RunEvent::Asked {
                question,
                lean,
                thread,
                agent,
                card,
                task,
                kind,
                title,
                detail,
                choices,
            } => {
                self.last_card = self.last_card.max(*card);
                if let (Some(question), Some(agent), Some(task)) = (question, agent, task) {
                    self.questions.insert(
                        *card,
                        super::Asked {
                            card: *card,
                            task: *task,
                            agent: *agent,
                            thread: thread.clone(),
                            question: question.clone(),
                            lean: lean.clone(),
                            choices: choices.clone(),
                            turn_gone: false,
                        },
                    );
                    return;
                }
                if *kind != CardKind::Turn
                    && !matches!(
                        task.and_then(|id| self.task(id)).map(|t| &t.phase),
                        Some(Phase::Waiting(_) | Phase::Failed(_))
                    )
                {
                    return;
                }
                self.cards.insert(
                    *card,
                    (
                        Card {
                            id: *card,
                            task: *task,
                            title: title.clone(),
                            detail: detail.clone(),
                            choices: choices.clone(),
                        },
                        *kind,
                    ),
                );
                if *kind != CardKind::Turn
                    && let Some(task) = task.and_then(|task| self.tasks.get_mut(&task))
                {
                    task.card = Some(*card);
                }
            }
            RunEvent::AnswerRefused { card, .. } => {
                self.questions.remove(card);
            }
            RunEvent::Answered {
                card,
                choice,
                text,
                by,
                basis,
                adds,
            } => {
                if let Some(by) = by
                    && let Some(asked) = self.questions.remove(card)
                {
                    self.answered(
                        asked,
                        &super::Answer {
                            choice: *choice,
                            text: text.clone(),
                            by: by.clone(),
                            basis: basis.clone(),
                            adds: adds.clone(),
                        },
                    );
                    return;
                }
                if let Some((card, kind)) = self.cards.remove(card)
                    && let Some(task) = card.task.and_then(|task| self.tasks.get_mut(&task))
                    && task.card == Some(card.id)
                {
                    task.card = None;
                    if kind == CardKind::Approval
                        && let Some(id) = card.task
                    {
                        if *choice == Some(0) {
                            if let Some(p) = self.batches.proposals.get_mut(&id)
                                && p.card == card.id
                            {
                                p.accepted = true;
                                task.phase = Phase::Evaluating;
                            }
                        } else {
                            self.batches.proposals.remove(&id);
                            task.phase = Phase::Turn;
                            task.notes.push(Note::Back(
                                text.clone()
                                    .unwrap_or_else(|| "The person declined this commit.".into()),
                            ));
                        }
                    }
                }
            }
            RunEvent::Host { kind, body } => self.host.push(HostRecord {
                kind: kind.clone(),
                body: body.clone(),
            }),
        }
    }

    /// Whether `event` comes from a turn of an agent that has since ended,
    /// or from what followed it, which no longer counts.
    fn late(&self, event: &RunEvent) -> bool {
        let released = |task: &TaskId| {
            self.tasks
                .get(task)
                .is_some_and(|task| task.released.is_some())
        };
        match event {
            RunEvent::TurnStarted { task, agent, .. } => {
                self.agents.get(agent).is_none_or(|agent| agent.ended)
                    || self
                        .tasks
                        .get(task)
                        .is_some_and(|task| task.agent != Some(*agent))
            }
            RunEvent::TurnEnded { task, .. }
            | RunEvent::Back { task, .. }
            | RunEvent::Completed { task, .. }
            | RunEvent::EvalTimedOut { task, .. }
            | RunEvent::EvalUnchecked { task, .. }
            | RunEvent::EvalPassed { task, .. }
            | RunEvent::BaseChecked { task, .. }
            | RunEvent::EvalFailed { task, .. }
            | RunEvent::TryStopped { task, .. }
            | RunEvent::Restarted { task, .. }
            | RunEvent::Landed { task, .. }
            | RunEvent::SetAside { task, .. }
            | RunEvent::TaskFailed { task, .. }
            | RunEvent::Asked {
                task: Some(task), ..
            } => released(task),
            _ => false,
        }
    }

    /// End `agent`. Each task it held that isn't over goes back to the
    /// queue with no agent, and its cards go. The one it was on leaves its
    /// try to be put away before its next turn, on a try of its own; the
    /// next agent hears it in full, and of `saved`, where the work is kept,
    /// when the agent that ended had worked on it.
    fn end(&mut self, agent: AgentId, saved: Option<&str>) {
        let open = self.open_try(agent);
        self.ahead.remove(&agent);
        let Some(book) = self.agents.get_mut(&agent) else {
            return;
        };
        book.ended = true;
        let held = std::mem::take(&mut book.queue);
        for id in held {
            self.batches.proposals.remove(&id);
            let Some(task) = self.tasks.get_mut(&id) else {
                continue;
            };
            if matches!(task.phase, Phase::Landed(_) | Phase::Dropped) {
                continue;
            }
            if let Some((current, attempt)) = open
                && current == id
            {
                task.released = Some(attempt);
                task.before = saved.filter(|_| task.told).map(str::to_owned);
                if !task.aside {
                    task.attempt += 1;
                }
            }
            task.agent = None;
            // The next agent's own list cannot withdraw this one's steps.
            task.own.clear();
            task.returned = None;
            task.phase = Phase::Queued;
            task.fresh_try();
            task.notes.clear();
            task.changed = false;
            task.aside = false;
            task.told = false;
            task.card = None;
            self.cards.retain(|_, (card, _)| card.task != Some(id));
        }
    }

    /// Start `task`'s try afresh after it stopped for `why`: its agent's
    /// next turn opens a new conversation in the same folder, hears every
    /// task it holds in full, and hears what this try came to. The counts
    /// and the clock start again; the fresh start is counted.
    fn restart(&mut self, task: TaskId, why: &super::stops::Stop) {
        let Some(entry) = self.tasks.get_mut(&task) else {
            return;
        };
        let tried = std::mem::take(&mut entry.tried);
        entry.tried.restarts = tried.restarts + 1;
        entry.see_base();
        entry.phase = Phase::Turn;
        entry.notes.push(Note::Restarted {
            why: why.clone(),
            tried: tried.summary(),
        });
        let Some(agent) = entry.agent else {
            return;
        };
        if let Some(book) = self.agents.get_mut(&agent) {
            book.thread = None;
        }
        for held in self.tasks.values_mut().filter(|t| t.agent == Some(agent)) {
            held.told = false;
        }
    }

    /// The task `agent` is on and the try it has open there, which is the
    /// one set aside when its next hasn't started.
    pub(crate) fn open_try(&self, agent: AgentId) -> Option<(TaskId, Attempt)> {
        let task = self.current(agent)?;
        let book = self.tasks.get(&task)?;
        let number = if book.aside {
            book.attempt.saturating_sub(1)
        } else {
            book.attempt
        };
        Some((
            task,
            Attempt {
                task: task.0,
                number,
                agent: Some(agent.0),
            },
        ))
    }

    /// Whether `agent` is there, hasn't ended, and still has `task`.
    pub(crate) fn holds(&self, agent: AgentId, task: TaskId) -> bool {
        self.agents.get(&agent).is_some_and(|book| !book.ended)
            && self
                .tasks
                .get(&task)
                .is_some_and(|book| book.agent == Some(agent))
    }

    /// The open cards about any of `tasks`.
    pub(crate) fn cards_about(&self, tasks: &[TaskId]) -> Vec<u64> {
        self.cards
            .values()
            .filter(|(card, _)| card.task.is_some_and(|task| tasks.contains(&task)))
            .map(|(card, _)| card.id)
            .collect()
    }

    /// The tasks `agent` holds that aren't over, in the order they were
    /// assigned.
    pub(crate) fn held(&self, agent: AgentId) -> Vec<TaskId> {
        self.agents.get(&agent).map_or_else(Vec::new, |book| {
            book.queue
                .iter()
                .copied()
                .filter(|task| {
                    self.tasks.get(task).is_some_and(|task| {
                        !matches!(task.phase, Phase::Landed(_) | Phase::Dropped)
                    })
                })
                .collect()
        })
    }

    /// Whether an agent that hasn't ended, other than `except`, is named
    /// `name`.
    pub(crate) fn named(&self, name: &str, except: Option<AgentId>) -> bool {
        self.agents.iter().any(|(id, agent)| {
            Some(*id) != except && !agent.ended && agent.new.name.trim() == name.trim()
        })
    }

    pub(crate) fn next_task(&self) -> TaskId {
        TaskId(
            self.tasks
                .keys()
                .next_back()
                .map_or(0, |task| task.0)
                .max(self.direct.reserved)
                + 1,
        )
    }

    pub(crate) fn next_agent(&self) -> AgentId {
        AgentId(self.agents.keys().next_back().map_or(0, |agent| agent.0) + 1)
    }

    pub(crate) fn next_card(&self) -> u64 {
        self.last_card + 1
    }

    pub(crate) fn task(&self, task: TaskId) -> Option<&TaskBook> {
        self.tasks.get(&task)
    }

    pub(crate) fn agent(&self, agent: AgentId) -> Option<&AgentBook> {
        self.agents.get(&agent)
    }

    pub(crate) fn card(&self, card: u64) -> Option<(&Card, CardKind)> {
        self.cards.get(&card).map(|(card, kind)| (card, *kind))
    }

    /// What the task's try has come to so far.
    pub(crate) fn tried(&self, task: TaskId) -> Option<&super::stops::Tried> {
        self.tasks.get(&task).map(|task| &task.tried)
    }

    /// The task's `commands` passed on its try's base too.
    pub(crate) fn guarded(&self, task: TaskId, commands: &[String]) -> bool {
        self.tasks.get(&task).is_some_and(|t| {
            t.base
                .as_ref()
                .is_some_and(|base| base.guards(t.attempt, commands))
        })
    }

    /// A try whose base is due: its agent is at work or its work is on
    /// the way to landing, its eval has commands, and its base hasn't been
    /// checked for those commands, nor started in `started`.
    pub(crate) fn base_due(
        &self,
        started: &HashSet<(TaskId, u32, Vec<String>)>,
    ) -> Option<(Attempt, Vec<String>)> {
        self.tasks.iter().find_map(|(id, t)| {
            let commands = &t.new.eval.commands;
            let checked = t
                .base
                .as_ref()
                .is_some_and(|b| b.attempt == t.attempt && &b.commands == commands);
            (matches!(
                t.phase,
                Phase::Working | Phase::Completing | Phase::Evaluating
            ) && !commands.is_empty()
                && !checked
                && !started.contains(&(*id, t.attempt, commands.clone())))
            .then(|| Some((self.attempt(*id)?, commands.clone())))
            .flatten()
        })
    }

    /// The task's try `attempt` hasn't reached its landing yet.
    pub(crate) fn before_landing(&self, attempt: Attempt) -> bool {
        self.attempt(TaskId(attempt.task)) == Some(attempt)
            && self.task(TaskId(attempt.task)).is_some_and(|t| {
                matches!(
                    t.phase,
                    Phase::Turn | Phase::Working | Phase::Completing | Phase::Evaluating
                )
            })
    }

    /// The try the task is on.
    pub(crate) fn attempt(&self, task: TaskId) -> Option<Attempt> {
        let book = self.tasks.get(&task)?;
        Some(Attempt {
            task: task.0,
            number: book.attempt,
            agent: book.agent.map(|agent| agent.0),
        })
    }

    // One working folder, one turn. A frozen predecessor may need another
    // turn but it never displaces a successor while that successor writes.
    fn advance(&mut self, agent: AgentId) {
        let mut held = self.held(agent).into_iter();
        if let Some(front) = held.next()
            && self.batches.checking.contains(&front)
            && let Some(next) = held.find(|task| self.waits_for(*task).is_none())
            && self.task(next).is_some_and(|t| t.phase == Phase::Queued)
        {
            self.ahead.insert(agent, next);
        }
    }

    /// The task that `task` waits for, while it hasn't started and the
    /// other isn't over.
    pub(crate) fn waits_for(&self, task: TaskId) -> Option<TaskId> {
        let entry = self.tasks.get(&task)?;
        let after = entry.new.after.filter(|_| entry.phase == Phase::Queued)?;
        self.tasks
            .get(&after)
            .is_some_and(|other| !matches!(other.phase, Phase::Landed(_) | Phase::Dropped))
            .then_some(after)
    }

    /// Refused when `task` can't wait for `after`: there is no such task, it
    /// is the task itself, it was dropped, or it waits for `task` in turn.
    pub(crate) fn may_wait(&self, task: TaskId, after: TaskId) -> anyhow::Result<()> {
        anyhow::ensure!(task != after, "A task can't wait for itself");
        let Some(other) = self.tasks.get(&after) else {
            anyhow::bail!("There is no task {after} to wait for");
        };
        anyhow::ensure!(other.phase != Phase::Dropped, "Task {after} was dropped");
        let mut next = other.new.after;
        // Each step is an earlier link, and a chain has no more than every task.
        for _ in 0..self.tasks.len() {
            let Some(link) = next else { return Ok(()) };
            anyhow::ensure!(link != task, "Task {after} waits for task {task}");
            next = self.tasks.get(&link).and_then(|link| link.new.after);
        }
        Ok(())
    }

    /// The task whose turn owns the agent, or the oldest task it holds that
    /// can start. One that has started comes before one that waited for
    /// another meanwhile.
    pub(crate) fn current(&self, agent: AgentId) -> Option<TaskId> {
        if self.direct.held(agent) {
            return None;
        }
        if let Some(next) = self.ahead.get(&agent)
            && self.holds(agent, *next)
        {
            return Some(*next);
        }
        let queue = &self.agents.get(&agent)?.queue;
        let under_way = |task: &TaskId| {
            self.tasks.get(task).is_some_and(|task| {
                !matches!(
                    task.phase,
                    Phase::Queued | Phase::Landed(_) | Phase::Dropped
                )
            })
        };
        let can_start = |task: &TaskId| {
            self.tasks
                .get(task)
                .is_some_and(|entry| entry.phase == Phase::Queued)
                && self.waits_for(*task).is_none()
        };
        queue
            .iter()
            .copied()
            .find(under_way)
            .or_else(|| queue.iter().copied().find(can_start))
    }

    /// What the task's worker does next, or `None` when it waits or is over.
    pub(crate) fn step(&self, task: TaskId) -> Option<Step> {
        match self.tasks.get(&task)?.phase {
            Phase::Queued | Phase::Turn | Phase::Working => Some(Step::Turn),
            Phase::Completing => Some(Step::Complete),
            Phase::Evaluating => Some(Step::Eval),
            Phase::Landing => Some(Step::Land),
            Phase::Waiting(_) | Phase::Failed(_) | Phase::Landed(_) | Phase::Dropped => None,
        }
    }

    /// The agents with work to do that no worker has yet, each with its task.
    pub(crate) fn ready(&self, running: &HashSet<AgentId>) -> Vec<(AgentId, TaskId)> {
        self.agents
            .iter()
            .filter(|(agent, book)| !book.ended && !running.contains(agent))
            .map(|(agent, _)| agent)
            .filter_map(|agent| {
                let task = self.current(*agent)?;
                self.step(task).map(|_| (*agent, task))
            })
            .collect()
    }

    pub(crate) fn status(&self, line: &str) -> Status {
        Status {
            line: line.to_owned(),
            state: match &self.held {
                Some(held) if held.stopped => RunState::Stopped,
                Some(_) => RunState::Paused,
                None => self.state.unwrap_or(RunState::Running),
            },
            held: self.held.clone(),
            tasks: self
                .tasks
                .iter()
                .map(|(id, task)| TaskStatus {
                    unchecked: task.unchecked.is_some(),
                    unchecked_why: task.unchecked.clone(),
                    guarded: task.guarded,
                    id: *id,
                    sentence: task.new.sentence.clone(),
                    goal: task.new.goal.clone(),
                    eval: task.new.eval.clone(),
                    origin: task.new.origin.clone(),
                    milestone: task.new.milestone,
                    after: task.new.after,
                    agent: task.agent,
                    state: match &task.phase {
                        Phase::Queued => TaskState::Queued,
                        Phase::Turn
                        | Phase::Working
                        | Phase::Completing
                        | Phase::Evaluating
                        | Phase::Landing => TaskState::Working,
                        Phase::Waiting(reason) => TaskState::Waiting {
                            reason: reason.clone(),
                        },
                        Phase::Failed(reason) => TaskState::Failed {
                            reason: reason.clone(),
                        },
                        Phase::Landed(commit) => TaskState::Landed {
                            commit: commit.clone(),
                        },
                        Phase::Dropped => TaskState::Dropped,
                    },
                    attempt: task.attempt,
                    todos: task.todos.clone(),
                })
                .collect(),
            agents: self
                .agents
                .iter()
                .map(|(id, agent)| AgentStatus {
                    direct: self.direct.work.get(id).cloned(),
                    id: *id,
                    name: agent.new.name.clone(),
                    harness: agent.new.harness.clone(),
                    model: agent.new.model.clone(),
                    effort: agent.new.effort,
                    profile: agent.new.profile,
                    about: agent.new.about.clone(),
                    task: self.current(*id),
                    thread: agent.thread.clone(),
                    ended: agent.ended,
                })
                .collect(),
            cards: self.cards.values().map(|(card, _)| card.clone()).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use agenkitty_core::ToolProfile;
    use agk_core::ThinkingLevel;

    use super::*;
    use crate::run::log::{DROP_IT, task_choices};
    use crate::run::records::{Eval, TaskChange};

    fn agent() -> RunEvent {
        RunEvent::AgentAdded {
            agent: AgentId(1),
            new: NewAgent {
                name: "Ada".to_owned(),
                harness: "claude".to_owned(),
                model: "opus".to_owned(),
                effort: ThinkingLevel::Medium,
                profile: ToolProfile::default(),
                about: String::new(),
            },
        }
    }

    fn task(id: u32) -> RunEvent {
        RunEvent::TaskAdded {
            task: TaskId(id),
            new: NewTask {
                sentence: format!("Do thing {id}"),
                goal: format!("Thing {id} is done"),
                eval: Eval {
                    reading: Vec::new(),
                    commands: vec!["true".to_owned()],
                },
                ..NewTask::default()
            },
        }
    }

    fn started(task: u32, attempt: u32) -> RunEvent {
        RunEvent::TurnStarted {
            through: 0,
            task: TaskId(task),
            attempt,
            agent: AgentId(1),
            thread: "thread-1".to_owned(),
        }
    }

    #[test]
    fn a_log_from_before_the_marks_replays_with_its_counts() {
        let old: RunEvent = serde_json::from_str(
            r#"{"event":"eval_failed","task":1,"command":"true","ending":"exit 1","log":"e.log"}"#,
        )
        .expect("an old line reads");
        let ended: RunEvent =
            serde_json::from_str(r#"{"event":"turn_ended","task":1,"goal":{"outcome":"met"}}"#)
                .expect("an old line reads");
        let mut events = vec![
            agent(),
            task(1),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
        ];
        for _ in 0..2 {
            events.extend([
                started(1, 1),
                ended.clone(),
                RunEvent::Completed {
                    task: TaskId(1),
                    commit: Some("abc".to_owned()),
                },
                old.clone(),
            ]);
        }
        let book = Book::read(events);
        let tried = book.tried(TaskId(1)).expect("the task");
        assert_eq!(tried.failed_evals, 2);
        assert!(tried.sightings.is_empty(), "an old failure has no mark");
        assert_eq!(tried.spent_ms, 0);
        assert_eq!(tried.due(&super::super::Limits::default()), None);
    }

    #[test]
    fn a_failed_receipts_tree_is_kept_for_its_try_only() {
        use crate::evals::{EnvironmentDigest, JobId, LocalSettings, Outcome, Queue, Receipt};
        let failed = Receipt {
            job: JobId(3),
            reading: vec![],
            commands: vec!["true".into()],
            environment: EnvironmentDigest("here".into()),
            settings: Some(LocalSettings::default().public()),
            tree: "tree".into(),
            commit: "one".into(),
            logs: vec![],
            elapsed: std::time::Duration::ZERO,
            queue: Queue::Fast,
            outcome: Outcome::Failed {
                command: "true".into(),
                ending: "exit 1".into(),
                log: "e.log".into(),
            },
        };
        let mut book = Book::read([
            agent(),
            task(1),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
            RunEvent::EvalRecorded {
                task: TaskId(1),
                receipt: Box::new(failed.clone()),
            },
            RunEvent::EvalRecorded {
                task: TaskId(1),
                receipt: Box::new(Receipt {
                    tree: "other".into(),
                    commit: "two".into(),
                    outcome: Outcome::Passed,
                    ..failed.clone()
                }),
            },
        ]);
        let trees = &book.tried(TaskId(1)).expect("the task").failed_trees;
        assert_eq!(trees.keys().collect::<Vec<_>>(), ["tree"]);
        book.apply(&RunEvent::SetAside {
            task: TaskId(1),
            saved: "kept".into(),
            files: vec![],
        });
        assert!(
            book.tried(TaskId(1))
                .expect("the task")
                .failed_trees
                .is_empty()
        );
    }

    fn base(attempt: u32, results: Vec<super::super::base::BaseResult>) -> RunEvent {
        RunEvent::BaseChecked {
            task: TaskId(1),
            attempt,
            commands: vec!["true".to_owned()],
            results,
        }
    }

    fn failed_mark() -> super::super::stops::Mark {
        super::super::stops::Mark {
            index: 0,
            ending: "exit 1".to_owned(),
            digest: "0123456789abcdef".to_owned(),
        }
    }

    #[test]
    fn a_pass_whose_commands_passed_on_the_base_too_is_guarded() {
        use super::super::base::BaseResult;
        let mut book = Book::read([
            agent(),
            task(1),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
        ]);
        book.apply(&started(1, 1));
        assert_eq!(
            book.base_due(&HashSet::new()).map(|(a, c)| (a.number, c)),
            Some((1, vec!["true".to_owned()]))
        );
        book.apply(&base(1, vec![BaseResult::Passed]));
        assert_eq!(book.base_due(&HashSet::new()), None, "checked once a try");
        assert!(book.guarded(TaskId(1), &["true".to_owned()]));
        assert!(
            !book.guarded(TaskId(1), &["other".to_owned()]),
            "another eval was not checked on the base"
        );
        book.apply(&RunEvent::TurnEnded {
            task: TaskId(1),
            goal: Goal::Met,
            spent_ms: 0,
        });
        book.apply(&RunEvent::Completed {
            task: TaskId(1),
            commit: Some("abc".to_owned()),
        });
        book.apply(&RunEvent::EvalPassed {
            task: TaskId(1),
            guarded: true,
        });
        let status = book.status("thread/one");
        assert!(status.tasks[0].guarded);
        assert!(!status.tasks[0].unchecked);
        assert_eq!(
            serde_json::to_string(&RunEvent::EvalPassed {
                task: TaskId(1),
                guarded: false,
            })
            .unwrap(),
            r#"{"event":"eval_passed","task":1}"#,
            "an unguarded pass is written as before"
        );
    }

    #[test]
    fn a_failure_on_the_base_is_one_sighting_of_its_mark_for_its_try_only() {
        use super::super::base::BaseResult;
        let mut book = Book::read([
            agent(),
            task(1),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
            started(1, 1),
            base(
                1,
                vec![BaseResult::Failed {
                    mark: failed_mark(),
                }],
            ),
        ]);
        let sightings = |book: &Book| {
            book.tried(TaskId(1))
                .and_then(|t| t.sightings.get(&failed_mark()).map(|s| s.1))
        };
        assert_eq!(sightings(&book), Some(1));
        assert!(!book.guarded(TaskId(1), &["true".to_owned()]));
        book.apply(&RunEvent::Retried { task: TaskId(1) });
        assert_eq!(sightings(&book), Some(1), "the same try keeps its base");
        book.apply(&RunEvent::SetAside {
            task: TaskId(1),
            saved: "kept".into(),
            files: vec![],
        });
        assert_eq!(sightings(&book), None, "a new try has a base of its own");
        book.apply(&base(
            1,
            vec![BaseResult::Failed {
                mark: failed_mark(),
            }],
        ));
        assert_eq!(
            sightings(&book),
            None,
            "an old try's base is not this one's"
        );
    }

    #[test]
    fn an_eval_let_go_after_its_wait_lands_the_task_unchecked_with_its_reason() {
        let mut book = Book::read([
            agent(),
            task(1),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
        ]);
        book.apply(&started(1, 1));
        book.apply(&RunEvent::TurnEnded {
            task: TaskId(1),
            goal: Goal::Met,
            spent_ms: 0,
        });
        book.apply(&RunEvent::Completed {
            task: TaskId(1),
            commit: Some("abc".to_owned()),
        });
        let why = super::super::Unchecked::Wait {
            after_ms: 45 * 60 * 1000,
        };
        book.apply(&RunEvent::EvalUnchecked {
            task: TaskId(1),
            why: why.clone(),
        });
        assert_eq!(book.step(TaskId(1)), Some(Step::Land));
        let status = book.status("thread/one");
        assert!(status.tasks[0].unchecked);
        assert_eq!(status.tasks[0].unchecked_why, Some(why));
        let line = serde_json::to_string(&RunEvent::EvalUnchecked {
            task: TaskId(1),
            why: super::super::Unchecked::Wait { after_ms: 60_000 },
        })
        .expect("the event writes");
        assert_eq!(
            line,
            r#"{"event":"eval_unchecked","task":1,"why":{"reason":"wait","after_ms":60000}}"#
        );
    }

    #[test]
    fn a_task_goes_from_its_turn_through_its_eval_to_landing() {
        let mut book = Book::read([
            agent(),
            task(1),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
        ]);
        assert_eq!(book.ready(&HashSet::new()), vec![(AgentId(1), TaskId(1))]);
        assert_eq!(book.step(TaskId(1)), Some(Step::Turn));
        book.apply(&started(1, 1));
        book.apply(&RunEvent::TurnEnded {
            task: TaskId(1),
            goal: Goal::Met,
            spent_ms: 0,
        });
        assert_eq!(book.step(TaskId(1)), Some(Step::Complete));
        book.apply(&RunEvent::Completed {
            task: TaskId(1),
            commit: Some("abc".to_owned()),
        });
        assert_eq!(book.step(TaskId(1)), Some(Step::Eval));
        book.apply(&RunEvent::EvalPassed {
            task: TaskId(1),
            guarded: false,
        });
        assert_eq!(book.step(TaskId(1)), Some(Step::Land));
        book.apply(&RunEvent::Landed {
            files: Vec::new(),
            task: TaskId(1),
            commit: Some("def".to_owned()),
        });
        assert_eq!(book.step(TaskId(1)), None);
        assert_eq!(book.current(AgentId(1)), None);
        let status = book.status("thread/one");
        assert_eq!(
            status.tasks[0].state,
            TaskState::Landed {
                commit: Some("def".to_owned())
            }
        );
        assert_eq!(status.agents[0].thread.as_deref(), Some("thread-1"));
    }

    #[test]
    fn a_restart_keeps_the_agents_new_turn_ahead_of_a_failed_check() {
        let agent_id = AgentId(1);
        let first = TaskId(1);
        let next = TaskId(2);
        let mut book = Book::read([
            agent(),
            task(1),
            task(2),
            RunEvent::Assigned {
                task: first,
                agent: agent_id,
            },
            started(1, 1),
            RunEvent::TurnEnded {
                task: first,
                goal: Goal::Met,
                spent_ms: 0,
            },
            RunEvent::Completed {
                task: first,
                commit: Some("one".into()),
            },
            RunEvent::BatchStarted {
                tasks: vec![first],
                number: 1,
            },
            RunEvent::BatchChecking { tasks: vec![first] },
            RunEvent::Assigned {
                task: next,
                agent: agent_id,
            },
            started(2, 1),
            RunEvent::BatchFinished {
                window: 2,
                results: vec![],
            },
            RunEvent::EvalFailed {
                task: first,
                command: "check".into(),
                ending: "exit 1".into(),
                log: "out".into(),
                mark: None,
            },
            RunEvent::Resumed,
        ]);
        assert_eq!(book.current(agent_id), Some(next));
        assert_eq!(book.step(next), Some(Step::Turn));
        book.apply(&started(2, 1));
        book.apply(&RunEvent::TurnEnded {
            task: next,
            goal: Goal::Met,
            spent_ms: 0,
        });
        book.apply(&RunEvent::Completed {
            task: next,
            commit: Some("two".into()),
        });
        assert_eq!(book.current(agent_id), Some(first));
        assert_eq!(book.step(first), Some(Step::Turn));
        assert!(book.window().is_empty());
    }

    // Each candidate in a window has a different agent's folder.
    fn frozen(id: u32) -> [RunEvent; 6] {
        let RunEvent::AgentAdded { mut new, .. } = agent() else {
            unreachable!()
        };
        new.name = format!("Agent {id}");
        let agent = AgentId(id);
        let added = task(id);
        let task = TaskId(id);
        [
            RunEvent::AgentAdded { agent, new },
            added,
            RunEvent::Assigned { task, agent },
            RunEvent::TurnStarted {
                through: 0,
                task,
                attempt: 1,
                agent,
                thread: format!("task-{id}"),
            },
            RunEvent::TurnEnded {
                task,
                goal: Goal::Met,
                spent_ms: 0,
            },
            RunEvent::Completed { task, commit: None },
        ]
    }

    #[test]
    fn a_restart_finishes_each_result_of_a_split_batch_once() -> anyhow::Result<()> {
        use crate::run::log::RunLog;
        let mut lines = (1..=3).flat_map(frozen).collect::<Vec<_>>();
        lines.push(RunEvent::BatchStarted {
            tasks: vec![TaskId(1), TaskId(2), TaskId(3)],
            number: 1,
        });
        let results = vec![
            RunEvent::EvalPassed {
                task: TaskId(1),
                guarded: false,
            },
            RunEvent::Landed {
                task: TaskId(1),
                commit: Some("first".into()),
                files: vec!["rows".into()],
            },
            RunEvent::EvalFailed {
                task: TaskId(2),
                command: "test".into(),
                ending: "wrong count".into(),
                log: "out".into(),
                mark: None,
            },
        ];
        lines.push(RunEvent::BatchFinished {
            window: 2,
            results: results.clone(),
        });
        for n in 0..=results.len() {
            let temp = tempfile::tempdir()?;
            let log = RunLog::new(temp.path().join("run.jsonl"));
            for event in lines.iter().chain(results.iter().take(n)) {
                log.add(event)?;
            }
            Book::read(log.read()?).finish_writing(&log)?;
            let book = Book::read(log.read()?);
            assert!(book.due.is_empty());
            assert_eq!(book.landings.len(), 1);
            assert_eq!(book.tried(TaskId(2)).map(|t| t.failed_evals), Some(1));
            assert_eq!(book.step(TaskId(2)), Some(Step::Turn));
            assert_eq!(book.window(), [TaskId(3)]);
            assert_eq!(book.batches.window, 2);
        }
        Ok(())
    }

    #[test]
    fn the_window_keeps_completion_order_and_only_one_commit_goes_to_the_person() {
        let mut book = Book::read([3, 1, 2, 4, 5].into_iter().flat_map(frozen));
        assert_eq!(book.window(), [3, 1, 2, 4].map(TaskId));
        book.apply(&RunEvent::ApprovalRequired { task: TaskId(1) });
        assert_eq!(book.window(), [TaskId(3)]);
        book.apply(&RunEvent::Landed {
            task: TaskId(3),
            commit: None,
            files: Vec::new(),
        });
        assert_eq!(book.window(), [TaskId(1)]);
        book.apply(&RunEvent::BatchStarted {
            tasks: book.window(),
            number: 1,
        });
        book.apply(&RunEvent::BatchFinished {
            window: 2,
            results: Vec::new(),
        });
        assert_eq!(book.window(), [TaskId(1)]);
    }

    #[test]
    fn a_proposal_survives_a_restart_and_leaves_the_line_free_until_the_person_answers() {
        use crate::evals::*;
        let mut events = (1..=2).flat_map(frozen).collect::<Vec<_>>();
        let id = TaskId(1);
        events.extend([
            RunEvent::ApprovalRequired { task: id },
            RunEvent::BatchStarted {
                number: 1,
                tasks: vec![id],
            },
            RunEvent::BatchProposed {
                proposal: Box::new(crate::run::Proposal {
                    task: id,
                    batch: 1,
                    card: 9,
                    accepted: false,
                    parent: "parent".into(),
                    files: vec!["file".into()],
                    receipt: Receipt {
                        job: JobId(3),
                        reading: vec![],
                        commands: vec!["true".into()],
                        environment: EnvironmentDigest("here".into()),
                        settings: Some(LocalSettings::default().public()),
                        tree: "tree".into(),
                        commit: "fix".into(),
                        logs: vec![],
                        elapsed: std::time::Duration::ZERO,
                        queue: Queue::Fast,
                        outcome: Outcome::Passed,
                    },
                }),
            },
            RunEvent::Resumed,
        ]);
        let book = Book::read(events.clone());
        assert_eq!(book.window(), [TaskId(2)]);
        assert!(book.card(9).is_some());
        assert!(book.landing(id));
        assert!(!book.batches.proposals[&id].accepted);
        for choice in [0, 1] {
            let mut book = Book::read(events.clone());
            book.apply(&RunEvent::Answered {
                card: 9,
                choice: Some(choice),
                text: None,
                by: None,
                basis: None,
                adds: None,
            });
            assert!(book.card(9).is_none());
            if choice == 0 {
                assert_eq!(book.window(), [id]);
                assert_eq!(book.batches.proposals[&id].receipt.commit, "fix");
                assert!(book.batches.proposals[&id].accepted);
            } else {
                assert_eq!(book.step(id), Some(Step::Turn));
                assert!(book.batches.proposals.is_empty());
            }
        }
    }

    #[test]
    fn an_ended_agent_leaves_its_task_queued_and_its_late_turn_counts_for_nothing() {
        let mut book = Book::read([
            agent(),
            task(1),
            task(2),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
            RunEvent::Assigned {
                task: TaskId(2),
                agent: AgentId(1),
            },
            started(1, 1),
            RunEvent::Asked {
                question: None,
                lean: None,
                thread: None,
                agent: None,
                card: 1,
                task: Some(TaskId(1)),
                kind: CardKind::Turn,
                title: "May I?".to_owned(),
                detail: None,
                choices: vec!["Yes".to_owned()],
            },
        ]);
        assert_eq!(
            book.open_try(AgentId(1)),
            Some((
                TaskId(1),
                Attempt {
                    task: 1,
                    number: 1,
                    agent: Some(1),
                }
            ))
        );
        book.apply(&RunEvent::AgentEnded {
            agent: AgentId(1),
            saved: Some("line.t1.try1".to_owned()),
        });
        book.apply(&RunEvent::TurnEnded {
            task: TaskId(1),
            goal: Goal::Met,
            spent_ms: 0,
        });
        book.apply(&started(1, 1));
        let task1 = book.task(TaskId(1)).expect("task 1");
        assert_eq!(task1.phase, Phase::Queued, "the late turn is left out");
        assert_eq!(task1.agent, None);
        assert_eq!(task1.attempt, 2, "the next agent has a try of its own");
        assert_eq!(
            task1.released,
            Some(Attempt {
                task: 1,
                number: 1,
                agent: Some(1),
            })
        );
        assert_eq!(task1.before.as_deref(), Some("line.t1.try1"));
        assert!(!task1.told);
        let task2 = book.task(TaskId(2)).expect("task 2");
        assert_eq!(
            (task2.agent, task2.released.as_ref(), task2.before.as_ref()),
            (None, None, None),
            "a task it hadn't started goes back as it was"
        );
        let status = book.status("line");
        assert!(status.cards.is_empty(), "its cards go");
        assert!(status.agents[0].ended);
        assert!(book.ready(&HashSet::new()).is_empty());
        let prompt = crate::run::prompt::prompt(TaskId(1), task1);
        assert!(prompt.starts_with("Task 1: Do thing 1"), "{prompt}");
        assert!(
            prompt.contains("kept on the branch line.t1.try1"),
            "{prompt}"
        );
    }

    #[test]
    fn a_failed_command_and_a_change_mid_turn_are_the_next_turns_notes() {
        let mut book = Book::read([
            agent(),
            task(1),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
            started(1, 1),
            RunEvent::TaskChanged {
                task: TaskId(1),
                change: TaskChange {
                    goal: Some("Thing 1 is done well".to_owned()),
                    ..TaskChange::default()
                },
            },
            RunEvent::TurnEnded {
                task: TaskId(1),
                goal: Goal::Met,
                spent_ms: 0,
            },
        ]);
        let task1 = book.task(TaskId(1)).expect("task 1");
        assert_eq!(task1.phase, Phase::Turn);
        assert_eq!(task1.notes, vec![Note::Changed]);
        assert_eq!(task1.new.goal, "Thing 1 is done well");
        book.apply(&started(1, 1));
        book.apply(&RunEvent::TurnEnded {
            task: TaskId(1),
            goal: Goal::Met,
            spent_ms: 0,
        });
        book.apply(&RunEvent::Completed {
            task: TaskId(1),
            commit: None,
        });
        book.apply(&RunEvent::EvalFailed {
            task: TaskId(1),
            command: "true".to_owned(),
            ending: "exit 1".to_owned(),
            log: PathBuf::from("eval.log"),
            mark: None,
        });
        assert_eq!(book.step(TaskId(1)), Some(Step::Turn));
        assert_eq!(book.tried(TaskId(1)).map(|t| t.failed_evals), Some(1));
    }

    #[test]
    fn a_restart_mid_turn_carries_on_and_drops_the_turns_questions() {
        let book = Book::read([
            agent(),
            task(1),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
            started(1, 1),
            RunEvent::Asked {
                question: None,
                lean: None,
                thread: None,
                agent: None,
                card: 1,
                task: Some(TaskId(1)),
                kind: CardKind::Turn,
                title: "May I?".to_owned(),
                detail: None,
                choices: vec!["Yes".to_owned()],
            },
            RunEvent::Resumed,
        ]);
        let task1 = book.task(TaskId(1)).expect("task 1");
        assert_eq!(task1.phase, Phase::Turn);
        assert_eq!(task1.notes, vec![Note::CarryOn]);
        assert!(task1.told);
        assert!(book.status("line").cards.is_empty());
        assert_eq!(book.next_card(), 2);
    }

    #[test]
    fn a_set_aside_try_starts_a_new_one_and_a_waiting_task_holds_its_agent() {
        let mut book = Book::read([
            agent(),
            task(1),
            task(2),
            RunEvent::Assigned {
                task: TaskId(1),
                agent: AgentId(1),
            },
            RunEvent::Assigned {
                task: TaskId(2),
                agent: AgentId(1),
            },
            started(1, 1),
            RunEvent::TurnEnded {
                task: TaskId(1),
                goal: Goal::Met,
                spent_ms: 0,
            },
            RunEvent::Completed {
                task: TaskId(1),
                commit: Some("abc".to_owned()),
            },
            RunEvent::EvalPassed {
                task: TaskId(1),
                guarded: false,
            },
            RunEvent::SetAside {
                task: TaskId(1),
                saved: "line.t1.try1".to_owned(),
                files: vec!["a.txt".to_owned()],
            },
        ]);
        assert_eq!(
            book.attempt(TaskId(1)),
            Some(Attempt {
                task: 1,
                number: 2,
                agent: Some(1),
            })
        );
        assert!(book.task(TaskId(1)).expect("task 1").aside);
        book.apply(&started(1, 2));
        book.apply(&RunEvent::TurnEnded {
            task: TaskId(1),
            goal: Goal::Stuck {
                reason: "No access".to_owned(),
            },
            spent_ms: 0,
        });
        book.apply(&RunEvent::Asked {
            question: None,
            lean: None,
            thread: None,
            agent: None,
            card: 1,
            task: Some(TaskId(1)),
            kind: CardKind::Stuck,
            title: "Task 1 is stuck".to_owned(),
            detail: Some("No access".to_owned()),
            choices: task_choices(),
        });
        assert!(
            book.ready(&HashSet::new()).is_empty(),
            "task 2 waits behind"
        );
        book.apply(&RunEvent::Answered {
            card: 1,
            choice: Some(DROP_IT),
            by: None,
            text: None,
            basis: None,
            adds: None,
        });
        book.apply(&RunEvent::TaskDropped { task: TaskId(1) });
        assert_eq!(book.ready(&HashSet::new()), vec![(AgentId(1), TaskId(2))]);
    }
}
