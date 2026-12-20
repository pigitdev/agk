//! One round checks a single tip. Recorded probes let a restart follow
//! the same search without asking for an answer twice.
use super::{Eval, RunHandle, TaskId, log::RunEvent};
use crate::{
    Evals, HostRecord, Line, Receipt, Revision,
    evals::{EnvironmentDigest, EvalJob, Outcome},
};
use anyhow::{Context as _, Result, ensure};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub task: TaskId,
    pub commit: String,
    pub title: String,
    pub owed: Option<Eval>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RoundResult {
    Passed,
    /// No task is blamed without a failing revision and a passing parent.
    Failed {
        task: Option<TaskId>,
        command: String,
        log: std::path::PathBuf,
    },
    TimedOut {
        command: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub key: String,
    pub commit: String,
    pub base: String,
    pub suite: Eval,
    pub environment: EnvironmentDigest,
    /// How many members the last passing round covered.
    pub covered: usize,
    pub members: Vec<Member>,
    pub receipts: Vec<Receipt>,
    pub result: Option<RoundResult>,
}

/// Publish only the object the round checked. The host journals its
/// writes and reconciles interrupted publication before continuing.
pub trait Push: Send + Sync {
    fn publish<'a>(&'a self, line: &'a Line, round: &'a Round) -> BoxFuture<'a, Result<()>>;
}

impl RunHandle {
    pub fn host_records(&self, prefix: &str) -> Vec<HostRecord> {
        self.inner
            .book()
            .host
            .iter()
            .filter(|r| r.kind.starts_with(prefix))
            .cloned()
            .collect()
    }

    pub fn record_host(&self, kind: &str, body: serde_json::Value) -> Result<()> {
        self.inner.record(RunEvent::Host {
            kind: kind.into(),
            body,
        })
    }

    pub fn round(&self, key: &str) -> Option<Round> {
        self.inner
            .book()
            .rounds
            .iter()
            .rev()
            .find(|r| r.key == key)
            .cloned()
    }

