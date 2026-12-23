//! Snout's two answers to [`Workspaces`](crate::Workspaces) pass every check.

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
pub(crate) fn checkout(git_repository: bool) -> Result<(tempfile::TempDir, PathBuf, PathBuf)> {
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

#[tokio::test]
async fn a_branch_the_person_has_out_is_not_adopted() {
    use crate::{HostLog, LineStart, Workspaces};
    let (_keep, workspace, folders) = checkout(true).expect("a checkout");
    let answer = GitWorktrees::new(Some(folders));
    let refused = answer
        .adopt(&LineStart {
            workspace: workspace.clone(),
            name: "main".to_owned(),
            base: None,
            key: "main".to_owned(),
            log: HostLog::discard(),
        })
        .await
        .expect_err("the person's own branch is refused");
    let reason = refused.to_string();
    assert!(
        reason.contains(&workspace.display().to_string()),
        "the reason names the person's folder: {reason}"
    );
}

#[tokio::test]
async fn a_branch_made_outside_any_run_is_adopted_with_its_history() {
    use crate::{Attempt, HostLog, Keep, Landed, LineStart, Workspaces};
    let (_keep, workspace, folders) = checkout(true).expect("a checkout");
    git(&workspace, &["branch", "thread/one"]).expect("a branch");
    let answer = GitWorktrees::new(Some(folders));
    let line = answer
        .adopt(&LineStart {
            workspace: workspace.clone(),
            name: "thread/one".to_owned(),
            base: None,
            key: "one".to_owned(),
            log: HostLog::discard(),
        })
        .await
        .expect("the branch is adopted");
    let attempt = Attempt {
        agent: Some(1),
        ..Attempt::new(1, 1)
    };
    let place = answer.open(&line, attempt).await.expect("a folder");
    std::fs::write(place.root.join("work.txt"), "work\n").expect("work");
    answer
        .complete(&line, attempt, "Task 1")
        .await
        .expect("kept");
    let landed = answer
        .land(&line, &[attempt], "Task 1: Do the work")
        .await
        .expect("landed");
    assert!(
        matches!(
            landed,
            Landed::Taken {
                commit: Some(_),
                ..
            }
        ),
        "{landed:?}"
    );
    answer
        .close(&line, attempt, Keep::Nothing)
        .await
        .expect("closed");
    let log = git(&workspace, &["log", "--format=%s", "thread/one"]).expect("a log");
    assert_eq!(log, "Task 1: Do the work\ninit");
    assert_eq!(
        git(&workspace, &["symbolic-ref", "--short", "HEAD"]).expect("HEAD"),
        "main"
    );
    assert!(
        git(&workspace, &["status", "--porcelain"])
            .expect("status")
            .is_empty()
    );
}
