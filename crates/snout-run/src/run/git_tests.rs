//! The run on a temporary Git repository: a thread's branch adopted, work
//! landed on top of its history, a commit made on it meanwhile, and a run
//! cut off at each step that carries on and lands once.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Either};
use snout::server::{ToolCall, ToolDecision, ToolEnded};

use super::tests::{Checks, Driver, Heard, Script, Scripted, agent, landed, lock, task, until};
use super::{Limits, RunHandle, RunHost, RunStart, Status, start};
use crate::GitWorktrees;
use crate::harness::AgentHarness;
use crate::workspaces::{
    Attempt, Completed, History, HostRecord, Keep, Landed, Line, LineStart, Workspace, Workspaces,
};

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

/// A repository on `main` whose thread branch `thread/one` has a commit of
/// its own, and a folder for the run's worktrees and log.
struct Repo {
    _dir: tempfile::TempDir,
    workspace: PathBuf,
    folders: PathBuf,
    log: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("a folder");
        let root = dir.path().canonicalize().expect("a path");
        let workspace = root.join("repo");
        std::fs::create_dir_all(&workspace).expect("a checkout");
        let run = |args: &[&str]| git(&workspace, args).expect("git");
        run(&["init", "--quiet", "--initial-branch", "main"]);
        for (key, value) in [
            ("user.name", "Run Test"),
            ("user.email", "run@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            run(&["config", key, value]);
        }
        std::fs::write(workspace.join("README.md"), "A test repository.\n").expect("a file");
        run(&["add", "README.md"]);
        run(&["commit", "--quiet", "-m", "init"]);
        commit_on(
            &workspace,
            "thread/one",
            "notes.txt",
            "Thread notes.\n",
            "Start the thread",
            true,
        );
        Self {
            folders: root.join("folders"),
            log: root.join("bot").join("run.jsonl"),
            workspace,
            _dir: dir,
        }
    }

