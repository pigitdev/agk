//! Deleting a plan: its files, the worktrees its runs made, and the branches
//! that hold no work of their own. A branch with work stays, for the person
//! to keep or delete.
//!
//! The run's log can come with the plan from elsewhere, so what is removed
//! is found from git and the plan's name alone, never from the log.

use std::path::{Path, PathBuf};

use agenkitty_core::plan::is_valid_slug;
use anyhow::{Context, Result, ensure};

use super::engine::evals_folder;
use super::engine::{RunLock, plan_files};
use super::log::Progress;
use super::log::RunLog;
use super::machines::PlanMachines;
use crate::machines::work::plan_folder;
use agenkitty_run::git;

/// What deleting a plan kept.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Deleted {
    /// The plan's branches with commits no other branch has, kept so their
    /// work isn't lost.
    pub kept: Vec<String>,
}

/// Delete the plan `slug` of `workspace`. `lock` shows no run holds it.
///
/// On a machine, only a folder Snout marked as this plan's goes, whatever the
/// log says.
pub(super) async fn delete(
    workspace: &Path,
    slug: &str,
    machines: Option<&PlanMachines>,
    worktrees: Option<&Path>,
    lock: RunLock,
) -> Result<Deleted> {
    ensure!(is_valid_slug(slug), "That isn't a plan's name");
    let (markdown, script, log) = plan_files(workspace, slug)?;
    ensure!(markdown.is_file(), "There is no plan by that name");
    let progress = Progress::read(&RunLog::new(log.clone()))?;
    let mut deleted = Deleted::default();
    if let Ok((repo, _)) = git::locate(workspace).await {
        deleted.kept = remove_branches(&repo, slug).await?;
        // The folder the runs kept their worktrees in, once it is empty of
        // work. Its place is worked out here: the log is a file of the
        // repository's, which can name any folder.
        if let Some(root) = worktrees {
            let folder = agenkitty_run::GitWorktrees::folder(root, &repo, slug);
            clear_output(&folder)?;
            let _ = std::fs::remove_dir(&folder);
        }
    }
    if let (Some(machines), Some(setup)) = (machines, &progress.setup)
        && !progress.machines.is_empty()
    {
        let folder = plan_folder(slug, &setup.session);
        machines.clear(&progress.machines, &folder).await;
    }
    let lock_file = log.with_file_name(format!("{slug}.run.lock"));
    for path in [&script, &log, &lock_file, &markdown] {
        remove(path)?;
    }
    drop(lock);
    Ok(deleted)
}

/// Take away what the plan's evals and checks left in `folder`.
fn clear_output(folder: &Path) -> Result<()> {
    let evals = evals_folder(folder);
    if evals.symlink_metadata().is_ok_and(|found| found.is_dir()) {
        std::fs::remove_dir_all(&evals)
            .with_context(|| format!("Could not delete {}", evals.display()))?;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("check-") && name.ends_with(".log") {
            remove(&entry.path())?;
        }
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Could not delete {}", path.display())),
    }
}

/// Take away the worktrees on the plan's branches, then each branch whose
/// commits are all on another branch. Returns the branches kept.
async fn remove_branches(repo: &Path, slug: &str) -> Result<Vec<String>> {
    let plan = format!("plan/{slug}");
    let branches = plan_branches(repo, slug).await?;
    if branches.is_empty() {
        return Ok(Vec::new());
    }
    for (path, branch) in worktrees(repo).await? {
        if branches.contains(&branch) && path != repo {
            git::remove_worktree(repo, &path, None).await?;
        }
    }
    git::git(repo, &["worktree", "prune"]).await?;
    // What each branch has that no branch outside the plan has; a task's
    // branch counts what its plan's branch lacks too.
    let outside = [
        format!("--exclude={plan}"),
        format!("--exclude={plan}.t*"),
        "--branches".to_owned(),
    ];
    let mut own = Vec::new();
    for branch in &branches {
        let mut args = vec!["rev-list", "--count", branch.as_str(), "--not"];
        if *branch != plan && branches.contains(&plan) {
            args.push(&plan);
        }
        args.extend(outside.iter().map(String::as_str));
        let count = git::git(repo, &args).await?;
        own.push((branch.clone(), count.trim() != "0"));
    }
    let mut kept = Vec::new();
    for (branch, has_work) in own {
        // A branch checked out where Snout can't take it stays too.
        if has_work || git::git(repo, &["branch", "-D", &branch]).await.is_err() {
            kept.push(branch);
        }
    }
    Ok(kept)
}

/// The branches a run of the plan `slug` makes: `plan/<slug>`, and one per
/// task.
async fn plan_branches(repo: &Path, slug: &str) -> Result<Vec<String>> {
    let plan = format!("plan/{slug}");
    let listed = git::git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/heads/{plan}"),
            &format!("refs/heads/{plan}.t*"),
        ],
    )
    .await?;
    let task = format!("{plan}.t");
    Ok(listed
        .lines()
        .filter_map(|line| line.strip_prefix("refs/heads/"))
        .filter(|branch| {
            *branch == plan
                || branch.strip_prefix(&task).is_some_and(|number| {
                    !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
                })
        })
        .map(str::to_owned)
        .collect())
}

/// Each worktree of the repository that has a branch checked out.
async fn worktrees(repo: &Path) -> Result<Vec<(PathBuf, String)>> {
    let listed = git::git(repo, &["worktree", "list", "--porcelain"]).await?;
    let mut found = Vec::new();
    let mut path = None;
    for line in listed.lines() {
        if let Some(at) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(at));
        } else if let Some(branch) = line.strip_prefix("branch refs/heads/")
            && let Some(path) = path.take()
        {
            found.push((path, branch.to_owned()));
        }
    }
    Ok(found)
}
