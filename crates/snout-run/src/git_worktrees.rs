//! The default answer to [`Workspaces`]: a Git branch for a run's line, a
//! worktree for the line and one for each task or agent, and commits that
//! keep and land the work. It is the Git a plan run always did, behind the
//! trait.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use futures::future::BoxFuture;

use crate::git::{self, Taken};
use crate::workspaces::{
    Attempt, Completed, History, Keep, Landed, Line, LineStart, Workspace, Workspaces,
};

/// A run's line as a branch, each folder a worktree of the person's own
/// repository, made under one folder outside every repository.
pub struct GitWorktrees {
    /// Where new runs make their folders. A run that carries on keeps the
    /// folder its line names.
    root: Option<PathBuf>,
}

impl GitWorktrees {
    /// Runs make their worktrees under `root`, outside the repository:
    /// `None` when there is no such folder, and then no run can begin.
    #[must_use]
    pub fn new(root: Option<PathBuf>) -> Self {
        Self { root }
    }

    /// Where the line named `key` of `repo` has its folder, under `root`.
    #[must_use]
    pub fn folder(root: &Path, repo: &Path, key: &str) -> PathBuf {
        root.join(repo_key(repo)).join(key)
    }

    /// The worktree that is the line's own folder.
    fn line_tree(line: &Line) -> PathBuf {
        line.folder.join("plan")
    }

    /// The line's worktree, made when missing, for Git to work in. Refused
    /// while the person has the line's branch out in a folder of their own.
    async fn made_line_tree(line: &Line) -> Result<PathBuf> {
        let tree = Self::line_tree(line);
        if !tree.join(".git").exists() {
            let (repo, _) = git::locate(&line.workspace).await?;
            refuse_if_out(&repo, &line.name).await?;
            git::worktree(&repo, &tree, &line.name, &line.base).await?;
        }
        Ok(tree)
    }

    /// A try's folder: its agent's, or its task's own.
    fn try_tree(line: &Line, attempt: Attempt) -> PathBuf {
        match attempt.agent {
            Some(agent) => line.folder.join(format!("a{agent}")),
            None => line.folder.join(format!("t{}", attempt.task)),
        }
    }

    /// The branch a task's tries work on. A try set aside takes its work to
    /// a name of its own, so the next try starts the branch again.
    fn try_branch(line: &Line, attempt: Attempt) -> String {
        format!("{}.t{}", line.name, attempt.task)
    }
}

impl Workspaces for GitWorktrees {
    fn begin<'a>(&'a self, start: &'a LineStart) -> BoxFuture<'a, Result<Line>> {
        Box::pin(async move {
            let root = self
                .root
                .clone()
                .context("Snout has no folder for plan worktrees; set SNOUT_DATA_DIR")?;
            let (repo, _) = git::locate(&start.workspace).await?;
            let base = match &start.base {
                Some(base) => git::git(
                    &repo,
                    &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
                )
                .await
                .with_context(|| {
                    format!("The plan starts from {base}, which isn't a commit here")
                })?,
                None => git::head(&start.workspace).await?,
            };
            let folder = Self::folder(&root, &repo, &start.key);
            if folder.exists() {
                bail!(
                    "{} is left from an earlier run of this plan; remove it to start again",
                    folder.display()
                );
            }
            git::create_branch(&repo, &start.name, &base).await?;
            std::fs::create_dir_all(&folder)
                .with_context(|| format!("Could not create {}", folder.display()))?;
            Ok(Line {
                workspace: start.workspace.clone(),
                name: start.name.clone(),
                base,
                folder,
                log: start.log.clone(),
            })
        })
    }

