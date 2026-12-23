//! A run on hold: its people paused it, or stopped its turns, and it waits
//! for them. The loop stays, no agent's session ends, and a restart finds
//! the run held as they left it. [`RunHandle::pause`] and
//! [`RunHandle::stop`] end the loop instead, as when the host goes away.

use std::sync::PoisonError;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;

use super::RunHandle;
use super::book::{Book, Note, Phase};
use super::engine::Inner;
use super::log::{CardKind, RunEvent};
use super::records::TaskId;

/// Why a run is on hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// The turns under way were stopped, and each starts again once the run
    /// goes on. Otherwise each stopped after the call it was in, with its
    /// session open, and carries on from there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// The host's own words for who held it. The run never reads them.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
}

/// How long the run has been on hold since it started here.
#[derive(Debug, Default)]
pub(super) struct HeldTime {
    before: Duration,
    since: Option<Instant>,
}

impl HeldTime {
    fn total(&self) -> Duration {
        self.before + self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }
}

/// A stretch of work, which a hold does not count against.
pub(super) struct Worked {
    began: Instant,
    held: Duration,
}

impl RunHandle {
    /// Put the run on hold: no turn, eval or landing starts, and each agent
    /// stops after the call it is in, with its session open. A turn under
    /// way that its harness can't stop between two calls goes on to its
    /// end. Nothing changes for a run that is on hold already.
    pub fn hold(&self, by: &str) -> Result<()> {
        self.keep(false, by)
    }

    /// Put the run on hold and end the turns under way now. Their work stays
    /// in their folders, and each starts again once the run goes on. A
    /// landing under way finishes.
    pub fn halt(&self, by: &str) -> Result<()> {
        self.keep(true, by)?;
        let workers = self.inner.workers().clone();
        for (task, worker) in workers {
            let landing = self
                .inner
                .book()
                .task(task)
                .is_some_and(|t| matches!(t.phase, Phase::Landing | Phase::Landed(_)));
            if !landing {
                worker.abort.abort();
            }
        }
        self.inner.asks().clear();
        self.wake();
        Ok(())
    }

    fn keep(&self, stopped: bool, by: &str) -> Result<()> {
        let held = self.inner.book().held.clone();
        if held.is_some_and(|held| held.stopped || !stopped) {
            return Ok(());
        }
        self.inner.record(RunEvent::Held(Held {
            stopped,
            by: by.trim().to_owned(),
        }))?;
        self.inner.set_held(true);
        self.wake();
        Ok(())
    }

    /// Let a run on hold go on from where it stands.
    pub fn go_on(&self, by: &str) -> Result<()> {
        if self.inner.book().held.is_none() {
            return Ok(());
        }
        self.inner.record(RunEvent::WentOn {
            by: by.trim().to_owned(),
        })?;
        self.inner.set_held(false);
        self.wake();
        Ok(())
    }
}

impl Book {
    /// The run is held. Turns that were stopped start again after it, and
    /// what they asked goes with them, as after a restart.
    pub(super) fn hold(&mut self, held: &Held) {
        self.held = Some(held.clone());
        if held.stopped {
            self.cut_turns();
        }
    }

    /// Every turn under way is over without having ended: each starts again
    /// and hears that it was cut off.
    pub(super) fn cut_turns(&mut self) {
        for question in self.questions.values_mut() {
            question.turn_gone = true;
        }
        for task in self.tasks.values_mut() {
            if task.phase == Phase::Working {
                task.phase = Phase::Turn;
                task.notes.push(Note::CarryOn);
            }
        }
        self.cards.retain(|_, (_, kind)| *kind != CardKind::Turn);
    }
}

impl Inner {
    pub(super) fn set_held(&self, held: bool) {
        {
            let mut time = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            if held {
                time.since.get_or_insert_with(Instant::now);
            } else if let Some(since) = time.since.take() {
                time.before += since.elapsed();
            }
        }
        self.hold.send_replace(held);
    }

    /// Whether the run's people hold it.
    pub(super) fn on_hold(&self) -> bool {
        *self.hold.borrow()
    }

    /// Done once the run isn't on hold.
    pub(super) async fn released(&self) {
        let mut hold = self.hold.subscribe();
        let _ = hold.wait_for(|held| !held).await;
    }

    pub(super) fn hold_signal(&self) -> watch::Receiver<bool> {
        self.hold.subscribe()
    }

    fn held_time(&self) -> Duration {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total()
    }

    pub(super) fn begin_work(&self) -> Worked {
        Worked {
            began: Instant::now(),
            held: self.held_time(),
        }
    }

    /// How long `work` has gone on, less the time on hold.
    pub(super) fn worked(&self, work: &Worked) -> Duration {
        work.began
            .elapsed()
            .saturating_sub(self.held_time().saturating_sub(work.held))
    }

    /// Done once `work` has gone on for `left`, or never without it.
    pub(super) async fn run_out(&self, work: &Worked, left: Option<Duration>) {
        let Some(left) = left else {
            return std::future::pending().await;
        };
        let mut hold = self.hold.subscribe();
        loop {
            if *hold.borrow_and_update() {
                let _ = hold.wait_for(|held| !held).await;
            }
            let spent = self.worked(work);
            if spent >= left {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(left - spent) => {}
                _ = hold.changed() => {}
            }
        }
    }

    /// What an agent stopped by a hold hears when the run goes on: the task
    /// again when it changed meanwhile, which it then has heard.
    pub(super) fn carry_on(&self, task: TaskId) -> Result<String> {
        let changed = {
            let book = self.book();
            book.task(task)
                .filter(|entry| entry.changed)
                .map(|entry| super::prompt::in_full(task, entry))
        };
        let Some(full) = changed else {
            return Ok(format!("{WENT_ON} {CARRY_ON}"));
        };
        self.record(RunEvent::ChangeHeard { task })?;
        Ok(format!(
            "{WENT_ON} Task {task} changed meanwhile. As it stands now:\n\n{full}\n{CARRY_ON}"
        ))
    }
}

pub(super) const WENT_ON: &str = "The run was paused and goes on now.";
pub(super) const CARRY_ON: &str =
    "Your last call may have been cut off. Carry on from where you stopped.";
