//! A steer stays in the book until its turn says it was read or a
//! prompt opens with it. Offering it to a harness is never a receipt.

use std::sync::{Arc, PoisonError, atomic::Ordering};

use anyhow::{Context as _, Result, ensure};
use futures::future::{Either, select};

use super::book::{Book, Phase};
use super::engine::TaskEvents;
use super::log::RunEvent;
use super::{AgentId, NewSteer, RunHandle, SteerId, Steerer, Stopping, TaskId};
use crate::{AgentHarness, AgentReply, AgentTurn, LiveTurn};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Steer {
    pub task: TaskId,
    pub agent: AgentId,
    pub by: Steerer,
    pub todo: Option<super::TodoId>,
    pub taken: Option<super::Absorbed>,
    pub text: String,
    pub read: bool,
    late: bool,
}

impl Book {
    pub(super) fn next_steer(&self) -> SteerId {
        SteerId(
            self.steers
                .keys()
                .next_back()
                .map_or(0, |id| id.0)
                .max(self.direct.last)
                + 1,
        )
    }

    pub(super) fn unread(&self, task: TaskId) -> impl Iterator<Item = (SteerId, &Steer)> {
        self.steers
            .iter()
            .filter(move |(_, s)| s.task == task && !s.read && !s.late)
            .map(|(id, s)| (*id, s))
    }

    /// A proposed commit stays frozen while the person decides and
    /// until the conditional move takes it or sends it back.
    pub(super) fn landing(&self, task: TaskId) -> bool {
        self.batches.proposals.contains_key(&task)
            || self.task(task).is_some_and(|t| t.phase == Phase::Landing)
    }

    pub(super) fn steered(
        &mut self,
        steer: SteerId,
        agent: AgentId,
        task: TaskId,
        by: &Steerer,
        text: &str,
    ) {
        let late = self.landing(task);
        let Some(entry) = self.tasks.get_mut(&task) else {
            return;
        };

        self.steers.insert(
            steer,
            Steer {
                task,
                agent,
                by: by.clone(),
                taken: None,
                todo: (!late && !matches!(by, Steerer::Host { todo: None })).then(|| {
                    entry.last_todo += 1;
                    super::TodoId(entry.last_todo)
                }),
                text: text.to_owned(),
                read: false,
                late,
            },
        );
        match entry.phase {
            _ if late => self.due.push_back(RunEvent::SteerLate { steer }),
            Phase::Waiting(_) | Phase::Failed(_) => self.due.push_back(RunEvent::Retried { task }),
            Phase::Completing | Phase::Evaluating => entry.phase = Phase::Turn,
            _ => {}
        }
    }
}

/// A steer that needs a task of its own. A late steer already has
/// a number in the log.
#[derive(Debug, PartialEq, Eq)]
pub enum SteerRefusal {
    Idle,
    Late(SteerId),
}

impl std::fmt::Display for SteerRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Idle => f.write_str("idle"),
            Self::Late(steer) => write!(f, "Steer {} came too late. The task is landing", steer.0),
        }
    }
}

impl std::error::Error for SteerRefusal {}

pub(super) const LANDING: &str = "The task is landing. Write again once it has landed.";

impl RunHandle {
    /// Send words to the agent on its current task. A steer that came
    /// while the task was landing is recorded and refused.
    pub async fn steer(&self, agent: AgentId, new: NewSteer) -> Result<SteerId> {
        ensure!(!new.text.trim().is_empty(), "A steer needs words");
        let (steer, late) = self.inner.record_with(|book| {
            let task = book.current(agent).context(SteerRefusal::Idle)?;
            let late = book.landing(task);
            ensure!(!late || !matches!(new.by, Steerer::Direct(_)), LANDING);
            let steer = book.next_steer();
            Ok((
                RunEvent::Steered {
                    steer,
                    agent,
                    task,
                    by: new.by,
                    text: new.text,
                },
                (steer, late),
            ))
        })?;
        ensure!(!late, SteerRefusal::Late(steer));
        self.wake();
        Ok(steer)
    }
}

/// Retire the turn's callbacks even when its worker is cancelled.
pub(super) struct Active<'a>(pub &'a TaskEvents);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.active.store(false, Ordering::SeqCst);
        self.0.inner.updates.send_replace(());
    }
}

pub(super) struct Running<'a>(pub(super) Option<Box<dyn LiveTurn + 'a>>);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if let Some(turn) = &self.0 {
            turn.abort();
        }
    }
}