    fn subjects(&self) -> Vec<String> {
        git(&self.workspace, &["log", "--format=%s", "thread/one"])
            .expect("a log")
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// What a run could change about the person's checkout.
    fn checkout(&self) -> String {
        [
            git(&self.workspace, &["symbolic-ref", "HEAD"]).expect("HEAD"),
            git(&self.workspace, &["rev-parse", "HEAD"]).expect("HEAD"),
            git(
                &self.workspace,
                &["status", "--porcelain", "--untracked-files=all"],
            )
            .expect("status"),
        ]
        .join("\n")
    }

    async fn start(
        &self,
        workspaces: Arc<dyn Workspaces>,
        harness: Arc<Scripted>,
    ) -> (RunHandle, Driver, mpsc::UnboundedReceiver<Status>) {
        let (watch, heard) = mpsc::unbounded();
        let (handle, driver) = start(
            RunHost {
                harnesses: HashMap::from([(
                    "scripted".to_owned(),
                    harness as Arc<dyn AgentHarness>,
                )]),
                workspaces,
                checker: Arc::new(Checks::default()),
                watcher: Arc::new(Heard(watch)),
            },
            RunStart {
                workspace: self.workspace.clone(),
                line: "thread/one".to_owned(),
                key: "one".to_owned(),
                session: Some("session".to_owned()),
                log: self.log.clone(),
                limits: Limits::default(),
            },
        )
        .await
        .expect("the run starts");
        (handle, driver, heard)
    }
}

/// Commit `contents` at `path` on `branch`, made from `main` when `new`,
/// through a worktree of its own that goes again.
fn commit_on(repo: &Path, branch: &str, path: &str, contents: &str, message: &str, new: bool) {
    let tree = repo.with_file_name(format!("side-{}", message.len()));
    let target = tree.to_string_lossy().into_owned();
    if new {
        git(
            repo,
            &["worktree", "add", "--quiet", "-b", branch, &target, "main"],
        )
        .expect("a worktree");
    } else {
        git(repo, &["worktree", "add", "--quiet", &target, branch]).expect("a worktree");
    }
    std::fs::write(tree.join(path), contents).expect("a file");
    git(&tree, &["add", path]).expect("added");
    git(&tree, &["commit", "--quiet", "-m", message]).expect("committed");
    git(repo, &["worktree", "remove", "--force", &target]).expect("removed");
}

async fn finish(handle: RunHandle, driver: Driver) {
    handle.stop();
    driver.await.expect("the run ends cleanly");
}

#[tokio::test]
async fn a_thread_branch_gains_one_commit_on_top_of_its_history() {
    let repo = Repo::new();
    let before = repo.checkout();
    let harness = Arc::new(Scripted::default());
    harness.script(1, Script::writes("count.txt", "(3)\n"));
    harness.script(2, Script::writes("count.txt", "(4)\n"));
    let spaces = Arc::new(GitWorktrees::new(Some(repo.folders.clone())));
    let (handle, mut driver, mut heard) = repo.start(spaces, harness.clone()).await;
    assert!(
        handle
            .check_round(
                "one",
                &handle.line().base,
                task("Check it", &["check"]).eval
            )
            .await
            .is_err(),
        "The checkout is not an exact evaluator"
    );
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Put the count in parentheses", &["test -f count.txt"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, landed(1)).await;
    assert_eq!(
        repo.subjects(),
        vec![
            "Task 1: Put the count in parentheses",
            "Start the thread",
            "init"
        ]
    );
    let two = handle
        .add_task(task("Count one more", &[]))
        .await
        .expect("a task");
    handle.assign(two, ada).await.expect("assigned");
    until(&mut driver, &mut heard, landed(2)).await;
    assert_eq!(
        repo.subjects(),
        vec![
            "Task 2: Count one more",
            "Task 1: Put the count in parentheses",
            "Start the thread",
            "init"
        ]
    );
    let turns = harness.turns();
    assert_eq!(turns[0].root, turns[1].root, "one folder for the agent");
    assert_eq!(turns[1].thread.as_deref(), Some("thread-1"));
    assert_eq!(
        std::fs::read_to_string(turns[1].root.join("count.txt")).expect("the file"),
        "(4)\n"
    );
    finish(handle, driver).await;
    assert_eq!(
        repo.checkout(),
        before,
        "the person's checkout is untouched"
    );
}

#[tokio::test]
async fn a_commit_made_on_the_line_meanwhile_sets_the_try_aside() {
    let repo = Repo::new();
    let harness = Arc::new(Scripted::default());
    let workspace = repo.workspace.clone();
    harness.script(
        1,
        Script {
            during: Some(Arc::new(move |_| {
                commit_on(
                    &workspace,
                    "thread/one",
                    "notes.txt",
                    "Someone else's notes.\n",
                    "Meanwhile",
                    false,
                );
            })),
            ..Script::writes("notes.txt", "The agent's notes.\n")
        },
    );
    harness.script(1, Script::writes("notes.txt", "Both notes.\n"));
    let spaces = Arc::new(GitWorktrees::new(Some(repo.folders.clone())));
    let (handle, mut driver, mut heard) = repo.start(spaces, harness.clone()).await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Rewrite the notes", &[]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    assert_eq!(status.tasks[0].attempt, 2);
    assert_eq!(
        repo.subjects(),
        vec![
            "Task 1: Rewrite the notes",
            "Meanwhile",
            "Start the thread",
            "init"
        ]
    );
    assert_eq!(
        git(&repo.workspace, &["show", "thread/one.t1.try1:notes.txt"]).expect("kept"),
        "The agent's notes."
    );
    let turns = harness.turns();
    assert!(
        turns[1].prompt.contains("on notes.txt"),
        "{}",
        turns[1].prompt
    );
    finish(handle, driver).await;
}

#[tokio::test]
async fn an_ended_agents_branch_is_kept_aside_and_the_next_agent_lands_the_task() {
    let repo = Repo::new();
    let harness = Arc::new(Scripted::default());
    harness.script(
        1,
        Script {
            hangs: true,
            ..Script::default()
        },
    );
    harness.script(1, Script::writes("count.txt", "(3)\n"));
    let spaces = Arc::new(GitWorktrees::new(Some(repo.folders.clone())));
    let (handle, mut driver, mut heard) = repo.start(spaces, harness.clone()).await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Put the count in parentheses", &[]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, |status| {
        status
            .agents
            .first()
            .is_some_and(|ada| ada.thread.is_some())
    })
    .await;
    let ada_root = harness.turns()[0].root.clone();
    std::fs::write(ada_root.join("half.txt"), "half\n").expect("half the work");
    handle.end_agent(ada).await.expect("ended");
    let bo = handle.add_agent(agent("Bo")).await.expect("another agent");
    handle.assign(one, bo).await.expect("assigned to the next");
    until(&mut driver, &mut heard, landed(1)).await;
    assert_eq!(
        repo.subjects(),
        vec![
            "Task 1: Put the count in parentheses",
            "Start the thread",
            "init"
        ]
    );
    assert_eq!(
        git(&repo.workspace, &["show", "thread/one.t1.try1:half.txt"]).expect("kept"),
        "half",
        "what Ada did is kept aside"
    );
    assert!(
        git(&repo.workspace, &["show", "thread/one:half.txt"]).is_err(),
        "and doesn't land"
    );
    let turns = harness.turns();
    assert_ne!(turns[1].root, ada_root, "Bo works in a folder of its own");
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_branch_the_person_has_out_stops_the_run_from_starting() {
    let repo = Repo::new();
    git(&repo.workspace, &["switch", "--quiet", "thread/one"]).expect("switched");
    let (watch, _heard) = mpsc::unbounded();
    let refused = start(
        RunHost {
            harnesses: HashMap::new(),
            workspaces: Arc::new(GitWorktrees::new(Some(repo.folders.clone()))),
            checker: Arc::new(Checks::default()),
            watcher: Arc::new(Heard(watch)),
        },
        RunStart {
            workspace: repo.workspace.clone(),
            line: "thread/one".to_owned(),
            key: "one".to_owned(),
            session: None,
            log: repo.log.clone(),
            limits: Limits::default(),
        },
    )
    .await;
    let Err(error) = refused else {
        panic!("the run started on a branch the person has out");
    };
    assert!(
        error
            .to_string()
            .contains(&repo.workspace.display().to_string()),
        "{error}"
    );
}

