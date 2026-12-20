//! A frozen task waits in completion order. One worker takes the front
//! window for everyone. The log keeps its membership through a restart.
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::book::{Book, Phase};
use super::engine::{FAILURES, Inner};
use super::log::RunEvent;
use super::{Owed, RunHandle, TaskId, TodoFrom, TodoState};
use crate::evals::{EvalJob, Evals, Outcome};
use crate::{Attempt, Batches, Candidate, Frozen, Keep, Receipt, Staged};
use anyhow::{Context as _, Result, ensure};

/// A person's decision is good only for this candidate and this check.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Proposal {
    pub task: TaskId,
    pub card: u64,
    #[serde(default)]
    pub accepted: bool,
    pub batch: u64,
    pub parent: String,
    pub files: Vec<std::path::PathBuf>,
    pub receipt: Receipt,
}

#[derive(Debug)]
pub(super) struct Queue {
    pub waiting: Vec<TaskId>,
    pub active: Vec<TaskId>,
    pub checking: Vec<TaskId>,
    pub proposals: BTreeMap<TaskId, Proposal>,
    pub active_number: u64,
    pub number: u64,
    pub window: usize,
    pub approval: BTreeSet<TaskId>,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            waiting: Vec::new(),
            active: Vec::new(),
            checking: Vec::new(),
            proposals: BTreeMap::new(),
            active_number: 0,
            number: 0,
            window: 4,
            approval: BTreeSet::new(),
        }
    }
}

impl RunHandle {
    pub fn proposal(&self, task: TaskId) -> Option<Proposal> {
        self.inner.book().batches.proposals.get(&task).cloned()
    }

    /// Ask the person about the exact commit before this task may land.
    pub fn require_approval(&self, task: TaskId) -> Result<()> {
        ensure!(
            self.inner.host.workspaces.batches().is_some(),
            "This host cannot approve an exact commit"
        );
        self.inner.record_with(|book| {
            let t = book.task(task).context("No such task")?;
            ensure!(
                !matches!(t.phase, Phase::Landing | Phase::Landed(_) | Phase::Dropped),
                "The task is landing or over"
            );
            Ok((RunEvent::ApprovalRequired { task }, ()))
        })
    }
}

impl Book {
    pub(super) fn window(&self) -> Vec<TaskId> {
        let mut group = Vec::new();
        for id in &self.batches.waiting {
            if !self.task(*id).is_some_and(|t| t.phase == Phase::Evaluating) {
                continue;
            }
            // A previous check can have returned while the agent was on
            // another task. Its folder must be free before staging again.
            if self
                .task(*id)
                .and_then(|t| t.agent)
                .and_then(|a| self.current(a))
                != Some(*id)
            {
                continue;
            }
            if self.batches.approval.contains(id) {
                if group.is_empty() {
                    group.push(*id);
                }
                break;
            }
            group.push(*id);
            if group.len() == self.batches.window {
                break;
            }
        }
        group
    }

    fn sources(&self) -> Result<Vec<Frozen>> {
        self.batches
            .active
            .iter()
            .map(|&task| {
                let t = self.task(task).context("A frozen task is missing")?;
                Ok(Frozen {
                    attempt: self.attempt(task).context("A frozen attempt is missing")?,
                    message: super::prompt::commit_message(task, t),
                    eval: t.new.eval.clone(),
                })
            })
            .collect()
    }
}

/// A failure at one position invalidates only the candidates after it.
/// A later failure can arrive first, so the boundary only moves back.
struct Position<'a> {
    index: usize,
    end: &'a tokio::sync::watch::Sender<usize>,
}

impl Position<'_> {
    fn failed(&self) {
        self.end.send_if_modified(|end| {
            if self.index + 1 < *end {
                *end = self.index + 1;
                true
            } else {
                false
            }
        });
    }

    async fn check(&self, service: &dyn Evals, job: &EvalJob) -> Result<Option<Receipt>> {
        let mut end = self.end.subscribe();
        if self.index >= *end.borrow() {
            return Ok(None);
        }
        let pending = service.submit(job.clone()).await?;
        let mut answer = service.receipt(pending);
        let receipt = tokio::select! {
            result = &mut answer => result?,
            _ = async { let _ = end.wait_for(|n| self.index >= *n).await; } => {
                service.cancel(pending);
                answer.await?
            }
        };
        if let Some(r) = &receipt {
            ensure!(
                r.matches(job, service.environment()) && r.settings.is_some(),
                "The runner answered a different eval"
            );
        }
        Ok(receipt)
    }
}