    pub fn changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.inner.updates.subscribe()
    }

    pub async fn revision(&self, commit: Option<&str>) -> Result<Revision> {
        self.inner
            .host
            .workspaces
            .batches()
            .context("This host cannot check an exact revision")?
            .revision(self.line(), commit)
            .await
    }

    /// A key identifies one request, including after a restart.
    pub async fn check_round(&self, key: &str, expected: &str, suite: Eval) -> Result<Round> {
        ensure!(
            !key.is_empty() && !suite.commands.is_empty(),
            "A round needs a key and the whole suite"
        );
        let _landing = self.inner.landing.lock().await;
        ensure!(!self.inner.holding(), "The run has stopped");
        ensure!(
            self.inner.book().batches.active.is_empty(),
            "A landing is still being recovered"
        );
        let tip = self.revision(None).await?;
        ensure!(
            tip.commit == expected,
            "The branch changed before the round"
        );
        let runner = self.inner.service(true)?;
        let service = runner.as_ref();
        let round = if let Some(previous) = self.round(key) {
            ensure!(
                previous.commit == expected && previous.suite == suite,
                "The suite changed during a round"
            );
            if previous.result.is_some() {
                return Ok(previous);
            }
            ensure!(
                self.inner
                    .book()
                    .rounds
                    .last()
                    .is_some_and(|r| r.key == key),
                "This round was superseded"
            );
            ensure!(
                previous.commit == tip.commit && &previous.environment == runner.environment(),
                "The tip or runner changed during a round"
            );
            previous
        } else {
            let r = {
                let book = self.inner.book();
                let last = book
                    .rounds
                    .iter()
                    .rev()
                    .find(|r| r.result == Some(RoundResult::Passed));
                let base = last.map_or_else(|| self.line().base.clone(), |r| r.commit.clone());
                let members = book
                    .landings
                    .iter()
                    .map(|l| Member {
                        task: l.task,
                        title: l.sentence.clone(),
                        commit: l.commit.clone(),
                        owed: book
                            .task(l.task)
                            .filter(|t| t.unchecked)
                            .map(|t| t.new.eval.clone()),
                    })
                    .collect();
                Round {
                    key: key.into(),
                    commit: tip.commit.clone(),
                    base,
                    suite,
                    environment: runner.environment().clone(),
                    covered: last.map_or(0, |r| r.members.len()),
                    members,
                    receipts: vec![],
                    result: None,
                }
            };
            self.inner.record(RunEvent::RoundStarted {
                round: Box::new(r.clone()),
            })?;
            r
        };
        let checks = std::iter::once((None, &round.suite)).chain(
            round
                .members
                .iter()
                .filter_map(|m| Some((Some(m), m.owed.as_ref()?))),
        );
        let mut failure = None;
        let mut timeout = None;
        for (member, eval) in checks {
            match self.probe(&round, service, &tip, eval).await? {
                Outcome::Passed => {
                    if let Some(m) = member
                        && self.inner.book().task(m.task).is_some_and(|t| t.unchecked)
                    {
                        self.inner
                            .host
                            .workspaces
                            .batches()
                            .context("No batches")?
                            .checked_landing(self.line(), &m.commit)
                            .await?;
                        self.inner.record(RunEvent::RoundSettled {
                            key: key.into(),
                            task: m.task,
                        })?;
                    }
                }
                Outcome::Failed { command, log, .. } => {
                    failure.get_or_insert((eval, command, log));
                }
                Outcome::TimedOut { command, .. } => timeout = Some(command),
                Outcome::Cancelled => anyhow::bail!("Round cancelled"),
            }
        }
        let result = if let Some((eval, command, log)) = failure {
            let task = self.bisect(&round, service, eval, &command).await?;
            RoundResult::Failed { task, command, log }
        } else if let Some(command) = timeout {
            RoundResult::TimedOut { command }
        } else {
            RoundResult::Passed
        };
        self.inner.record(RunEvent::RoundFinished {
            key: key.into(),
            result,
        })?;
        self.round(key).context("Round missing")
    }

    async fn probe(
        &self,
        round: &Round,
        service: &dyn Evals,
        rev: &Revision,
        eval: &Eval,
    ) -> Result<Outcome> {
        let job = EvalJob {
            commit: rev.commit.clone(),
            tree: rev.tree.clone(),
            commands: eval.commands.clone(),
            reading: eval.reading.clone(),
            needs_build: true,
            environment: Some(round.environment.clone()),
        };
        if let Some(r) = self
            .inner
            .book()
            .rounds
            .iter()
            .rev()
            .find(|r| r.key == round.key)
            .and_then(|r| {
                r.receipts
                    .iter()
                    .find(|r| r.matches(&job, &round.environment))
            })
        {
            return Ok(r.outcome.clone());
        }
        let mut changed = self.changes();
        ensure!(!self.inner.holding(), "The round stopped");
        let id = service.submit(job.clone()).await?;
        let mut answer = service.receipt(id);
        let r = loop {
            tokio::select! {
                receipt=&mut answer=>break receipt?.context("The check was cancelled")?,
                _=changed.changed()=>if self.inner.holding(){
                    service.cancel(id);
                    answer.await?;
                    anyhow::bail!("The round stopped")
                }
            }
        };
        ensure!(
            r.matches(&job, &round.environment) && r.settings.is_some() && r.final_answer(),
            "Invalid round receipt"
        );
        let outcome = r.outcome.clone();
        self.inner.record(RunEvent::RoundChecked {
            key: round.key.clone(),
            receipt: Box::new(r),
        })?;
        Ok(outcome)
    }

    async fn bisect(
        &self,
        round: &Round,
        service: &dyn Evals,
        eval: &Eval,
        command: &str,
    ) -> Result<Option<TaskId>> {
        let history = round
            .members
            .get(round.covered..)
            .context("Missing round history")?;
        if history.is_empty() {
            return Ok(None);
        }
        let base = self.revision(Some(&round.base)).await?;
        if self.probe(round, service, &base, eval).await? != Outcome::Passed {
            return Ok(None);
        }
        let (mut lo, mut hi) = (0, history.len());
        let mut suspects = history
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.owed.is_some().then_some(i));
        while lo < hi {
            let mid = suspects
                .find(|&i| i >= lo && i < hi)
                .unwrap_or(lo + (hi - lo) / 2);
            let rev = self.revision(Some(&history[mid].commit)).await?;
            match self.probe(round, service, &rev, eval).await? {
                Outcome::Passed => lo = mid + 1,
                Outcome::Failed { command: c, .. } if c == command => hi = mid,
                _ => return Ok(None),
            }
        }
        let Some(member) = history.get(lo) else {
            return Ok(None);
        };
        let bad = self.revision(Some(&member.commit)).await?;
        let Some(parent) = bad.parent else {
            return Ok(None);
        };
        let before = self.revision(Some(&parent)).await?;
        Ok(
            (self.probe(round, service, &before, eval).await? == Outcome::Passed)
                .then_some(member.task),
        )
    }

    /// Hold the line through the handoff and check the tip once more.
    pub async fn push(&self, key: &str, host: &dyn Push) -> Result<()> {
        let _landing = self.inner.landing.lock().await;
        let r = self
            .inner
            .book()
            .rounds
            .last()
            .filter(|r| r.key == key)
            .cloned()
            .context("That round is no longer current")?;
        ensure!(
            !self.inner.holding() && r.result == Some(RoundResult::Passed),
            "A passing round is required"
        );
        ensure!(
            self.revision(None).await?.commit == r.commit
                && self.inner.service(true)?.environment() == &r.environment,
            "The tip or runner changed after the round"
        );
        host.publish(self.line(), &r).await
    }
}
