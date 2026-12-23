//! A slot borrows Git objects from the host repository. A commit made
//! after the slot was first used is already visible by its object name.
//!
//! What runs in a slot can write anywhere in it, and Git runs programs its
//! configuration names. So a slot's Git folder is beside the slot, not in
//! it, and the host's Git is always told where that is.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};

use super::EvalJob;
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

/// The Git folder of the slot at `slot`, which nothing run there can write.
pub(super) fn git_folder(slot: &Path) -> PathBuf {
    slot.with_extension("git")
}

/// Run Git on `slot` with its own Git folder, whatever `.git` there says.
async fn slot_git(slot: &Path, args: &[&str]) -> Result<String> {
    let folder = git_folder(slot);
    let git_dir = format!("--git-dir={}", name(&folder)?);
    let work_tree = format!("--work-tree={}", name(slot)?);
    let mut all = vec!["--no-replace-objects", git_dir.as_str(), work_tree.as_str()];
    all.extend(args);
    git(slot, &all).await
}

/// A file of ours in a slot's Git folder. A slot made while Snout was called
/// AGK keeps the name it has there, so it isn't cloned and set up again.
pub(super) fn own_file(git_dir: &Path, name: &str) -> Result<PathBuf> {
    let before = git_dir.join(format!("agk-{name}"));
    Ok(if before.try_exists()? {
        before
    } else {
        git_dir.join(format!("snout-{name}"))
    })
}

/// Take away whatever is at `path`, without following a link.
pub(super) fn remove(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(found) if found.is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Bring a slot to the job's commit. Only ever clean a slot we made.
/// `kept` are the folders to leave as they are, from the slot's root.
pub(super) async fn checkout(
    repo: &Path,
    slot: &Path,
    job: &EvalJob,
    kept: &[String],
) -> Result<()> {
    let git_dir = git_folder(slot);
    let source = own_file(&git_dir, "source")?;
    if !source.try_exists()? {
        // A clone that was cut off. Its Git folder says it was ours.
        if git_dir.try_exists()? {
            remove(slot)?;
            remove(&git_dir)?;
        }
        let separate = format!("--separate-git-dir={}", name(&git_dir)?);
        git(
            repo,
            &[
                "clone",
                "--shared",
                "--no-checkout",
                &separate,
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
            && fs::read_to_string(&source)? == name(repo)?,
        "This isn't an eval slot for this repository"
    );
    // The last job may have left anything here.
    let link = slot.join(".git");
    remove(&link)?;
    fs::write(&link, format!("gitdir: {}\n", name(&git_dir)?))?;
    let mut clean = vec!["clean", "-ffdx"];
    let excludes: Vec<_> = kept.iter().map(|folder| format!("/{folder}/")).collect();
    for pattern in &excludes {
        clean.extend(["-e", pattern]);
    }
    slot_git(slot, &clean).await?;
    slot_git(
        slot,
        &[
            "checkout",
            "--force",
            "--detach",
            "--no-recurse-submodules",
            &job.commit,
            "--",
        ],
    )
    .await?;
    for folder in kept {
        let path = slot.join(folder);
        fs::create_dir_all(&path)?;
        ensure!(
            path.symlink_metadata()?.is_dir(),
            "A kept folder isn't a directory"
        );
    }
    Ok(())
}

/// The folders of `keep` that `commit` has files in. Keeping one would mix
/// one commit's files with another's.
pub(super) async fn tracked(repo: &Path, commit: &str, keep: &[String]) -> Result<Vec<String>> {
    if keep.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec![
        "--no-replace-objects",
        "ls-tree",
        "--full-tree",
        "--name-only",
        "-z",
        commit,
        "--",
    ];
    args.extend(keep.iter().map(String::as_str));
    let found = git(repo, &args).await?;
    Ok(found
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}
