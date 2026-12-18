//! The default answer to [`Workspaces`]: a Git branch for a run's line, a
//! worktree for the line and one for each task, and commits that keep and
//! land the work. It is the Git a plan run always did, behind the trait.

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

    /// The worktree that is the line's own folder.
    fn line_tree(line: &Line) -> PathBuf {
        line.folder.join("plan")
    }

    /// The line's worktree, made when missing, for Git to work in.
    async fn made_line_tree(line: &Line) -> Result<PathBuf> {
        let tree = Self::line_tree(line);
        if !tree.join(".git").exists() {
            let (repo, _) = git::locate(&line.workspace).await?;
            git::worktree(&repo, &tree, &line.name, &line.base).await?;
        }
        Ok(tree)
    }

    fn try_tree(line: &Line, attempt: Attempt) -> PathBuf {
        line.folder.join(format!("t{}", attempt.task))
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
                .context("agk has no folder for plan worktrees; set AGK_DATA_DIR")?;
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
            let folder = root.join(repo_key(&repo)).join(&start.key);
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

    fn checkout<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(async move {
            let (repo, prefix) = git::locate(&line.workspace).await?;
            let tree = Self::line_tree(line);
            git::worktree(&repo, &tree, &line.name, &line.base).await?;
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
            git::remove_worktree(&repo, &Self::line_tree(line), None).await
        })
    }

    fn open<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(async move {
            let (repo, prefix) = git::locate(&line.workspace).await?;
            let tree = Self::try_tree(line, attempt);
            git::worktree(&repo, &tree, &Self::try_branch(line, attempt), &line.name).await?;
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
            Ok(root.is_dir().then_some(Workspace { root, folder: tree }))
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
                Taken::Committed(commit) => Landed::Taken(commit),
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

    fn aside_name(&self, line: &Line, attempt: Attempt) -> String {
        format!("{}.try{}", Self::try_branch(line, attempt), attempt.number)
    }

    fn set_aside<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let (repo, _) = git::locate(&line.workspace).await?;
            git::set_aside(
                &repo,
                &Self::try_tree(line, attempt),
                &Self::try_branch(line, attempt),
                &self.aside_name(line, attempt),
            )
            .await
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
            let branch = Self::try_branch(line, attempt);
            let branch = (keep == Keep::Nothing).then_some(branch.as_str());
            git::remove_worktree(&repo, &Self::try_tree(line, attempt), branch).await
        })
    }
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