    fn adopt<'a>(&'a self, start: &'a LineStart) -> BoxFuture<'a, Result<Line>> {
        Box::pin(async move {
            let root = self
                .root
                .clone()
                .context("Snout has no folder for run worktrees; set SNOUT_DATA_DIR")?;
            let (repo, _) = git::locate(&start.workspace).await?;
            if !git::branch_exists(&repo, &start.name).await? {
                bail!(
                    "The branch {} doesn't exist, so there is nothing to adopt",
                    start.name
                );
            }
            refuse_if_out(&repo, &start.name).await?;
            let base = git::git(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/heads/{}^{{commit}}", start.name),
                ],
            )
            .await?;
            let folder = Self::folder(&root, &repo, &start.key);
            if folder.exists() {
                bail!(
                    "{} is left from an earlier run on {}; remove it to start again",
                    folder.display(),
                    start.name
                );
            }
            std::fs::create_dir_all(&folder)
                .with_context(|| format!("Could not create {}", folder.display()))?;
            Ok(Line {
                workspace: start.workspace.clone(),
                name: start.name.clone(),
                base,
                folder,
                log: start.log.clone(),
            })
        })
    }

    fn checkout<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(async move {
            let (_, prefix) = git::locate(&line.workspace).await?;
            let tree = Self::made_line_tree(line).await?;
            let tree = tree
                .canonicalize()
                .with_context(|| format!("Could not find {}", tree.display()))?;
            Ok(Workspace {
                root: tree.join(prefix),
                folder: tree,
            })
        })
    }

    fn history<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<History>> {
        Box::pin(async move {
            let tree = Self::made_line_tree(line).await?;
            let range = format!("{}..HEAD", line.base);
            // Each part is told when Git can tell it.
            let changes = git::git(&tree, &["log", "--oneline", "--no-decorate", &range])
                .await
                .unwrap_or_default();
            let changed = git::git(&tree, &["diff", "--stat", &line.base, "HEAD"])
                .await
                .unwrap_or_default();
            Ok(History { changes, changed })
        })
    }

    fn keep_fix<'a>(
        &'a self,
        line: &'a Line,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move { git::commit_all(&Self::made_line_tree(line).await?, message).await })
    }

    fn end<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let (repo, _) = git::locate(&line.workspace).await?;
            git::remove_worktree(&repo, &Self::line_tree(line), None).await?;
            for folder in agent_trees(line)? {
                git::remove_worktree(&repo, &folder, None).await?;
            }
            Ok(())
        })
    }

    fn open<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(async move {
            let (repo, prefix) = git::locate(&line.workspace).await?;
            let tree = Self::try_tree(line, attempt);
            let branch = Self::try_branch(line, attempt);
            if attempt.agent.is_some() && tree.join(".git").exists() {
                // The agent's folder, freed by its last try: it takes this
                // try's branch, or carries on with it.
                if git::current_branch(&tree).await?.as_deref() != Some(branch.as_str()) {
                    if git::branch_exists(&repo, &branch).await? {
                        git::git(&tree, &["switch", "--quiet", &branch]).await?;
                    } else {
                        git::git(
                            &tree,
                            &["switch", "--quiet", "--no-track", "-c", &branch, &line.name],
                        )
                        .await?;
                    }
                }
            } else {
                git::worktree(&repo, &tree, &branch, &line.name).await?;
            }
            Ok(Workspace {
                root: tree.join(prefix),
                folder: tree,
            })
        })
    }

    fn find<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<Workspace>>> {
        Box::pin(async move {
            let (_, prefix) = git::locate(&line.workspace).await?;
            let tree = Self::try_tree(line, attempt);
            let root = tree.join(prefix);
            if !root.is_dir() {
                return Ok(None);
            }
            // An agent's folder is the try's only while it has the try's
            // branch out.
            if attempt.agent.is_some()
                && git::current_branch(&tree).await? != Some(Self::try_branch(line, attempt))
            {
                return Ok(None);
            }
            Ok(Some(Workspace { root, folder: tree }))
        })
    }

    fn complete<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Completed>> {
        Box::pin(async move {
            let commit = git::commit_all(&Self::try_tree(line, attempt), message).await?;
            Ok(Completed::Ready(commit))
        })
    }

    fn land<'a>(
        &'a self,
        line: &'a Line,
        attempts: &'a [Attempt],
        message: &'a str,
    ) -> BoxFuture<'a, Result<Landed>> {
        Box::pin(async move {
            let tree = Self::made_line_tree(line).await?;
            let mut work = Vec::new();
            for attempt in attempts {
                let branch = Self::try_branch(line, *attempt);
                work.push((
                    attempt.task,
                    git::task_commits(&tree, &line.name, &branch).await?,
                ));
            }
            Ok(match git::take_group(&tree, &work, message).await? {
                Taken::Committed(commit) => {
                    let files = match &commit {
                        Some(id) => git::landed(&tree, id).await?,
                        None => Vec::new(),
                    };
                    Landed::Taken { commit, files }
                }
                Taken::Conflict { task, files } => {
                    let attempt = attempts
                        .iter()
                        .copied()
                        .find(|attempt| attempt.task == task)
                        .context("Git named a task that wasn't landing")?;
                    Landed::Conflict { attempt, files }
                }
            })
        })
    }

    fn changed<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Vec<PathBuf>>> {
        Box::pin(async move { git::changed(&Self::try_tree(line, attempt), &line.name).await })
    }

    fn show<'a>(
        &'a self,
        line: &'a Line,
        commit: &'a str,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let (repo, _) = git::locate(&line.workspace).await?;
            git::show(&repo, commit, path).await
        })
    }

    fn aside_name(&self, line: &Line, attempt: Attempt) -> String {
        format!("{}.try{}", Self::try_branch(line, attempt), attempt.number)
    }

    fn set_aside<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let (repo, _) = git::locate(&line.workspace).await?;
            let tree = Self::try_tree(line, attempt);
            let branch = Self::try_branch(line, attempt);
            let saved = self.aside_name(line, attempt);
            if attempt.agent.is_some() {
                if tree.join(".git").exists() {
                    git::free_worktree(&tree, &line.name).await?;
                }
                return git::rename_branch(&repo, &branch, &saved).await;
            }
            git::set_aside(&repo, &tree, &branch, &saved).await
        })
    }

    fn close<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        keep: Keep,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let (repo, _) = git::locate(&line.workspace).await?;
            let tree = Self::try_tree(line, attempt);
            let branch = Self::try_branch(line, attempt);
            if attempt.agent.is_some() {
                // The folder is the agent's and stays, freed from the try.
                if git::current_branch(&tree).await.ok().flatten() == Some(branch.clone()) {
                    git::free_worktree(&tree, &line.name).await?;
                }
                if keep == Keep::Nothing {
                    git::delete_branch(&repo, &branch).await?;
                }
                return Ok(());
            }
            let branch = (keep == Keep::Nothing).then_some(branch.as_str());
            git::remove_worktree(&repo, &tree, branch).await
        })
    }
}

/// Refuse while some worktree of `repo` has `branch` out: Git lets a branch
/// be out in one folder only, and the run never moves a branch under the
/// person's own checkout.
async fn refuse_if_out(repo: &Path, branch: &str) -> Result<()> {
    if let Some(folder) = git::checked_out_at(repo, branch).await? {
        bail!(
            "The branch {branch} is checked out in {}; the run lands in a folder of its own, so switch that folder to another branch first",
            folder.display()
        );
    }
    Ok(())
}

/// The agents' worktrees under the line's folder.
fn agent_trees(line: &Line) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(&line.folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("Could not read {}", line.folder.display()));
        }
    };
    let mut trees = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(number) = name.strip_prefix('a')
            && !number.is_empty()
            && number.bytes().all(|byte| byte.is_ascii_digit())
        {
            trees.push(entry.path());
        }
    }
    Ok(trees)
}

/// A folder name for a repository's worktrees: its own name, and a hash of
/// where it is so two checkouts of one name don't share.
fn repo_key(repo: &Path) -> String {
    let name = repo
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("repo");
    // FNV-1a: stable across builds, unlike the standard hasher.
    let hash = repo
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("{name}-{:08x}", hash as u32)
}
