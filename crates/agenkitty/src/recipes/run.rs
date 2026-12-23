use std::path::Path;
use std::time::Instant;

use agenkitty_core::recipes::{Chosen, ChosenScope, TestOutcome, TestReport, TestRun};
use anyhow::{Context as _, Result};

use agenkitty_run::{CheckJob, Checker};

use super::counts;
use crate::tools::session::redact_text;

/// Where commands run.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    /// The person's checkout, whose settings apply.
    pub workspace: &'a Path,
    /// The top of the checkout they run in.
    pub worktree: &'a Path,
    /// The workspace's folder in that checkout.
    pub root: &'a Path,
}

impl<'a> Place<'a> {
    /// In the person's own checkout.
    pub(crate) fn here(workspace: &'a Path) -> Self {
        Self {
            workspace,
            worktree: workspace,
            root: workspace,
        }
    }
}

/// Run every scope's commands in the command sandbox, one after another and
/// for as long as they take. A command that fails skips the rest of its
/// scope, and the other scopes still run.
pub(crate) async fn run(
    checker: &dyn Checker,
    place: Place<'_>,
    asked: String,
    chosen: &Chosen,
) -> Result<TestReport> {
    let started = Instant::now();
    let mut runs = Vec::new();
    for scope in &chosen.scopes {
        let mut failed = false;
        for command in &scope.run {
            let run = if failed {
                skipped(scope, command)
            } else {
                run_one(checker, place, scope, command).await?
            };
            failed |= run.outcome == TestOutcome::Failed;
            runs.push(run);
        }
    }
    Ok(TestReport {
        asked,
        scopes: chosen
            .scopes
            .iter()
            .map(|scope| scope.name.clone())
            .collect(),
        passed: runs.iter().all(|run| run.outcome == TestOutcome::Passed),
        runs,
        duration_ms: milliseconds(started),
    })
}

async fn run_one(
    checker: &dyn Checker,
    place: Place<'_>,
    scope: &ChosenScope,
    command: &str,
) -> Result<TestRun> {
    let started = Instant::now();
    let log = tempfile::NamedTempFile::new().context("Could not make a file for the output")?;
    let cwd = match &scope.dir {
        Some(dir) => place.root.join(dir),
        None => place.root.to_path_buf(),
    };
    let ended = checker
        .check(CheckJob {
            command,
            workspace: place.workspace,
            worktree: place.worktree,
            cwd: &cwd,
            log: log.path(),
        })
        .await
        .with_context(|| format!("Could not run `{command}`"))?;
    let output = redact_text(&plain_text(&shown_output(log.path())?));
    Ok(TestRun {
        scope: scope.name.clone(),
        command: command.to_owned(),
        dir: scope.dir.clone(),
        outcome: if ended.passed {
            TestOutcome::Passed
        } else {
            TestOutcome::Failed
        },
        ending: ended.ending,
        counts: counts(&output),
        output,
        duration_ms: milliseconds(started),
    })
}

fn skipped(scope: &ChosenScope, command: &str) -> TestRun {
    TestRun {
        scope: scope.name.clone(),
        command: command.to_owned(),
        dir: scope.dir.clone(),
        outcome: TestOutcome::Skipped,
        ending: "not run".to_owned(),
        counts: None,
        output: String::new(),
        duration_ms: 0,
    }
}

#[cfg(unix)]
fn shown_output(path: &Path) -> Result<String> {
    crate::tools::process::shown_output(path).context("Could not read the output")
}

#[cfg(not(unix))]
fn shown_output(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).context("Could not read the output")
}

/// `text` without terminal escape sequences.
fn plain_text(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(char) = chars.next() {
        if char != '\u{1b}' {
            plain.push(char);
            continue;
        }
        // `ESC [ … letter` styles; any other sequence is two characters.
        if chars.next() == Some('[') {
            for char in chars.by_ref() {
                if ('@'..='~').contains(&char) {
                    break;
                }
            }
        }
    }
    plain
}

fn milliseconds(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(all(test, target_os = "linux"))]
#[path = "run_tests.rs"]
mod tests;