pub(super) fn prepend(carried: &[(SteerId, String)], prompt: String) -> String {
    if carried.is_empty() {
        return prompt;
    }
    format!("{}\n\n{prompt}", words(carried))
}

fn words(steers: &[(SteerId, String)]) -> String {
    steers
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl TaskEvents {
    pub(super) fn pending(&self) -> Vec<(SteerId, String)> {
        self.inner
            .book()
            .unread(self.task)
            .map(|(id, s)| {
                (
                    id,
                    match s.todo {
                        Some(todo) => format!("{}\n\nTo do, item {}.", s.text, todo.0),
                        None => s.text.clone(),
                    },
                )
            })
            .collect()
    }

    pub(super) async fn run(
        self: &Arc<Self>,
        harness: &dyn AgentHarness,
        turn: AgentTurn,
        carried: Vec<(SteerId, String)>,
    ) -> Result<AgentReply> {
        *self.carried.lock().unwrap_or_else(PoisonError::into_inner) =
            carried.iter().map(|(id, _)| *id).collect();
        let mut updates = self.inner.updates.subscribe();
        let mut live = harness.start(turn, self.clone()).await?;
        let mut reply = live.finish();
        let mut running = Running(Some(live));
        loop {
            for (id, text) in self.pending() {
                if carried.iter().any(|(sent, _)| *sent == id) {
                    continue;
                }
                let first = self
                    .offered
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(id);
                if first
                    && let Some(turn) = &running.0
                    && !turn.steer(id, &text)
                {
                    self.report(id, Err("The turn took no steer".into()));
                }
            }
            match select(reply, Box::pin(updates.changed())).await {
                Either::Left((result, _)) => {
                    running.0.take();
                    return result;
                }
                Either::Right((_, next)) => reply = next,
            }
        }
    }

    pub(super) fn opened(&self) {
        let ids = std::mem::take(&mut *self.carried.lock().unwrap_or_else(PoisonError::into_inner));
        for id in ids {
            self.deliver(
                id,
                RunEvent::SteerCarried {
                    steer: id,
                    task: self.task,
                },
            );
        }
    }

    pub(super) fn report(&self, steer: SteerId, read: Result<(), String>) {
        if !self
            .offered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&steer)
        {
            return;
        }
        let event = match read {
            Ok(()) => RunEvent::SteerRead { steer },
            Err(why) => RunEvent::SteerRefused { steer, why },
        };
        self.deliver(steer, event);
    }

    fn deliver(&self, id: SteerId, event: RunEvent) -> bool {
        if !self.active.load(Ordering::SeqCst) {
            return false;
        }
        let result = self.inner.record_with(|book| {
            ensure!(
                self.active.load(Ordering::SeqCst)
                    && book.holds(self.agent, self.task)
                    && book.unread(self.task).any(|(i, _)| i == id),
                "Steer already settled"
            );
            let notice = if matches!(event, RunEvent::SteerRefused { .. }) {
                None
            } else {
                book.notice(id)
            };
            let direct = !matches!(event, RunEvent::SteerRefused { .. })
                && matches!(book.steers[&id].by, Steerer::Direct(_));
            Ok((event, (notice, direct)))
        });
        let delivered = result.is_ok();
        match result {
            Ok((Some(read), true)) => self.inner.host.watcher.direct_read(&read),
            Ok((Some(read), _)) => self.inner.host.watcher.steer_read(&read),
            Err(error) if self.inner.book().unread(self.task).any(|(i, _)| i == id) => {
                *self.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
            }
            _ => {}
        }
        delivered
    }

    pub(super) async fn stop_check(&self) -> Stopping {
        loop {
            if !self.active.load(Ordering::SeqCst)
                || self
                    .error
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_some()
            {
                return Stopping::CarryOn("This turn is over.".into());
            }
            if !self.settled(true).await {
                return Stopping::CarryOn("This turn is over.".into());
            }
            let mut pending = self.pending();
            pending.retain(|(steer, _)| {
                self.deliver(
                    *steer,
                    RunEvent::SteerCarried {
                        steer: *steer,
                        task: self.task,
                    },
                )
            });
            if !pending.is_empty() {
                return Stopping::CarryOn(words(&pending));
            }
            if let Some(check) = self.check_list().await {
                return check;
            }
        }
    }
}
