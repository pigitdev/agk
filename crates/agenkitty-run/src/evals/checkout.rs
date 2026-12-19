//! A slot borrows Git objects from the host repository. A commit made
//! after the slot was first used is already visible by its object name.

use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result, ensure};

use super::{EvalJob, LocalSettings};
use crate::git::git;

/// Check the object itself, before looking for a receipt. A tag, a branch
/// or a replacement object mustn't stand in for the commit named.
pub(super) async fn verify(repo: &Path, job: &EvalJob) -> Result<()> {
    ensure!(
        matches!(job.commit.len(), 40 | 64) && job.commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "An eval needs the full commit id"
    );
    let names = git(
        repo,
        &[
            "--no-replace-objects",
            "log",
            "--no-walk",
            "--no-show-signature",
            "--no-decorate",
            "--format=%H %T",
            &job.commit,
            "--",
        ],
    )
    .await?;
    ensure!(
        names == format!("{} {}", job.commit, job.tree),
        "The eval's commit and tree don't match"
    );
    Ok(())
}

fn name(path: &Path) -> Result<&str> {
    path.to_str().context("An eval path isn't UTF-8")
}

/// Only ever clean a slot we made. In particular a missing .git directory
/// mustn't let Git walk up to the host's repository.
pub(super) async fn checkout(
    repo: &Path,
    slot: &Path,
    job: &EvalJob,
    settings: &LocalSettings,
) -> Result<()> {
    let git_dir = slot.join(".git");
    let source = git_dir.join("agk-source");
    if !slot.try_exists()? {
        git(
            repo,
            &[
                "clone",
                "--shared",
                "--no-checkout",
                "--",
                name(repo)?,
                name(slot)?,
            ],
        )
        .await?;
        fs::write(&source, name(repo)?)?;
    }
    ensure!(
        slot.canonicalize()? == slot
            && git_dir.symlink_metadata()?.is_dir()
            && fs::read_to_string(&source)? == name(repo)?
            && git(slot, &["rev-parse", "--show-toplevel"]).await? == name(slot)?,
        "This isn't an eval slot for this repository"
    );
    let mut clean = vec!["clean", "-ffdx"];
    let excludes: Vec<_> = settings
        .keep
        .iter()
        .map(|folder| format!("/{folder}/"))
        .collect();
    if !settings.keep.is_empty() {
        let mut args = vec![
            "--no-replace-objects",
            "ls-tree",
            "--name-only",
            &job.commit,
            "--",
        ];
        args.extend(settings.keep.iter().map(String::as_str));
        ensure!(
            git(slot, &args).await?.is_empty(),
            "The candidate tracks a kept folder"
        );
        for pattern in &excludes {
            clean.extend(["-e", pattern]);
        }
    }
    git(slot, &clean).await?;
    git(
        slot,
        &[
            "--no-replace-objects",
            "checkout",
            "--force",
            "--detach",
            "--no-recurse-submodules",
            &job.commit,
            "--",
        ],
    )
    .await?;
    for folder in &settings.keep {
        let path = slot.join(folder);
        fs::create_dir_all(&path)?;
        ensure!(
            path.symlink_metadata()?.is_dir(),
            "A kept folder isn't a directory"
        );
    }
    Ok(())
}