/// Git's answer, cut off at its `at`th call once armed: before the call or
/// after it, as a crash would leave it.
struct CutOff {
    git: GitWorktrees,
    at: usize,
    after: bool,
    armed: std::sync::atomic::AtomicBool,
    calls: AtomicUsize,
    cut: Mutex<Option<oneshot::Sender<()>>>,
}

impl CutOff {
    async fn call<T>(&self, call: impl std::future::Future<Output = T>) -> T {
        if !self.armed.load(Ordering::SeqCst) {
            return call.await;
        }
        let number = self.calls.fetch_add(1, Ordering::SeqCst);
        if number != self.at {
            return call.await;
        }
        if self.after {
            let _done = call.await;
        }
        if let Some(cut) = lock(&self.cut).take() {
            let _ = cut.send(());
        }
        futures::future::pending().await
    }
}

impl Workspaces for CutOff {
    fn begin<'a>(&'a self, start: &'a LineStart) -> BoxFuture<'a, Result<Line>> {
        Box::pin(self.call(self.git.begin(start)))
    }
    fn adopt<'a>(&'a self, start: &'a LineStart) -> BoxFuture<'a, Result<Line>> {
        Box::pin(self.call(self.git.adopt(start)))
    }
    fn checkout<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(self.call(self.git.checkout(line)))
    }
    fn history<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<History>> {
        Box::pin(self.call(self.git.history(line)))
    }
    fn keep_fix<'a>(
        &'a self,
        line: &'a Line,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(self.call(self.git.keep_fix(line, message)))
    }
    fn end<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.call(self.git.end(line)))
    }
    fn open<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(self.call(self.git.open(line, attempt)))
    }
    fn find<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<Workspace>>> {
        Box::pin(self.call(self.git.find(line, attempt)))
    }
    fn complete<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Completed>> {
        Box::pin(self.call(self.git.complete(line, attempt, message)))
    }
    fn land<'a>(
        &'a self,
        line: &'a Line,
        attempts: &'a [Attempt],
        message: &'a str,
    ) -> BoxFuture<'a, Result<Landed>> {
        Box::pin(self.call(self.git.land(line, attempts, message)))
    }
    fn aside_name(&self, line: &Line, attempt: Attempt) -> String {
        self.git.aside_name(line, attempt)
    }
    fn set_aside<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.call(self.git.set_aside(line, attempt)))
    }
    fn close<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        keep: Keep,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.call(self.git.close(line, attempt, keep)))
    }
    fn before_tool<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        call: &'a ToolCall,
    ) -> BoxFuture<'a, ToolDecision> {
        self.git.before_tool(line, attempt, call)
    }
    fn tools_ended<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        ended: &'a [ToolEnded],
    ) -> BoxFuture<'a, Result<()>> {
        self.git.tools_ended(line, attempt, ended)
    }
    fn turn_context<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(self.call(self.git.turn_context(line, attempt)))
    }
    fn recover<'a>(
        &'a self,
        line: &'a Line,
        records: &'a [HostRecord],
    ) -> BoxFuture<'a, Result<()>> {
        self.git.recover(line, records)
    }
}

