//! A frozen task waits in completion order. One worker takes the front
//! window for everyone. The log keeps its membership through a restart.
use std::collections::BTreeSet;
use std::time::Duration;

use super::book::{Book, Phase};
use super::engine::{FAILURES, Inner};
use super::log::RunEvent;
use super::{Owed, RunHandle, TaskId, TodoFrom, TodoState};
use crate::{
    Attempt, Batches, Candidate, CheckJob, FailedCheck, Frozen, Keep, Question, Receipt, Staged,
};
use anyhow::{Context as _, Result, ensure};

#[derive(Debug)]
pub(super) struct Queue {
    pub waiting: Vec<TaskId>,
    pub active: Vec<TaskId>,
    pub number: u64,
    pub window: usize,
    pub approval: BTreeSet<TaskId>,
    pub approved: Option<String>,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            waiting: Vec::new(),
            active: Vec::new(),
            number: 0,
            window: 4,
            approval: BTreeSet::new(),
            approved: None,
        }
    }
}

impl RunHandle {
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

    async fn check_one(
        &self,
        host: &dyn Batches,
        id: u64,
        work: &Frozen,
        candidate: Candidate,
    ) -> Result<Receipt> {
        let (commit, place) = match candidate {
            Candidate::Checked(receipt) => {
                ensure!(
                    receipt.eval == work.eval,
                    "The saved check belongs to a different eval"
                );
                return Ok(receipt);
            }
            Candidate::Check { commit, place } => (commit, place),
        };
        let mut receipt = Receipt {
            commit,
            eval: work.eval.clone(),
            failure: None,
        };
        for (n, command) in work.eval.commands.iter().enumerate() {
            let log = self
                .evals
                .join(format!("batch-{id}-{}-{n}.log", work.attempt.task));
            let check = self
                .host
                .checker
                .check(CheckJob {
                    command,
                    workspace: &self.line.workspace,
                    worktree: &place.folder,
                    cwd: &place.root,
                    log: &log,
                })
                .await?;
            if !check.passed {
                receipt.failure = Some(FailedCheck {
                    command: command.clone(),
                    ending: check.ending,
                    log,
                });
                break;
            }
        }
        host.checked(&self.line, id, &receipt).await?;
        Ok(receipt)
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
                        number: book.batches.number + 1,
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
                q.number,
                q.window,
                first,
                q.approval.contains(&first),
                q.approved.clone(),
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
        std::fs::create_dir_all(&self.evals)?;
        let checks = futures::future::join_all(
            sources
                .iter()
                .zip(candidates)
                .map(|(source, c)| self.check_one(host, id, source, c)),
        )
        .await;
        let receipts = checks.into_iter().collect::<Result<Vec<_>>>()?;
        let n = receipts.iter().take_while(|r| r.failure.is_none()).count();
        let (passed, tail) = receipts.split_at(n);
        if approval
            && let Some(check) = passed.first()
            && approved.as_ref() != Some(&check.commit)
        {
            let answer = self
                .ask_person(
                    Some(first),
                    Question {
                        title: format!("Land task {first}?"),
                        detail: Some(format!("Commit {}", check.commit)),
                        choices: vec!["Land".into(), "Return to the agent".into()],
                    },
                )
                .await;
            if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            if answer != Some(0) {
                return self.finish_batch(
                    window,
                    vec![RunEvent::Back {
                        task: first,
                        message: "The person declined this commit.".into(),
                    }],
                );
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
                results.push(RunEvent::EvalPassed { task });
                results.push(RunEvent::Landed {
                    task,
                    commit: Some(member.commit),
                    files: member.files,
                });
            }
        }
        let failure = tail
            .first()
            .and_then(|r| r.failure.as_ref())
            .zip(sources.get(n));
        if let Some((failed, source)) = failure {
            results.push(RunEvent::EvalFailed {
                task: TaskId(source.attempt.task),
                command: failed.command.clone(),
                ending: failed.ending.clone(),
                log: failed.log.clone(),
            });
        }
        let next = if failure.is_some() {
            (window / 2).max(1)
        } else if n == sources.len() {
            window.saturating_add(1)
        } else {
            window
        };
        self.finish_batch(next, results)?;
        if let Some((failed, source)) = failure {
            let task = TaskId(source.attempt.task);
            if self.book().failures(task, &failed.command) >= FAILURES {
                self.fail(
                    task,
                    format!("`{}` failed {FAILURES} times", failed.command),
                )?;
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
