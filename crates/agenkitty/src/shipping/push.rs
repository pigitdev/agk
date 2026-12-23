//! `ship` with `action: "push"`: the branch goes to the person's own remote
//! and a pull request opens, once they allowed exactly that.

use std::path::Path;

use agenkitty_core::recipes::PullRequest;
use agenkitty_core::ship::{ShipAction, ShipCommit, ShipReport};
use agenkitty_run::git::{self, git, git_remote};
use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use super::commit::base_branch;
use super::forge::Gh;
use crate::tools::session::redact_text;

/// Where a branch goes, as the person saw it when they allowed the push. A
/// later push to anywhere else asks again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Destination {
    pub url: String,
    /// Settings of this repository that have git run a program of its own.
    pub programs: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct PushAsked {
    pub title: String,
    pub body: String,
}

impl Destination {
    pub(crate) async fn read(workspace: &Path) -> Result<Self> {
        let url = git(workspace, &["remote", "get-url", "--push", "origin"])
            .await
            .context("There is no remote named `origin` to push to")?;
        // Exits with 1 when nothing matches.
        let programs = git(
            workspace,
            &[
                "config",
                "--local",
                "--includes",
                "--get-regexp",
                r"^(core\.(sshcommand|askpass|gitproxy)|credential\..*|remote\..*\.(receivepack|uploadpack|vcs|proxy)|gpg\..*program|filter\..*|http\..*|url\..*|merge\..*\.driver)$",
            ],
        )
        .await
        .unwrap_or_default();
        Ok(Self {
            url,
            programs: programs.lines().map(str::to_owned).collect(),
        })
    }

    /// The address without a password in it.
    pub(crate) fn shown(&self) -> String {
        match (self.url.split_once("://"), self.url.rsplit_once('@')) {
            (Some((scheme, _)), Some((_, place))) => format!("{scheme}://{place}"),
            _ => self.url.clone(),
        }
    }
}

/// What a push would take along.
#[derive(Clone, Debug)]
pub(crate) struct Outgoing {
    pub branch: String,
    pub base: Option<String>,
    pub head: String,
    /// The subjects of its commits the base doesn't have, newest first.
    pub commits: Vec<ShipCommit>,
    pub destination: Destination,
}

impl Outgoing {
    pub(crate) async fn read(workspace: &Path) -> Result<Self> {
        let branch = git::current_branch(workspace)
            .await?
            .context("The checkout has no branch to push")?;
        let base = base_branch(workspace).await?;
        if base.as_ref() == Some(&branch) {
            bail!(
                "`{branch}` is the base branch, and ship never pushes to it. Commit first: that makes a branch for the work"
            );
        }
        let commits = match &base {
            Some(base) => commits_since(workspace, base).await?,
            None => Vec::new(),
        };
        if base.is_some() && commits.is_empty() {
            bail!("`{branch}` has no commit the base branch doesn't have");
        }
        Ok(Self {
            head: git::head(workspace).await?,
            branch,
            base,
            commits,
            destination: Destination::read(workspace).await?,
        })
    }

    /// Names all of it, so that what goes out is what the person allowed.
    pub(crate) fn seal(&self) -> String {
        agk_primitives::sha256_hex(
            format!(
                "{}\0{}\0{}\0{}",
                self.branch,
                self.head,
                self.destination.url,
                self.destination.programs.join("\0")
            )
            .as_bytes(),
        )
    }
}

/// The commits of `HEAD` that `base` doesn't have, from the remote's copy of
/// it when there is one.
async fn commits_since(workspace: &Path, base: &str) -> Result<Vec<ShipCommit>> {
    let remote = format!("refs/remotes/origin/{base}");
    let known = git::git_status(workspace, &["rev-parse", "--verify", "--quiet", &remote]).await?;
    let from = if known {
        remote
    } else {
        format!("refs/heads/{base}")
    };
    let log = git(
        workspace,
        &["log", "--format=%H %s", &format!("{from}..HEAD")],
    )
    .await?;
    Ok(log
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(id, subject)| ShipCommit {
            id: id.to_owned(),
            subject: subject.to_owned(),
        })
        .collect())
}

pub(crate) async fn push(
    gh: &Gh,
    workspace: &Path,
    asked: PushAsked,
    pull_request: PullRequest,
    out: &Outgoing,
) -> Result<ShipReport> {
    let refs = format!("refs/heads/{0}:refs/heads/{0}", out.branch);
    git_remote(workspace, &["push", "--set-upstream", "origin", &refs])
        .await
        .context("Could not push the branch")?;
    let mut report = ShipReport {
        action: ShipAction::Push,
        branch: out.branch.clone(),
        base: out.base.clone(),
        new_branch: false,
        passed: true,
        checks: Vec::new(),
        commit: out.commits.first().cloned(),
        files: Vec::new(),
        left_out: Vec::new(),
        pull_request: None,
        already_open: false,
        note: None,
        title: asked.title,
        body: asked.body,
    };
    let Some(base) = &out.base else {
        report.note = Some(
            "Pushed. The repository has no base branch to open a pull request into".to_owned(),
        );
        return Ok(report);
    };
    if pull_request == PullRequest::None {
        return Ok(report);
    }
    let opened = async {
        if let Some(open) = gh.open_pull(workspace, &out.branch).await? {
            return Ok((open, true));
        }
        let made = gh
            .create_pull(
                workspace,
                &out.branch,
                base,
                &report.title,
                &report.body,
                pull_request == PullRequest::Draft,
            )
            .await?;
        anyhow::Ok((made, false))
    }
    .await;
    match opened {
        Ok((link, already)) => {
            report.pull_request = Some(link);
            report.already_open = already;
        }
        // The branch is out; what is missing is said.
        Err(error) => {
            report.note = Some(format!(
                "Pushed, with no pull request: {}",
                redact_text(&format!("{error:#}"))
            ));
        }
    }
    Ok(report)
}
