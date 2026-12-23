//! The Git behind [`GitWorktrees`](crate::GitWorktrees): a run's branch, a
//! worktree per task, the commits that take a task's work and a group's, and
//! a snapshot of a session's work. Snout pushes nothing, and never touches the
//! user's own working tree.
//!
//! The few commands Snout also needs outside a run, to find a repository and
//! clear up after a deleted plan, are public.

use std::io::{Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, Result, bail};

/// Files of Snout's own, never part of a plan's commits. A worktree gets a
/// copy of the project's settings here, which isn't the plan's work.
const OWN: &str = ":(top,exclude).agenkitty";

/// Run git in `dir` and return what it printed, trimmed.
///
/// Hooks are off: a worker could write a hook into its worktree, and Snout's
/// commit would run it outside the sandbox. Variables that would point git
/// at another repository are removed, and git never asks for a password.
pub async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&output(dir, args).await?)
        .trim()
        .to_owned())
}

async fn output(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = command(dir, args)
        .output()
        .await
        .context("Could not run git")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let said = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        bail!("git {} failed: {said}", args.join(" "));
    }
    Ok(output.stdout)
}

/// The commit a plan of the session's work branches from (RFC-123): `HEAD`
/// when the working tree holds nothing more, else a snapshot of it, `HEAD`
/// with every change on top, untracked files too. The snapshot is made in an
/// index of its own, so the person's working tree and index stay as they
/// are, and a ref keeps it. Returns the commit and whether it is a snapshot.
pub async fn work_base(workspace: &Path) -> Result<(String, bool)> {
    let (root, prefix) = locate(workspace).await?;
    let head = head(&root).await?;
    // Snout's own files, at the top and in the workspace.
    let own_here = format!(":(top,exclude){}", prefix.join(".agenkitty").display());
    let index = git(&root, &["rev-parse", "--git-path", "snout-snapshot-index"]).await?;
    let index = root.join(index);
    let in_index = |args: &[&str]| {
        let mut command = command(&root, args);
        command.env("GIT_INDEX_FILE", &index);
        command
    };
    let result = async {
        run(in_index(&["read-tree", &head])).await?;
        stage(in_index, &[":(top)", OWN, &own_here]).await?;
        let tree = run(in_index(&["write-tree"])).await?;
        if tree == git(&root, &["rev-parse", &format!("{head}^{{tree}}")]).await? {
            return Ok((head.clone(), false));
        }
        let snapshot = git(
            &root,
            &[
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-m",
                "The session's work when its goal became a plan",
            ],
        )
        .await?;
        git(
            &root,
            &[
                "update-ref",
                &format!("refs/snout/snapshots/{snapshot}"),
                &snapshot,
            ],
        )
        .await?;
        Ok((snapshot, true))
    }
    .await;
    if let Err(err) = std::fs::remove_file(&index)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = %err, "could not remove the snapshot's index");
    }
    result
}

/// The files in the worktree at `dir` as they stand, as a commit with no
/// parent: its tree, what git tracks and what it doesn't ignore, and no
/// history. Snout's own files and `leave_out`, folders from the worktree's
/// top, stay out. The worktree and its index stay as they are.
pub async fn snapshot(dir: &Path, leave_out: &[PathBuf]) -> Result<String> {
    // A copy of the worktree's own index knows which files are unchanged,
    // so only the others are read again.
    let index = dir.join(git(dir, &["rev-parse", "--git-path", "index"]).await?);
    let folder = index.parent().context("The worktree has no git folder")?;
    let copy = tempfile::Builder::new()
        .prefix("snout-index")
        .tempfile_in(folder)
        .context("Could not make an index to send the files from")?
        .into_temp_path();
    if index.is_file() {
        std::fs::copy(&index, &copy).context("Could not copy the worktree's index")?;
    } else {
        std::fs::remove_file(&copy)?;
    }
    let in_index = |args: &[&str]| {
        let mut command = command(dir, args);
        command.env("GIT_INDEX_FILE", &copy);
        command
    };
    let mut paths = vec![":(top)".to_owned(), OWN.to_owned()];
    paths.extend(
        leave_out
            .iter()
            .map(|path| format!(":(top,exclude,literal){}", path.display())),
    );
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    stage(in_index, &paths).await?;
    // Own files that are tracked are in the index already.
    let mut own = vec!["rm", "-r", "--cached", "--quiet", "--ignore-unmatch", "--"];
    let own_paths: Vec<String> = std::iter::once(":(top).agenkitty".to_owned())
        .chain(
            leave_out
                .iter()
                .map(|path| format!(":(top,literal){}", path.display())),
        )
        .collect();
    own.extend(own_paths.iter().map(String::as_str));
    run(in_index(&own)).await?;
    let tree = run(in_index(&["write-tree"])).await?;
    let mut commit = command(
        dir,
        &["commit-tree", &tree, "-m", "snout: files for a machine"],
    );
    // Who made the commit isn't the machine's business.
    for role in ["AUTHOR", "COMMITTER"] {
        commit.env(format!("GIT_{role}_NAME"), "snout");
        commit.env(format!("GIT_{role}_EMAIL"), "snout@localhost");
    }
    run(commit).await
}