impl Inner {
    pub(super) async fn sync_conflict(&self, attempt: Attempt) -> Result<()> {
        let Some(paths) = self.host.workspaces.conflicts(&self.line, attempt).await? else {
            return Ok(());
        };
        let task = TaskId(attempt.task);
        let changed = {
            let book = self.book();
            if book.attempt(task) != Some(attempt) {
                return Ok(());
            }
            let entry = book.task(task).context("No such task")?;
            let old = entry.todos.iter().find_map(|item| match &item.from {
                TodoFrom::Engine(Owed::Conflict { paths }) if item.state != TodoState::Done => {
                    Some(paths.as_slice())
                }
                _ => None,
            });
            old.unwrap_or_default() != paths
        };
        if changed {
            self.record(RunEvent::WorkspaceConflict { task, paths })?;
        }
        Ok(())
    }

    pub(super) fn service(&self, round: bool) -> Result<std::sync::Arc<dyn Evals>> {
        if let Some(service) = &self.service {
            if round && let Some(runner) = service.round_runner() {
                return Ok(runner);
            }
            return Ok(service.clone());
        }
        #[cfg(unix)]
        {
            let slots = crate::evals::Slots {
                line: self.line.clone(),
                checker: self.host.checker.clone(),
                workspaces: self.host.workspaces.clone(),
            };
            Ok(std::sync::Arc::new(crate::evals::LocalEvals::for_run(
                slots,
                &self.evals,
                round,
            )?))
        }
        #[cfg(not(unix))]
        anyhow::bail!("The host must supply an eval service")
    }

    async fn check_one(
        &self,
        service: &dyn Evals,
        host: &dyn Batches,
        id: u64,
        work: &Frozen,
        candidate: Candidate,
        position: Position<'_>,
    ) -> Result<Option<Receipt>> {
        let task = TaskId(work.attempt.task);
        let job = EvalJob {
            commit: candidate.commit,
            tree: candidate.tree,
            commands: work.eval.commands.clone(),
            reading: work.eval.reading.clone(),
            environment: Some(service.environment().clone()),
            needs_build: false,
        };
        let logged = self.book().receipts.get(&job.commit).cloned();
        let previous = candidate.checked.or_else(|| logged.clone());
        let receipt = if candidate.published {
            // A cancelled successor has no receipt. The prefix below
            // must still account for every member up to the failure.
            previous
        } else if let Some(saved) = previous.filter(|r| r.matches(&job, service.environment())) {
            Some(saved)
        } else {
            position.check(service, &job).await?
        };
        let Some(receipt) = receipt else {
            return Ok(None);
        };
        ensure!(
            receipt.final_answer() && receipt.matches(&job, &receipt.environment),
            "Invalid candidate receipt"
        );
        if logged.as_ref() != Some(&receipt) {
            self.record(RunEvent::EvalRecorded {
                task,
                receipt: Box::new(receipt.clone()),
            })?;
        }
        host.checked(&self.line, id, &receipt).await?;
        if matches!(receipt.outcome, Outcome::Failed { .. }) {
            position.failed();
        }
        Ok(Some(receipt))
    }

    fn finish_batch(&self, window: usize, results: Vec<RunEvent>) -> Result<()> {
        self.record(RunEvent::BatchFinished { window, results })
    }

