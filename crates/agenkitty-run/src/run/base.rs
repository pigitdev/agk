//! The base of a try (RFC-127): each of a task's eval commands, run once on
//! the commit its try started from. A command that passed there too guards
//! what was there rather than shows the goal holds; one that failed there
//! the same way a candidate fails shows the change did not touch it.
//!
//! Base jobs run in a slot folder of their own, only while no batch or round
//! is under way, and give way the moment one starts, so they never delay a
//! candidate. Nothing waits for them.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use super::engine::Inner;
use super::log::RunEvent;
use super::records::TaskId;
use super::stops::Mark;
use crate::harness::CheckJob;
use crate::workspaces::{Attempt, Revision};

/// What one command did on the commit a try started from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum BaseResult {
    Passed,
    Failed {
        mark: Mark,
    },
    /// It timed out there, or couldn't run.
    Unknown,
}

/// The base of a try: its commands, and what each did there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Base {
    /// Which try, counted from 1.
    pub attempt: u32,
    pub commands: Vec<String>,
    pub results: Vec<BaseResult>,
}

impl Base {
    /// Every one of `commands`, the same ones, passed on the base.
    pub fn guards(&self, attempt: u32, commands: &[String]) -> bool {
        self.attempt == attempt
            && !commands.is_empty()
            && self.commands == commands
            && self.results.iter().all(|r| *r == BaseResult::Passed)
    }

    /// The failures on the base, each with its command, as sightings of
    /// their marks.
    pub fn failures(&self) -> impl Iterator<Item = (&Mark, &str)> {
        self.results.iter().filter_map(|result| match result {
            BaseResult::Failed { mark } => self
                .commands
                .get(mark.index)
                .map(|command| (mark, command.as_str())),
            BaseResult::Passed | BaseResult::Unknown => None,
        })
    }
}

/// Run `commands` on the base of `task`'s try `attempt` and record what
/// each did, if the try is still the task's own by then. Returns without a
/// record when the host doesn't know the base or the run holds.
pub(super) async fn check(
    inner: Arc<Inner>,
    task: TaskId,
    attempt: Attempt,
    commands: Vec<String>,
) -> Result<()> {
    let host = inner
        .host
        .workspaces
        .batches()
        .context("The host no longer supports batches")?;
    let Some(base) = host.base(&inner.line, attempt).await? else {
        return Ok(());
    };
    let mut results = Vec::with_capacity(commands.len());
    for (index, command) in commands.iter().enumerate() {
        let Some(result) = command_on(&inner, &base, attempt, index, command).await? else {
            return Ok(());
        };
        results.push(result);
    }
    inner.record_with(|book| {
        anyhow::ensure!(
            book.attempt(task) == Some(attempt)
                && book
                    .task(task)
                    .is_some_and(|t| t.new.eval.commands == commands),
            "The try changed while its base was checked"
        );
        Ok((
            RunEvent::BaseChecked {
                task,
                attempt: attempt.number,
                commands,
                results,
            },
            (),
        ))
    })
}

/// Run `command` once on `base` while the run is idle, starting it again
/// each time a batch or round makes it give way. None when the run holds.
async fn command_on(
    inner: &Inner,
    base: &Revision,
    attempt: Attempt,
    index: usize,
    command: &str,
) -> Result<Option<BaseResult>> {
    let mut changes = inner.updates.subscribe();
    loop {
        if inner.holding() || !inner.book().before_landing(attempt) {
            return Ok(None);
        }
        if !idle(inner) {
            // The book changes when a batch or round finishes.
            if changes.changed().await.is_err() {
                return Ok(None);
            }
            continue;
        }
        let run = run_command(inner, base, attempt, index, command);
        let given_way = async {
            loop {
                if changes.changed().await.is_err() || inner.holding() || !idle(inner) {
                    return;
                }
            }
        };
        tokio::select! {
            result = run => return result.map(Some),
            () = given_way => {}
        }
    }
}

/// No batch or round is under way. Each starts and ends with a change to
/// the book, which wakes a base job waiting for this. The landing lock
/// would not do: a batch still holds it after its last change.
fn idle(inner: &Inner) -> bool {
    let book = inner.book();
    book.batches.active.is_empty() && book.rounds.last().is_none_or(|r| r.result.is_some())
}

async fn run_command(
    inner: &Inner,
    base: &Revision,
    attempt: Attempt,
    index: usize,
    command: &str,
) -> Result<BaseResult> {
    let host = inner
        .host
        .workspaces
        .batches()
        .context("The host no longer supports batches")?;
    let settings = inner.host.checker.settings();
    // The slot after the eval service's own, so a base job never shares a
    // folder with a candidate.
    let slot = settings.fast_slots + settings.slow_slots;
    let place = host.evaluator(&inner.line, slot, &base.commit).await?;
    let logs = inner
        .evals
        .join("base")
        .join(format!("{}-{}", attempt.task, attempt.number));
    std::fs::create_dir_all(&logs)?;
    let log = logs.join(format!("{}.log", index + 1));
    let job = CheckJob {
        command,
        workspace: &inner.line.workspace,
        worktree: &place.folder,
        cwd: &place.root,
        log: &log,
    };
    let answer = match inner.host.checker.within(job, settings.slow_limit).await {
        Ok(answer) => answer,
        Err(error) => {
            tracing::warn!(%error, task = attempt.task, command, "a base command couldn't run");
            return Ok(BaseResult::Unknown);
        }
    };
    Ok(match answer {
        Some(run) if run.passed => BaseResult::Passed,
        Some(run) => {
            let [line, workspace, evals] = inner.run_folders();
            let folders = [
                place.folder.as_path(),
                place.root.as_path(),
                line,
                workspace,
                evals,
            ];
            BaseResult::Failed {
                mark: Mark::new(index, &run.ending, &log, &folders),
            }
        }
        None => BaseResult::Unknown,
    })
}