/// Make the change from commit `from` to commit `to` in the worktree at
/// `dir`, but nothing in Snout's own files or `leave_out`. All of it applies
/// or none does. Its index stays as it is.
pub async fn apply_change(dir: &Path, from: &str, to: &str, leave_out: &[PathBuf]) -> Result<()> {
    let mut args = vec![
        "diff".to_owned(),
        "--binary".to_owned(),
        "--full-index".to_owned(),
        "--no-ext-diff".to_owned(),
        "--no-textconv".to_owned(),
        "--no-renames".to_owned(),
        "--no-color".to_owned(),
        "--src-prefix=a/".to_owned(),
        "--dst-prefix=b/".to_owned(),
        from.to_owned(),
        to.to_owned(),
        "--".to_owned(),
        ":(top)".to_owned(),
        OWN.to_owned(),
    ];
    args.extend(
        leave_out
            .iter()
            .map(|path| format!(":(top,exclude,literal){}", path.display())),
    );
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let change = output(dir, &args).await?;
    if change.is_empty() {
        return Ok(());
    }
    let mut patch = tempfile::NamedTempFile::new().context("Could not keep the change")?;
    std::io::Write::write_all(&mut patch, &change)?;
    // From the top: `git apply` in a folder leaves out what is outside it.
    let top = git(dir, &["rev-parse", "--show-toplevel"]).await?;
    git(
        Path::new(&top),
        &[
            "apply",
            "--whitespace=nowarn",
            &patch.path().to_string_lossy(),
        ],
    )
    .await?;
    Ok(())
}

/// Run git in `dir` for a command that reaches a remote, with the person's
/// own login. Nothing asks for a password on their terminal: a login that
/// needs one fails.
pub async fn git_remote(dir: &Path, args: &[&str]) -> Result<String> {
    let mut with_limits = vec!["-c", "protocol.ext.allow=never"];
    with_limits.extend(args);
    let mut command = command(dir, &with_limits);
    command
        .env("SSH_ASKPASS", "false")
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env("GIT_ASKPASS", "false")
        // Its messages are read, so they stay in English.
        .env("LC_ALL", "C");
    run(command).await
}

/// Run git in `dir` with `ssh`, a shell command, as the way to a remote.
pub async fn git_over_ssh(
    dir: &Path,
    ssh: &str,
    env: &[(String, std::ffi::OsString)],
    args: &[&str],
) -> Result<String> {
    // A newer protocol has git ask ssh to send an environment variable.
    let mut with_protocol = vec!["-c", "protocol.version=0"];
    with_protocol.extend(args);
    let mut command = command(dir, &with_protocol);
    command
        .envs(env.iter().map(|(key, value)| (key, value)))
        .env("GIT_SSH_COMMAND", ssh)
        .env("GIT_SSH_VARIANT", "ssh");
    run(command).await
}