    pub(super) async fn batch(&self, task: TaskId) -> Result<()> {
        let _landing = self.landing.lock().await;
        let host = self
            .host
            .workspaces
            .batches()
            .context("The host no longer supports batches")?;
        if self.book().batches.active.is_empty() {
            // Let simultaneous completions join the same move, without
            // waiting for a running agent or a full window.
            if self.book().window().first() != Some(&task) {
                drop(_landing);
                tokio::task::yield_now().await;
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
            if self.holding() {
                return Ok(());
            }
            let selected = self.record_with(|book| {
                let tasks = book.window();
                ensure!(
                    tasks.first() == Some(&task),
                    "The head of the queue changed"
                );
                Ok((
                    RunEvent::BatchStarted {
                        tasks,
                        number: book
                            .batches
                            .proposals
                            .get(&task)
                            .map_or(book.batches.number + 1, |p| p.batch),
                    },
                    (),
                ))
            });
            if selected.is_err() && self.book().window().first() != Some(&task) {
                return Ok(());
            }
            selected?;
        }
        let (id, window, first, approval, approved, sources) = {
            let book = self.book();
            let q = &book.batches;
            let first = *q.active.first().context("No work in the batch")?;
            if !q.active.contains(&task) {
                return Ok(());
            }
            (
                q.active_number,
                q.window,
                first,
                q.approval.contains(&first),
                q.proposals.get(&first).cloned(),
                book.sources()?,
            )
        };
        let staged = host.stage(&self.line, id, &sources).await?;
        let candidates = match staged {
            Staged::Back(message) => {
                self.sync_conflict(sources.first().context("No source")?.attempt)
                    .await?;
                return self.finish_batch(
                    window,
                    vec![RunEvent::Back {
                        task: first,
                        message,
                    }],
                );
            }
            Staged::Ready(candidates) => candidates,
        };
        ensure!(
            !candidates.is_empty() && candidates.len() <= sources.len(),
            "Invalid candidate count"
        );
        let published = candidates[0].published;
        let checking = sources
            .iter()
            .take(candidates.len())
            .map(|s| TaskId(s.attempt.task))
            .collect::<Vec<_>>();
        if self.book().batches.checking != checking {
            self.record(RunEvent::BatchChecking { tasks: checking })?;
        }
        let service = self.service(false)?;
        let (end, _) = tokio::sync::watch::channel(candidates.len());
        let checks = futures::future::join_all(sources.iter().zip(candidates).enumerate().map(
            |(index, (source, c))| {
                self.check_one(
                    service.as_ref(),
                    host,
                    id,
                    source,
                    c,
                    Position { index, end: &end },
                )
            },
        ))
        .await;
        let mut receipts = Vec::new();
        let mut failed = false;
        for result in checks {
            let checked = result?;
            if !failed {
                let receipt = checked.context("Missing a receipt before the end of the batch")?;
                failed = matches!(receipt.outcome, Outcome::Failed { .. });
                receipts.push(receipt);
            }
        }
        let n = receipts
            .iter()
            .take_while(|r| !matches!(r.outcome, Outcome::Failed { .. }))
            .count();
        let (passed, tail) = receipts.split_at(n);
        if approval
            && let Some(check) = passed.first()
            && !published
        {
            let revision = host.revision(&self.line, Some(&check.commit)).await?;
            let parent = revision.parent.context("No candidate parent")?;
            if host.revision(&self.line, None).await?.commit != parent {
                return self.finish_batch(window, Vec::new());
            }
            if !approved.is_some_and(|p| {
                p.accepted && p.receipt == *check && p.parent == parent && p.batch == id
            }) {
                return self.record_with(|book| {
                    Ok((
                        RunEvent::BatchProposed {
                            proposal: Box::new(Proposal {
                                task: first,
                                card: book.next_card(),
                                accepted: false,
                                batch: id,
                                parent,
                                files: revision.files,
                                receipt: check.clone(),
                            }),
                        },
                        (),
                    ))
                });
            }
            self.record(RunEvent::BatchApproved {
                commit: check.commit.clone(),
            })?;
        }
        let mut results = Vec::new();
        if !passed.is_empty() {
            let Some(published) = host.publish(&self.line, id, passed).await? else {
                return self.finish_batch(window, Vec::new());
            };
            ensure!(published.len() == n, "The published prefix changed length");
            for ((source, receipt), member) in sources.iter().zip(passed).zip(published) {
                ensure!(
                    member.commit == receipt.commit,
                    "The published commit differs from its receipt"
                );
                let task = TaskId(source.attempt.task);
                results.push(match &receipt.outcome {
                    Outcome::TimedOut { command, log, .. } => RunEvent::EvalTimedOut {
                        task,
                        command: command.clone(),
                        log: log.clone(),
                    },
                    _ => RunEvent::EvalPassed { task },
                });
                results.push(RunEvent::Landed {
                    task,
                    commit: Some(member.commit),
                    files: member.files,
                });
            }
        }
        let failure = if let Some((
            Outcome::Failed {
                command,
                ending,
                log,
            },
            source,
        )) = tail.first().map(|r| &r.outcome).zip(sources.get(n))
        {
            results.push(RunEvent::EvalFailed {
                task: TaskId(source.attempt.task),
                command: command.clone(),
                ending: ending.clone(),
                log: log.clone(),
            });
            Some((command, source))
        } else {
            None
        };
        let next = if failure.is_some() {
            (window / 2).max(1)
        } else if n == sources.len() && passed.iter().all(|r| r.outcome == Outcome::Passed) {
            window.saturating_add(1)
        } else {
            window
        };
        self.finish_batch(next, results)?;
        if let Some((command, source)) = failure {
            let task = TaskId(source.attempt.task);
            if self.book().failures(task, command) >= FAILURES {
                self.fail(task, format!("`{command}` failed {FAILURES} times"))?;
            }
        }
        for source in sources.iter().take(n) {
            self.host
                .workspaces
                .close(&self.line, source.attempt, Keep::Nothing)
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evals::{EnvironmentDigest, JobId, LocalSettings, Queue};
    use futures::future::BoxFuture;
    use std::sync::Mutex;
    use tokio::sync::Notify;

    struct Script {
        answer: Receipt,
        pending: Mutex<Vec<bool>>,
        cancelled: Notify,
    }

    impl Evals for Script {
        fn environment(&self) -> &EnvironmentDigest {
            &self.answer.environment
        }

        fn submit(&self, job: EvalJob) -> BoxFuture<'_, Result<JobId>> {
            Box::pin(async move {
                assert!(self.answer.matches(&job, self.environment()));
                let mut pending = self.pending.lock().unwrap();
                pending.push(true);
                Ok(JobId(pending.len() as u64))
            })
        }

        fn receipt(&self, job: JobId) -> BoxFuture<'_, Result<Option<Receipt>>> {
            Box::pin(async move {
                if job == JobId(3) {
                    self.cancelled.notified().await;
                }
                let mut pending = self.pending.lock().unwrap();
                let index = usize::try_from(job.0)? - 1;
                ensure!(std::mem::take(&mut pending[index]), "Already collected");
                Ok((job != JobId(3)).then(|| self.answer.clone()))
            })
        }

        fn cancel(&self, job: JobId) {
            assert_eq!(job, JobId(3));
            self.cancelled.notify_one();
        }
    }

    #[tokio::test]
    async fn a_broken_parent_cancels_and_collects_its_successor_and_leaves_earlier_checks_alone()
    -> Result<()> {
        let service = Script {
            answer: Receipt {
                commit: "one".into(),
                tree: "tree".into(),
                commands: vec!["count".into()],
                reading: vec![],
                environment: EnvironmentDigest("script".into()),
                job: JobId(1),
                queue: Queue::Fast,
                settings: Some(LocalSettings::default().public()),
                elapsed: Duration::ZERO,
                logs: vec![],
                outcome: Outcome::Passed,
            },
            pending: Mutex::default(),
            cancelled: Notify::new(),
        };
        let job = EvalJob {
            commit: service.answer.commit.clone(),
            tree: service.answer.tree.clone(),
            commands: service.answer.commands.clone(),
            reading: vec![],
            environment: Some(service.environment().clone()),
            needs_build: false,
        };
        crate::conformance::same_eval(&service, job.clone()).await?;
        let (end, _) = tokio::sync::watch::channel(4);
        let member = |index| Position { index, end: &end };
        let third = member(2);
        let mut check = Box::pin(third.check(&service, &job));
        assert!(futures::poll!(&mut check).is_pending());
        member(1).failed();
        member(2).failed();
        assert!(check.await?.is_none());
        assert!(member(3).check(&service, &job).await?.is_none());
        assert_eq!(
            member(0).check(&service, &job).await?,
            Some(service.answer.clone())
        );
        assert_eq!(*service.pending.lock().unwrap(), [false; 4]);
        Ok(())
    }
}
