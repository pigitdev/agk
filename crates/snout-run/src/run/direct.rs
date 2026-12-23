//! A person's turn borrows the agent and its folder. Its saved work
//! outlives the turn, even when a task borrows the same folder next.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, atomic::Ordering};

use anyhow::{Context as _, Result, ensure};
use futures::future::{BoxFuture, Either, select};
use serde::{Deserialize, Serialize};
use snout::server::ToolEnded;

use super::book::Book;
use super::engine::Inner;
use super::log::RunEvent;
use super::steers::{LANDING, Running};
use super::{AgentId, NewTask, RunHandle, SteerId, Steerer, TaskId};
use crate::{
    AgentTurn, Attempt, DirectAttempt, DirectSave, DirectWorkspaces, Question, TurnEvents,
};

/// The receipt for words addressed to one agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Turn(SteerId),
    Steer(SteerId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectWords {
    pub id: SteerId,
    pub by: String,
    pub text: String,
    pub read: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectTurn {
    pub opening: DirectWords,
    pub steers: Vec<DirectWords>,
    pub reply: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectStatus {
    pub attempt: DirectAttempt,
    pub saved: DirectSave,
    pub turns: Vec<DirectTurn>,
    pub held: bool,
    pub error: Option<String>,
}

impl DirectStatus {
    /// Capture this with the attempt when offering an action on it.
    #[must_use]
    pub fn last_turn(&self) -> Option<SteerId> {
        self.turns.last().map(|t| t.opening.id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Land { message: String },
    HandOver { task: TaskId, new: NewTask },
    Discard,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub(crate) enum Change {
    Said {
        words: DirectWords,
    },
    Started {
        thread: String,
    },
    Read {
        id: SteerId,
    },
    Saved {
        saved: DirectSave,
    },
    Ended {
        reply: Result<String, String>,
    },
    Requested {
        id: SteerId,
        action: Action,
    },
    Finished {
        result: Result<Option<String>, String>,
    },
}

#[derive(Debug, Default)]
pub(super) struct DirectBook {
    pub work: BTreeMap<AgentId, DirectStatus>,
    pending: BTreeMap<AgentId, (SteerId, Action)>,
    results: BTreeMap<SteerId, Result<Option<String>, String>>,
    pub last: u32,
    pub reserved: u32,
}

impl DirectBook {
    pub fn held(&self, agent: AgentId) -> bool {
        self.work.get(&agent).is_some_and(|w| w.held)
    }

    pub fn ready(&self, running: &HashSet<AgentId>, holding: bool) -> Vec<AgentId> {
        self.work
            .iter()
            .filter(|(id, w)| {
                w.held && !running.contains(id) && (!holding || self.pending.contains_key(id))
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn check(&self, work: DirectAttempt, turn: SteerId) -> Result<()> {
        let w = self
            .work
            .get(&AgentId(work.agent))
            .context("There is no direct work for this agent.")?;
        ensure!(
            w.attempt == work && w.last_turn() == Some(turn),
            "The direct work has changed. Read it again."
        );
        ensure!(!w.held, "The agent is still working on this attempt.");
        Ok(())
    }
}

impl Book {
    pub(super) fn apply_direct(&mut self, agent: AgentId, change: &Change) {
        let d = &mut self.direct;
        if let Change::Said { words } = change {
            d.last = words.id.0;
            let w = d.work.entry(agent).or_insert_with(|| DirectStatus {
                attempt: DirectAttempt {
                    agent: agent.0,
                    number: words.id.0,
                },
                saved: DirectSave::default(),
                turns: Vec::new(),
                held: false,
                error: None,
            });
            if w.held
                && let Some(t) = w.turns.last_mut()
            {
                t.steers.push(words.clone());
            } else {
                w.turns.push(DirectTurn {
                    opening: words.clone(),
                    steers: Vec::new(),
                    reply: None,
                });
            }
            w.held = true;
            w.error = None;
            return;
        }
        let Some(w) = d.work.get_mut(&agent) else {
            return;
        };
        let Some(t) = w.turns.last_mut() else { return };
        match change {
            Change::Said { .. } => {}
            Change::Started { thread } => {
                t.opening.read = true;
                if let Some(a) = self.agents.get_mut(&agent) {
                    a.thread = Some(thread.clone());
                }
            }
            Change::Read { id } => {
                if let Some(s) = t.steers.iter_mut().find(|s| s.id == *id) {
                    s.read = true;
                }
            }
            Change::Saved { saved } => w.saved.clone_from(saved),
            Change::Ended { reply } => {
                t.reply = reply.clone().ok();
                w.error = reply.clone().err();
                // Words caught by the end of a turn open the next one.
                let mut unread = Vec::new();
                t.steers.retain(|s| {
                    if !s.read {
                        unread.push(s.clone());
                    }
                    s.read
                });
                let mut unread = unread.into_iter();
                w.held = false;
                if let Some(opening) = unread.next() {
                    w.held = true;
                    w.turns.push(DirectTurn {
                        opening,
                        steers: unread.collect(),
                        reply: None,
                    });
                }
            }
            Change::Requested { id, action } => {
                d.last = id.0;
                w.held = true;
                if let Action::HandOver { task, .. } = action {
                    d.reserved = task.0;
                }
                d.pending.insert(agent, (*id, action.clone()));
            }
            Change::Finished { result } => {
                let Some((id, action)) = d.pending.remove(&agent) else {
                    return;
                };
                d.results.insert(id, result.clone());
                w.held = false;
                if let Err(error) = result {
                    w.error = Some(error.clone());
                    return;
                }
                d.work.remove(&agent);
                if let Action::HandOver { task, new } = action {
                    self.due.push_back(RunEvent::TaskAdded { task, new });
                    self.due.push_back(RunEvent::Assigned { task, agent });
                }
            }
        }
    }
}

impl RunHandle {
    /// Choose a turn and accept the words in one decision, including
    /// when the previous turn is just ending.
    pub async fn deliver(&self, agent: AgentId, by: String, text: String) -> Result<Delivery> {
        ensure!(!text.trim().is_empty(), "A message needs words.");
        let receipt = self.inner.record_with(|book| {
            ensure!(!self.inner.ending(), "The run is stopping.");
            ensure!(
                book.agent(agent).is_some_and(|a| !a.ended),
                "This agent has ended."
            );
            let id = book.next_steer();
            if let Some(task) = book.current(agent) {
                ensure!(!book.landing(task), LANDING);
                return Ok((
                    RunEvent::Steered {
                        agent,
                        task,
                        steer: id,
                        by: Steerer::Direct(by),
                        text,
                    },
                    Delivery::Steer(id),
                ));
            }
            self.inner.direct()?;
            ensure!(
                !book.direct.pending.contains_key(&agent),
                "The direct work is being closed. Write again once it is done."
            );
            let receipt = if book.direct.held(agent) {
                Delivery::Steer(id)
            } else {
                Delivery::Turn(id)
            };
            Ok((
                RunEvent::Direct {
                    agent,
                    change: Change::Said {
                        words: DirectWords {
                            id,
                            by,
                            text,
                            read: false,
                        },
                    },
                },
                receipt,
            ))
        })?;
        self.wake();
        Ok(receipt)
    }

    /// Read the saved changes of the attempt the person offered.
    pub async fn direct_changes(&self, work: DirectAttempt, turn: SteerId) -> Result<String> {
        self.inner.book().direct.check(work, turn)?;
        let changes = self
            .inner
            .direct()?
            .direct_changes(&self.inner.line, work)
            .await?;
        self.inner.book().direct.check(work, turn)?;
        Ok(changes)
    }

    /// Land a person's work without evaluating it.
    pub async fn land_direct(
        &self,
        work: DirectAttempt,
        turn: SteerId,
        message: String,
    ) -> Result<Option<String>> {
        ensure!(!message.trim().is_empty(), "A landing needs a message.");
        self.request(work, turn, |_| Action::Land { message })
            .await
            .map(|(_, commit)| commit)
    }

    /// Give the attempt to the first try of a task for the same agent.
    pub async fn hand_over(
        &self,
        work: DirectAttempt,
        turn: SteerId,
        new: NewTask,
    ) -> Result<TaskId> {
        ensure!(
            !new.sentence.trim().is_empty() && !new.goal.trim().is_empty(),
            "A task needs a sentence and a goal"
        );
        self.request(work, turn, |task| Action::HandOver { task, new })
            .await
            .map(|(task, _)| task)
    }

    pub async fn discard_direct(&self, work: DirectAttempt, turn: SteerId) -> Result<()> {
        self.request(work, turn, |_| Action::Discard)
            .await
            .map(|_| ())
    }

    async fn request(
        &self,
        work: DirectAttempt,
        turn: SteerId,
        make: impl FnOnce(TaskId) -> Action,
    ) -> Result<(TaskId, Option<String>)> {
        let agent = AgentId(work.agent);
        let mut updates = self.inner.updates.subscribe();
        let (id, task) = self.inner.record_with(|book| {
            ensure!(!self.inner.ending(), "The run is stopping.");
            book.direct.check(work, turn)?;
            ensure!(
                book.current(agent).is_none(),
                "Wait until the agent's task is over."
            );
            let id = book.next_steer();
            let task = book.next_task();
            Ok((
                RunEvent::Direct {
                    agent,
                    change: Change::Requested {
                        id,
                        action: make(task),
                    },
                },
                (id, task),
            ))
        })?;
        self.wake();
        loop {
            if let Some(result) = self.inner.book().direct.results.get(&id).cloned() {
                return result
                    .map(|commit| (task, commit))
                    .map_err(anyhow::Error::msg);
            }
            updates.changed().await?;
        }
    }
}

impl Inner {
    fn direct(&self) -> Result<&dyn DirectWorkspaces> {
        self.host
            .workspaces
            .direct()
            .context("These workspaces cannot keep direct work.")
    }
}

pub(super) async fn work(inner: Arc<Inner>, agent: AgentId) -> Result<()> {
    let (attempt, action) = {
        let book = inner.book();
        (
            book.direct.work[&agent].attempt,
            book.direct.pending.get(&agent).map(|(_, a)| a.clone()),
        )
    };
    let change = if let Some(action) = action {
        let answer = inner.direct()?;
        let line = &inner.line;
        let result = match action {
            Action::Land { message } => {
                let _landing = inner.landing.lock().await;
                answer.land_direct(line, attempt, &message).await
            }
            Action::HandOver { task, .. } => answer
                .hand_over(
                    line,
                    attempt,
                    Attempt {
                        task: task.0,
                        agent: Some(agent.0),
                        number: 1,
                    },
                )
                .await
                .map(|()| None),
            Action::Discard => answer.discard_direct(line, attempt).await.map(|()| None),
        };
        Change::Finished {
            result: result.map_err(|e| format!("{e:#}")),
        }
    } else {
        let events = Arc::new(Events {
            inner: inner.clone(),
            agent,
            attempt,
            opening: inner.book().direct.work[&agent]
                .last_turn()
                .context("No direct turn")?,
        });
        let mut updates = inner.updates.subscribe();
        let mut turn = Box::pin(events.run());
        let reply = loop {
            if inner.stopping.load(Ordering::SeqCst) {
                return Ok(());
            }
            match select(turn, Box::pin(updates.changed())).await {
                Either::Left((result, _)) => break result,
                Either::Right((_, next)) => turn = next,
            }
        };
        Change::Ended {
            reply: reply.map_err(|e| format!("{e:#}")),
        }
    };
    inner.record(RunEvent::Direct { agent, change })
}

struct Events {
    inner: Arc<Inner>,
    agent: AgentId,
    attempt: DirectAttempt,
    opening: SteerId,
}

impl Events {
    fn record(&self, change: Change) -> Result<()> {
        self.inner.record_with(|book| {
            let w = book
                .direct
                .work
                .get(&self.agent)
                .context("Attempt closed")?;
            ensure!(
                w.held
                    && w.last_turn() == Some(self.opening)
                    && !book.direct.pending.contains_key(&self.agent),
                "Turn ended"
            );
            if let Change::Read { id } = &change {
                ensure!(
                    w.turns
                        .last()
                        .is_some_and(|t| t.steers.iter().any(|s| s.id == *id && !s.read)),
                    "Steer already settled"
                );
            }
            Ok((
                RunEvent::Direct {
                    agent: self.agent,
                    change,
                },
                (),
            ))
        })
    }

    async fn save(&self, ended: &[ToolEnded]) -> Result<()> {
        let saved = self
            .inner
            .direct()?
            .save_direct(&self.inner.line, self.attempt, ended)
            .await?;
        self.record(Change::Saved { saved })
    }

    async fn run(self: &Arc<Self>) -> Result<String> {
        let line = &self.inner.line;
        let place = self.inner.direct()?.open_direct(line, self.attempt).await?;
        let (a, thread, prompt) = {
            let book = self.inner.book();
            let agent = book.agent(self.agent).context("No agent")?;
            let turn = book.direct.work[&self.agent]
                .turns
                .last()
                .context("No direct turn")?;
            (
                agent.new.clone(),
                agent.thread.clone(),
                turn.opening.text.clone(),
            )
        };
        let harness = self
            .inner
            .host
            .harnesses
            .get(&a.harness)
            .context("No harness")?;
        let turn = AgentTurn {
            machine: None,
            tools: Vec::new(),
            workspace: line.workspace.clone(),
            root: place.root,
            session: self.inner.session.clone(),
            thread,
            role: super::prompt::ROLE.into(),
            name: a.name,
            model: a.model,
            effort: a.effort,
            profile: a.profile,
            instructions: String::new(),
            prompt,
            goal: None,
        };
        let mut updates = self.inner.updates.subscribe();
        let mut live = harness.start(turn, self.clone()).await?;
        let mut reply = live.finish();
        let mut running = Running(Some(live));
        let mut offered = HashSet::new();
        let result = loop {
            let pending = self.inner.book().direct.work[&self.agent]
                .turns
                .last()
                .context("No turn")?
                .steers
                .clone();
            for s in pending {
                if !s.read
                    && offered.insert(s.id)
                    && let Some(turn) = &running.0
                {
                    turn.steer(s.id, &s.text);
                }
            }
            match select(reply, Box::pin(updates.changed())).await {
                Either::Left((result, _)) => {
                    running.0.take();
                    break result;
                }
                Either::Right((_, next)) => reply = next,
            }
        };
        self.save(&[]).await?;
        Ok(result?.text)
    }
}

impl TurnEvents for Events {
    fn direct(&self) -> Option<(AgentId, SteerId)> {
        Some((self.agent, self.opening))
    }
    fn hold(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        Some(self.inner.hold_signal())
    }
    fn started(&self, thread: &str) {
        if let Err(error) = self.record(Change::Started {
            thread: thread.into(),
        }) {
            tracing::warn!(%error, "The start of a direct turn could not be recorded");
        }
    }
    fn steered(&self, id: SteerId, read: Result<(), String>) {
        if read.is_ok()
            && let Err(error) = self.record(Change::Read { id })
        {
            tracing::warn!(%error, "The direct turn's receipt could not be recorded");
        }
    }
    fn ask(&self, question: Question) -> BoxFuture<'static, Option<usize>> {
        self.inner.ask_person(None, question)
    }
    fn before_tool<'a>(
        &'a self,
        call: &'a snout::server::ToolCall,
    ) -> BoxFuture<'a, snout::server::ToolDecision> {
        Box::pin(async move {
            self.inner.released().await;
            match self.inner.host.workspaces.direct() {
                Some(host) => {
                    host.before_direct_tool(&self.inner.line, self.attempt, call)
                        .await
                }
                None => snout::server::ToolDecision::Block {
                    reason: "Direct work is unavailable".to_owned(),
                },
            }
        })
    }
    fn tools_ended<'a>(&'a self, ended: &'a [ToolEnded]) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Err(error) = self.save(ended).await {
                tracing::warn!(%error,"Direct work could not be saved");
            }
        })
    }
}