/// Run a git command made by [`command`] and return what it printed.
async fn run(mut command: tokio::process::Command) -> Result<String> {
    let output = command.output().await.context("Could not run git")?;
    if !output.status.success() {
        bail!(
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Whether git in `dir` succeeds, for commands that answer by their status.
pub async fn git_status(dir: &Path, args: &[&str]) -> Result<bool> {
    Ok(command(dir, args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .context("Could not run git")?
        .success())
}

fn command(dir: &Path, args: &[&str]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("git");
    command
        .current_dir(dir)
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_NAMESPACE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

/// Where `workspace` sits in its repository: the repository's root and the
/// workspace's path inside it, empty at the root.
pub async fn locate(workspace: &Path) -> Result<(PathBuf, PathBuf)> {
    let root = git(workspace, &["rev-parse", "--show-toplevel"])
        .await
        .context("A plan runs in a git repository, and this workspace isn't in one")?;
    let prefix = git(workspace, &["rev-parse", "--show-prefix"]).await?;
    Ok((PathBuf::from(root), PathBuf::from(prefix)))
}

/// The files of `workspace` that differ from the last commit, new ones
/// included, from the workspace's own folder. Snout's own files don't count.
pub async fn uncommitted(workspace: &Path) -> Result<Vec<String>> {
    let mut files = uncommitted_with_own(workspace).await?;
    files.retain(|file| !Path::new(file).starts_with(".agenkitty"));
    Ok(files)
}

/// [`uncommitted`], with Snout's own files.
pub async fn uncommitted_with_own(workspace: &Path) -> Result<Vec<String>> {
    let (_, prefix) = locate(workspace).await?;
    let status = output(
        workspace,
        &[
            "--no-optional-locks",
            // The repository's settings can name a program here.
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v1",
            "--no-renames",
            "-z",
            "--untracked-files=all",
            "--",
            ".",
        ],
    )
    .await?;
    let mut files = Vec::new();
    for entry in status.split(|byte| *byte == 0) {
        let Some(path) = entry.get(3..) else {
            continue;
        };
        let path = std::str::from_utf8(path).context("A changed path isn't UTF-8")?;
        if let Ok(path) = Path::new(path).strip_prefix(&prefix)
            && !path.as_os_str().is_empty()
        {
            files.push(path.to_string_lossy().into_owned());
        }
    }
    Ok(files)
}

/// The commit `HEAD` names.
pub async fn head(dir: &Path) -> Result<String> {
    git(dir, &["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .context("The repository has no commit to start the plan from")
}

pub async fn branch_exists(dir: &Path, branch: &str) -> Result<bool> {
    git_status(
        dir,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .await
}

/// Make `branch` at `start`. A branch already there is an error: it may hold
/// work that isn't Snout's.
pub(crate) async fn create_branch(dir: &Path, branch: &str, start: &str) -> Result<()> {
    if branch_exists(dir, branch).await? {
        bail!("The branch {branch} already exists; delete or rename it to start this plan");
    }
    git(dir, &["branch", "--no-track", branch, start]).await?;
    Ok(())
}

/// A worktree at `path` on `branch`, made from `start` when the branch is
/// new. One already there is kept, with whatever work it holds.
pub(crate) async fn worktree(repo: &Path, path: &Path, branch: &str, start: &str) -> Result<()> {
    if path.join(".git").exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not create {}", parent.display()))?;
    }
    // A folder left from a worktree git forgot.
    let _ = git(repo, &["worktree", "prune"]).await;
    let target = path.to_string_lossy();
    if branch_exists(repo, branch).await? {
        git(repo, &["worktree", "add", &target, branch]).await?;
    } else {
        git(repo, &["worktree", "add", "-b", branch, &target, start]).await?;
    }
    Ok(())
}

/// Take away a worktree, and its branch when given, once its work is kept
/// elsewhere.
pub async fn remove_worktree(repo: &Path, path: &Path, branch: Option<&str>) -> Result<()> {
    if path.exists() {
        git(
            repo,
            &["worktree", "remove", "--force", &path.to_string_lossy()],
        )
        .await?;
    }
    if let Some(branch) = branch
        && branch_exists(repo, branch).await?
    {
        git(repo, &["branch", "-D", branch]).await?;
    }
    Ok(())
}

/// Keep a task's first try on `saved`, and take away its worktree, so the
/// task starts again from the plan's branch.
pub(crate) async fn set_aside(repo: &Path, path: &Path, branch: &str, saved: &str) -> Result<()> {
    if path.exists() {
        git(
            repo,
            &["worktree", "remove", "--force", &path.to_string_lossy()],
        )
        .await?;
    }
    rename_branch(repo, branch, saved).await
}

/// Move `branch` to `saved`, when it is there. A branch already named
/// `saved` is an error, and `branch` stays.
pub(crate) async fn rename_branch(repo: &Path, branch: &str, saved: &str) -> Result<()> {
    if branch_exists(repo, branch).await? {
        if branch_exists(repo, saved).await? {
            bail!("The branch {saved} already exists, so {branch} stays as it is");
        }
        git(repo, &["branch", "-m", branch, saved]).await?;
    }
    Ok(())
}

/// Delete `branch`, when it is there.
pub(crate) async fn delete_branch(repo: &Path, branch: &str) -> Result<()> {
    if branch_exists(repo, branch).await? {
        git(repo, &["branch", "-D", branch]).await?;
    }
    Ok(())
}

/// The branch the worktree at `dir` has out, or `None` when its `HEAD` is
/// detached.
pub async fn current_branch(dir: &Path) -> Result<Option<String>> {
    let mut command = command(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    command.stderr(Stdio::null());
    let output = command.output().await.context("Could not run git")?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
}

/// The worktree of `repo` that has `branch` out, when one does: the
/// repository's own folder included.
pub async fn checked_out_at(repo: &Path, branch: &str) -> Result<Option<PathBuf>> {
    let list = git(repo, &["worktree", "list", "--porcelain"]).await?;
    let wanted = format!("branch refs/heads/{branch}");
    let mut tree = None;
    for line in list.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            tree = Some(PathBuf::from(path));
        } else if line == wanted {
            return Ok(tree);
        }
    }
    Ok(None)
}

/// Free the agent's worktree at `dir` from its try: its `HEAD` detached at
/// `at`, its tracked files as there and its untracked ones gone, ignored
/// ones kept.
pub async fn free_worktree(dir: &Path, at: &str) -> Result<()> {
    git(dir, &["checkout", "--quiet", "--force", "--detach", at]).await?;
    git(dir, &["clean", "--quiet", "--force", "-d"]).await?;
    Ok(())
}

/// Commit everything changed in the worktree at `dir` but Snout's own files.
/// Returns the commit, or `None` when nothing changed.
pub async fn commit_all(dir: &Path, message: &str) -> Result<Option<String>> {
    stage(|args: &[&str]| command(dir, args), &[".", OWN]).await?;
    commit_staged(dir, message).await
}

/// Stage every change in `paths`, new files too, with commands from `git`.
///
/// The files are listed first: `git add` with a pathspec that leaves out a
/// folder git ignores, as many repositories ignore Snout's, fails.
async fn stage(git: impl Fn(&[&str]) -> tokio::process::Command, paths: &[&str]) -> Result<()> {
    let mut list = vec![
        "ls-files",
        "-z",
        "--modified",
        "--deleted",
        "--others",
        "--exclude-standard",
        "--",
    ];
    list.extend(paths);
    let listed = git(&list).output().await.context("Could not run git")?;
    if !listed.status.success() {
        bail!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&listed.stderr).trim()
        );
    }
    if listed.stdout.is_empty() {
        return Ok(());
    }
    let mut names = tempfile::tempfile().context("Could not make a list of files")?;
    names.write_all(&listed.stdout)?;
    names.rewind()?;
    let mut add = git(&[
        "--literal-pathspecs",
        "add",
        "--all",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ]);
    add.stdin(Stdio::from(names));
    run(add).await.map(drop)
}

async fn commit_staged(dir: &Path, message: &str) -> Result<Option<String>> {
    if git_status(dir, &["diff", "--cached", "--quiet"]).await? {
        return Ok(None);
    }
    git(dir, &["commit", "--quiet", "--no-verify", "-m", message]).await?;
    Ok(Some(head(dir).await?))
}

/// What taking a group came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Taken {
    /// The commit that holds the group's work, or `None` when it changed
    /// nothing.
    Committed(Option<String>),
    /// A task's work doesn't apply on top of the others'. Nothing changed.
    Conflict { task: u32, files: Vec<String> },
}

/// The commits on `task_branch` that `plan_branch` doesn't have, oldest
/// first: the task's work, however many commits it took.
pub(crate) async fn task_commits(
    dir: &Path,
    plan_branch: &str,
    task_branch: &str,
) -> Result<Vec<String>> {
    if !branch_exists(dir, task_branch).await? {
        return Ok(Vec::new());
    }
    let range = format!("{plan_branch}..{task_branch}");
    Ok(git(dir, &["rev-list", "--reverse", &range])
        .await?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// Put each task's commits on the plan's worktree at `dir`, in order, and
/// commit them as one.
pub(crate) async fn take_group(
    dir: &Path,
    work: &[(u32, Vec<String>)],
    message: &str,
) -> Result<Taken> {
    for (task, commits) in work {
        let mut applied = true;
        for commit in commits {
            if !git_status(dir, &["cherry-pick", "--no-commit", commit]).await? {
                applied = false;
                break;
            }
        }
        if applied {
            continue;
        }
        let files = git(dir, &["diff", "--name-only", "--diff-filter=U"])
            .await
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        let _ = git_status(dir, &["cherry-pick", "--quit"]).await;
        git(dir, &["reset", "--quiet", "--hard", "HEAD"]).await?;
        return Ok(Taken::Conflict { task: *task, files });
    }
    Ok(Taken::Committed(commit_staged(dir, message).await?))
}

/// Nul separators keep spaces and newlines in a file name.
async fn paths(dir: &Path, args: &[&str]) -> Result<Vec<PathBuf>> {
    let text = String::from_utf8(output(dir, args).await?).context("A changed path isn't UTF-8")?;
    Ok(text.split_terminator('\0').map(PathBuf::from).collect())
}

pub(crate) async fn landed(dir: &Path, commit: &str) -> Result<Vec<PathBuf>> {
    paths(
        dir,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &format!("{commit}^"),
            commit,
            "--",
        ],
    )
    .await
}

pub(crate) async fn changed(dir: &Path, line: &str) -> Result<Vec<PathBuf>> {
    // The last completion may already have committed part of the try.
    let base = git(dir, &["merge-base", &format!("refs/heads/{line}"), "HEAD"]).await?;
    let mut changed = paths(
        dir,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &base,
            "--",
            ".",
            OWN,
        ],
    )
    .await?;
    let status = output(
        dir,
        &[
            "status",
            "--porcelain=v1",
            "--no-renames",
            "-z",
            "--untracked-files=all",
            "--",
            ".",
            OWN,
        ],
    )
    .await?;
    for file in status.split(|b| *b == 0) {
        if let Some(name) = file.strip_prefix(b"?? ") {
            changed.push(PathBuf::from(std::str::from_utf8(name)?));
        }
    }
    changed.sort();
    changed.dedup();
    Ok(changed)
}

pub(crate) async fn show(dir: &Path, commit: &str, path: &Path) -> Result<String> {
    anyhow::ensure!(
        matches!(commit.len(), 40 | 64) && commit.bytes().all(|c| c.is_ascii_hexdigit()),
        "Expected a commit id"
    );
    anyhow::ensure!(
        landed(dir, commit)
            .await?
            .iter()
            .any(|file| file.as_os_str() == path.as_os_str()),
        "No change at that path"
    );
    let path = path.to_str().context("A changed path isn't UTF-8")?;
    let bytes = output(
        dir,
        &[
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            &format!("{commit}^"),
            commit,
            "--",
            path,
        ],
    )
    .await?;
    anyhow::ensure!(!bytes.is_empty(), "No change at that path");
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
