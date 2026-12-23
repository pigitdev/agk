//! `ship` with `action: "commit"`: the checks, a branch when the work is on
//! the base branch, and a commit of the files the work changed.

use std::path::{Path, PathBuf};

use agenkitty_core::recipes::{Chosen, ChosenScope, RECIPES_FILE};
use agenkitty_core::ship::{LeftOut, ShipAction, ShipCommit, ShipReport};
use agenkitty_run::Checker;
use agenkitty_run::git::{self, git};
use anyhow::{Context as _, Result, bail};

use super::keys::{holds_key, is_key_file};
use crate::recipes::Place;

/// Snout's own files that are the project's, not one person's.
const PROJECT_FILES: [&str; 3] = [
    RECIPES_FILE,
    ".agenkitty/config.toml",
    ".agenkitty/instructions.md",
];

#[derive(Clone, Debug)]
pub(crate) struct CommitAsked {
    pub title: String,
    pub body: String,
    /// The branch to make when the work is on the base branch.
    pub branch: Option<String>,
    /// The files and folders the work changed, from the workspace.
    pub files: Vec<String>,
}

pub(crate) async fn commit(
    checker: &dyn Checker,
    workspace: &Path,
    asked: CommitAsked,
    before: Vec<String>,
) -> Result<ShipReport> {
    let title = asked.title.trim();
    if title.is_empty() || title.contains('\n') {
        bail!("A commit needs a title of one line");
    }
    let base = base_branch(workspace).await?;
    let now = git::current_branch(workspace).await?;
    let new_branch = match &now {
        Some(branch) if Some(branch) != base.as_ref() => None,
        // The base branch, or no branch at all.
        _ => Some(new_branch(workspace, asked.branch.as_deref()).await?),
    };
    let (files, left_out) = choose_files(workspace, &asked.files).await?;

    let checks = checks(checker, Place::here(workspace), before).await?;
    let branch = new_branch
        .clone()
        .or(now)
        .context("The checkout has no branch")?;
    let mut report = ShipReport {
        action: ShipAction::Commit,
        branch,
        base,
        new_branch: false,
        passed: checks
            .iter()
            .all(|run| run.outcome == agenkitty_core::recipes::TestOutcome::Passed),
        checks,
        commit: None,
        files,
        left_out,
        pull_request: None,
        already_open: false,
        note: None,
        title: title.to_owned(),
        body: asked.body.trim().to_owned(),
    };
    if !report.passed {
        report.note = Some("A check failed, so nothing was committed".to_owned());
        return Ok(report);
    }
    if let Some(branch) = &new_branch {
        // The changes come along, and the base branch stays as it was.
        git(workspace, &["switch", "--quiet", "--create", branch]).await?;
        report.new_branch = true;
    }
    let mut message = report.title.clone();
    if !report.body.is_empty() {
        message.push_str("\n\n");
        message.push_str(&report.body);
    }
    // Paths as they are, never patterns.
    let mut add = vec!["--literal-pathspecs", "add", "--"];
    add.extend(report.files.iter().map(String::as_str));
    git(workspace, &add).await?;
    // `--only` leaves out whatever else the person has staged.
    let mut commit = vec![
        "--literal-pathspecs",
        "commit",
        "--quiet",
        "--no-verify",
        "-m",
        &message,
        "--only",
        "--",
    ];
    commit.extend(report.files.iter().map(String::as_str));
    git(workspace, &commit).await?;
    report.commit = Some(ShipCommit {
        id: git::head(workspace).await?,
        subject: report.title.clone(),
    });
    Ok(report)
}

/// Run `[ship] before`, one after another.
pub(super) async fn checks(
    checker: &dyn Checker,
    place: Place<'_>,
    before: Vec<String>,
) -> Result<Vec<agenkitty_core::recipes::TestRun>> {
    let chosen = Chosen {
        scopes: vec![ChosenScope {
            name: "before".to_owned(),
            dir: None,
            run: before,
        }],
    };
    Ok(
        crate::recipes::run(checker, place, "before".to_owned(), &chosen)
            .await?
            .runs,
    )
}

