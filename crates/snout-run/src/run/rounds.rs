//! One round checks a single tip. Recorded probes let a restart follow
//! the same search without asking for an answer twice.
use super::limits::CANCEL_WAIT;
use super::{Eval, RunHandle, TaskId, log::RunEvent};
use crate::{
    Composed, Evals, HostRecord, Line, Receipt, Revision,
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
    /// An owed eval may already fail on its own task. Otherwise a
    /// failure must have a passing parent to identify a task.
    Failed {
        task: Option<TaskId>,
        command: String,
        log: std::path::PathBuf,
    },
    TimedOut {
        command: String,
    },
    /// A check had no answer within the run's wait for a round.
    Unanswered {
        after_ms: u64,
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

    /// Put landed commits on `onto`, for a host that publishes part of the
    /// line on a branch of its own. See [`crate::Batches::compose`].
    pub async fn compose(&self, onto: &str, commits: &[String]) -> Result<Composed> {
        self.inner
            .host
            .workspaces
            .batches()
            .context("This host cannot make a branch from landed commits")?
            .compose(self.line(), onto, commits)
            .await
    }

    /// Check a branch made from landed commits with the suite of the round
    /// `key`, which passed on the line. Only [`Push::publish`] may ask,
    /// while the line is held for it. The answer is kept with the round's,
    /// so a restart doesn't ask for it again. A run on hold starts no check,
    /// so this waits for it to go on.
    pub async fn check_beside(&self, key: &str, commit: &str) -> Result<Outcome> {
        ensure!(
            self.inner.landing.try_lock().is_none(),
            "Only a push checks a branch beside the line"
        );
        let round = self
            .inner
            .book()
            .rounds
            .last()
            .filter(|r| r.key == key && r.result == Some(RoundResult::Passed))
            .cloned()
            .context("A passing round is required")?;
        let mut changed = self.changes();
        while self.inner.on_hold() {
            ensure!(!self.inner.ending(), "The run has stopped");
            changed.changed().await?;
        }
        ensure!(!self.inner.ending(), "The run has stopped");
        let runner = self.inner.service(true)?;
        ensure!(
            runner.environment() == &round.environment,
            "The runner changed after the round"
        );
        let revision = self.revision(Some(commit)).await?;
        self.probe(&round, runner.as_ref(), &revision, &round.suite)
            .await
    }

    /// A key identifies one request, including after a restart.
    pub async fn check_round(&self, key: &str, expected: &str, suite: Eval) -> Result<Round> {
        ensure!(
            !key.is_empty() && !suite.commands.is_empty(),
            "A round needs a key and the whole suite"
        );
        let _landing = self.inner.landing.lock().await;
        ensure!(!self.inner.ending(), "The run has stopped");
        ensure!(
            !self.inner.on_hold(),
            "The run is paused. Let it go on first."
        );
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
                            .filter(|t| t.unchecked.as_ref().is_some_and(super::Unchecked::owes))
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
        let mut unanswered = None;
        for (member, eval) in checks {
            match self.probe(&round, service, &tip, eval).await? {
                Outcome::Passed => {
                    if let Some(m) = member
                        && self
                            .inner
                            .book()
                            .task(m.task)
                            .is_some_and(|t| t.unchecked.is_some())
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
                    failure.get_or_insert((member, eval, command, log));
                }
                Outcome::TimedOut { command, .. } => timeout = Some(command),
                Outcome::Unanswered { after } => unanswered = Some(after),
                Outcome::Cancelled => anyhow::bail!("Round cancelled"),
            }
        }
        let result = if let Some((owner, eval, command, log)) = failure {
            let history = &round;
            let task = history
                .bisect(owner, &command, |id| async move {
                    let rev = self.revision(Some(&id)).await?;
                    let outcome = self.probe(history, service, &rev, eval).await?;
                    Ok((outcome, rev.parent))
                })
                .await?;
            RoundResult::Failed { task, command, log }
        } else if let Some(command) = timeout {
            RoundResult::TimedOut { command }
        } else if let Some(after) = unanswered {
            RoundResult::Unanswered {
                after_ms: u64::try_from(after.as_millis()).unwrap_or(u64::MAX),
            }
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
        ensure!(!self.inner.ending(), "The round stopped");
        let id = service.submit(job.clone()).await?;
        let mut answer = service.receipt(id);
        let wait = self.inner.limits.round_wait();
        let mut expired = std::pin::pin!(super::batches::expire(wait));
        let r = loop {
            tokio::select! {
                receipt=&mut answer=>break receipt?.context("The check was cancelled")?,
                _=changed.changed()=>if self.inner.ending(){
                    service.cancel(id);
                    let _ = tokio::time::timeout(CANCEL_WAIT, &mut answer).await;
                    anyhow::bail!("The round stopped")
                },
                () = &mut expired => {
                    break match super::batches::let_go(service, id, &mut answer).await {
                        Some(r) => r,
                        None => {
                            // A restart follows the same path without waiting again.
                            let r = Receipt::unanswered(
                                &job,
                                id,
                                &round.environment,
                                wait.unwrap_or_default(),
                            );
                            self.inner.record(RunEvent::RoundChecked {
                                key: round.key.clone(),
                                receipt: Box::new(r.clone()),
                            })?;
                            return Ok(r.outcome);
                        }
                    };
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
            !self.inner.ending() && r.result == Some(RoundResult::Passed),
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

impl Round {
    async fn bisect<F>(
        &self,
        owner: Option<&Member>,
        command: &str,
        mut probe: impl FnMut(String) -> F,
    ) -> Result<Option<TaskId>>
    where
        F: Future<Output = Result<(Outcome, Option<String>)>> + Send,
    {
        // A task can add the very test it owes. Earlier revisions say
        // nothing about whether that test ever passed.
        let history = if let Some(member) = owner {
            match probe(member.commit.clone()).await?.0 {
                Outcome::Failed { .. } => return Ok(Some(member.task)),
                Outcome::Passed => (),
                _ => return Ok(None),
            }
            let index = self
                .members
                .iter()
                .position(|m| m.task == member.task)
                .context("Missing owner of an owed eval")?;
            &self.members[index + 1..]
        } else {
            let history = self
                .members
                .get(self.covered..)
                .context("Missing round history")?;
            if history.is_empty() || probe(self.base.clone()).await?.0 != Outcome::Passed {
                return Ok(None);
            }
            history
        };
        let (mut lo, mut hi) = (0, history.len());
        let mut suspects = history
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.owed.is_some().then_some(i));
        let mut bad = None;
        while lo < hi {
            let mid = suspects
                .find(|&i| i >= lo && i < hi)
                .unwrap_or(lo + (hi - lo) / 2);
            let member = &history[mid];
            let (outcome, parent) = probe(member.commit.clone()).await?;
            match outcome {
                Outcome::Passed => lo = mid + 1,
                Outcome::Failed { command: c, .. } if c == command => {
                    hi = mid;
                    bad = parent.map(|p| (member.task, p));
                }
                _ => return Ok(None),
            }
        }
        let Some((task, parent)) = bad else {
            return Ok(None);
        };
        Ok((probe(parent).await?.0 == Outcome::Passed).then_some(task))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round() -> Round {
        let suite = Eval {
            commands: vec!["suite".into()],
            reading: vec![],
        };
        Round {
            key: "first".into(),
            commit: "4".into(),
            base: "0".into(),
            suite,
            environment: EnvironmentDigest("runner".into()),
            covered: 0,
            members: (1..=4)
                .map(|id| Member {
                    task: TaskId(id),
                    commit: id.to_string(),
                    title: format!("Task {id}"),
                    owed: (id == 2).then(|| Eval {
                        commands: vec!["test".into()],
                        reading: vec![],
                    }),
                })
                .collect(),
            receipts: vec![],
            result: None,
        }
    }

    async fn search(owner: bool, fails_at: u32) -> Result<(Option<TaskId>, Vec<u32>)> {
        let round = round();
        let mut probes = Vec::new();
        let task = round
            .bisect(owner.then_some(&round.members[1]), "test", |id| {
                let n = id.parse::<u32>().expect("numbered test revision");
                probes.push(n);
                let outcome = if n >= fails_at || (owner && n < 2) {
                    Outcome::Failed {
                        command: "test".into(),
                        ending: "exit 1".into(),
                        log: "out".into(),
                    }
                } else {
                    Outcome::Passed
                };
                std::future::ready(Ok((outcome, n.checked_sub(1).map(|i| i.to_string()))))
            })
            .await?;
        Ok((task, probes))
    }

    #[tokio::test]
    async fn an_owed_eval_that_never_passed_names_the_task_that_added_it() -> Result<()> {
        assert_eq!(search(true, 2).await?, (Some(TaskId(2)), vec![2]));
        Ok(())
    }

    #[tokio::test]
    async fn an_owed_eval_that_passed_on_its_task_finds_the_later_break() -> Result<()> {
        assert_eq!(search(true, 3).await?, (Some(TaskId(3)), vec![2, 4, 3, 2]));
        Ok(())
    }

    #[tokio::test]
    async fn the_suite_still_starts_at_the_last_good_commit_and_checks_the_parent() -> Result<()> {
        assert_eq!(
            search(false, 3).await?,
            (Some(TaskId(3)), vec![0, 2, 4, 3, 2])
        );
        assert_eq!(search(false, 0).await?, (None, vec![0]));
        Ok(())
    }
}
