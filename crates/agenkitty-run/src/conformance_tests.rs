//! agk's two answers to [`Workspaces`](crate::Workspaces) pass every check.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use futures::future::BoxFuture;

use crate::conformance::{Bench, Kept, Subject, every_check};
use crate::{GitWorktrees, Line, MemoryWorkspaces};

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .context("git runs")?;
    if !output.status.success() {
        bail!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// A temporary folder with a checkout in it whose one commit holds the
/// readme, and where the answer's folders go.
fn checkout(git_repository: bool) -> Result<(tempfile::TempDir, PathBuf, PathBuf)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo)?;
    std::fs::write(repo.join("README.md"), "A test repository.\n")?;
    if git_repository {
        git(&repo, &["init", "--quiet", "--initial-branch", "main"])?;
        for (key, value) in [
            ("user.name", "Workspaces Test"),
            ("user.email", "workspaces@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            git(&repo, &["config", key, value])?;
        }
        git(&repo, &["add", "README.md"])?;
        git(&repo, &["commit", "--quiet", "-m", "init"])?;
    }
    Ok((dir, repo, root.join("folders")))
}

struct GitBench;

impl Bench for GitBench {
    type Answer = GitWorktrees;
    type Keep = tempfile::TempDir;

    fn fresh(&self) -> BoxFuture<'_, Result<Subject<GitWorktrees, tempfile::TempDir>>> {
        Box::pin(async {
            let (keep, workspace, folders) = checkout(true)?;
            Ok(Subject {
                answer: GitWorktrees::new(Some(folders)),
                workspace,
                keep,
            })
        })
    }

    fn kept<'a>(
        &'a self,
        subject: &'a Subject<GitWorktrees, tempfile::TempDir>,
        line: &'a Line,
        kept: Kept<'a>,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let branch = match kept {
                Kept::Aside(name) => name.to_owned(),
                Kept::Closed(attempt) => format!("{}.t{}", line.name, attempt.task),
            };
            Ok(
                git(&subject.workspace, &["show", &format!("{branch}:{path}")])
                    .ok()
                    .map(|text| format!("{text}\n")),
            )
        })
    }

    fn state<'a>(&'a self, workspace: &'a Path) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            Ok([
                git(workspace, &["symbolic-ref", "HEAD"])?,
                git(workspace, &["rev-parse", "HEAD"])?,
                git(workspace, &["ls-files", "--stage"])?,
                git(
                    workspace,
                    &["status", "--porcelain", "--untracked-files=all"],
                )?,
            ]
            .join("\n"))
        })
    }
}

struct MemoryBench;

impl Bench for MemoryBench {
    type Answer = MemoryWorkspaces;
    type Keep = tempfile::TempDir;

    fn fresh(&self) -> BoxFuture<'_, Result<Subject<MemoryWorkspaces, tempfile::TempDir>>> {
        Box::pin(async {
            let (keep, workspace, folders) = checkout(false)?;
            Ok(Subject {
                answer: MemoryWorkspaces::new(folders),
                workspace,
                keep,
            })
        })
    }

    fn kept<'a>(
        &'a self,
        subject: &'a Subject<MemoryWorkspaces, tempfile::TempDir>,
        line: &'a Line,
        kept: Kept<'a>,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            Ok(match kept {
                Kept::Aside(name) => subject.answer.kept(line, Some(name), 0, path),
                Kept::Closed(attempt) => subject.answer.kept(line, None, attempt.task, path),
            })
        })
    }

    fn state<'a>(&'a self, _workspace: &'a Path) -> BoxFuture<'a, Result<String>> {
        Box::pin(async { Ok(String::new()) })
    }
}

#[tokio::test]
async fn git_worktrees_pass_every_check() {
    every_check(&GitBench).await.expect("every check passes");
}

#[tokio::test]
async fn the_answer_in_memory_passes_every_check() {
    every_check(&MemoryBench).await.expect("every check passes");
}