/// The branch work goes to: the remote's own, or `main` or `master` here.
pub(super) async fn base_branch(workspace: &Path) -> Result<Option<String>> {
    if let Ok(head) = git(
        workspace,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .await
        && let Some(branch) = head.strip_prefix("origin/")
    {
        return Ok(Some(branch.to_owned()));
    }
    for branch in ["main", "master"] {
        if git::branch_exists(workspace, branch).await? {
            return Ok(Some(branch.to_owned()));
        }
    }
    Ok(None)
}

async fn new_branch(workspace: &Path, name: Option<&str>) -> Result<String> {
    let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
        bail!(
            "The work is on the base branch. Give `branch` a short name for it, such as fix/retry-jitter"
        );
    };
    if name.starts_with('-')
        || !git::git_status(workspace, &["check-ref-format", "--branch", name]).await?
    {
        bail!("`{name}` can't be a branch's name");
    }
    if git::branch_exists(workspace, name).await? {
        bail!("There is a branch `{name}` already. Give `branch` another name");
    }
    Ok(name.to_owned())
}

/// The changed files `asked` names, and every other changed file with why it
/// stays out.
async fn choose_files(workspace: &Path, asked: &[String]) -> Result<(Vec<String>, Vec<LeftOut>)> {
    let mut changed = git::uncommitted_with_own(workspace).await?;
    changed
        .retain(|file| !file.starts_with(".agenkitty/") || PROJECT_FILES.contains(&file.as_str()));
    if changed.is_empty() {
        bail!("Nothing here has uncommitted changes");
    }
    let asked: Vec<PathBuf> = asked
        .iter()
        .map(|path| {
            let path = Path::new(path.trim());
            path.strip_prefix(workspace)
                .unwrap_or(path)
                .components()
                .filter(|part| !matches!(part, std::path::Component::CurDir))
                .collect()
        })
        .collect();
    let mut unknown: Vec<_> = asked
        .iter()
        .filter(|path| !changed.iter().any(|file| Path::new(file).starts_with(path)))
        .map(|path| format!("`{}`", path.display()))
        .collect();
    if !unknown.is_empty() {
        unknown.sort();
        bail!(
            "These have no uncommitted changes: {}. Changed: {}",
            unknown.join(", "),
            changed.join(", ")
        );
    }
    let mut files = Vec::new();
    let mut left_out = Vec::new();
    for file in changed {
        let why = if !asked.iter().any(|path| Path::new(&file).starts_with(path)) {
            "not part of this work"
        } else if is_key_file(Path::new(&file)) || holds_key(&added(workspace, &file).await?) {
            "looks like a key"
        } else {
            files.push(file);
            continue;
        };
        left_out.push(LeftOut {
            path: file,
            why: why.to_owned(),
        });
    }
    if files.is_empty() {
        bail!(
            "There is nothing left to commit: {}",
            left_out
                .iter()
                .map(|file| format!("{} ({})", file.path, file.why))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok((files, left_out))
}

/// The lines `file` has that its last commit doesn't.
async fn added(workspace: &Path, file: &str) -> Result<String> {
    let tracked = git::git_status(
        workspace,
        &[
            "--literal-pathspecs",
            "ls-files",
            "--error-unmatch",
            "--",
            file,
        ],
    )
    .await?;
    if !tracked {
        return Ok(match std::fs::read(workspace.join(file)) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => String::new(),
        });
    }
    let diff = git(
        workspace,
        &[
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "HEAD",
            "--",
            file,
        ],
    )
    .await?;
    Ok(diff
        .lines()
        .filter(|line| line.starts_with('+'))
        .collect::<Vec<_>>()
        .join("\n"))
}