/// Run one task to its landing with the run cut off at call `at` of Git's
/// answer, `after` it or before, then started again. Returns how many calls
/// the first run made, and the branch's subjects at the end.
async fn cut_off_at(at: usize, after: bool) -> (usize, Vec<String>) {
    let repo = Repo::new();
    let harness = Arc::new(Scripted::default());
    harness.script(1, Script::writes("count.txt", "(3)\n"));
    let (cut, was_cut) = oneshot::channel();
    let spaces = Arc::new(CutOff {
        git: GitWorktrees::new(Some(repo.folders.clone())),
        at,
        after,
        armed: std::sync::atomic::AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        cut: Mutex::new(Some(cut)),
    });
    let (handle, mut driver, mut heard) = repo.start(spaces.clone(), harness.clone()).await;
    spaces.armed.store(true, Ordering::SeqCst);
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Put the count in parentheses", &["test -f count.txt"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let ended = {
        let landing = until(&mut driver, &mut heard, landed(1));
        futures::pin_mut!(landing);
        match futures::future::select(landing, was_cut).await {
            Either::Left(_) => false,
            Either::Right(_) => true,
        }
    };
    let calls = spaces.calls.load(Ordering::SeqCst);
    drop(driver);
    drop(handle);
    if ended {
        // Started again, on Git's own answer, it carries on.
        harness.script(1, Script::writes("count.txt", "(3)\n"));
        let spaces = Arc::new(GitWorktrees::new(Some(repo.folders.clone())));
        let (handle, mut driver, mut heard) = repo.start(spaces, harness).await;
        until(&mut driver, &mut heard, landed(1)).await;
        finish(handle, driver).await;
    }
    (calls, repo.subjects())
}

#[tokio::test]
async fn a_run_cut_off_at_any_step_carries_on_and_lands_once() {
    let (calls, subjects) = cut_off_at(usize::MAX, false).await;
    assert_eq!(subjects[0], "Task 1: Put the count in parentheses");
    assert!(calls >= 5, "a run makes {calls} calls");
    for at in 0..calls {
        for after in [false, true] {
            let (_, subjects) = cut_off_at(at, after).await;
            assert_eq!(
                subjects,
                vec![
                    "Task 1: Put the count in parentheses",
                    "Start the thread",
                    "init"
                ],
                "cut off at call {at}, {}",
                if after { "after it" } else { "before it" }
            );
        }
    }
}
