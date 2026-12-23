//! A run driven by a scripted harness and checker, on workspaces in memory
//! and on Git. No agent runs.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use agenkitty_core::ToolProfile;
use agk_core::ThinkingLevel;
use anyhow::Result;
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Either};

use super::book::Book;
use super::log::{DROP_IT, RunLog, TRY_AGAIN};
use super::{
    AgentChange, AgentId, Eval, Limits, NewAgent, NewTask, RunHandle, RunHost, RunStart, Status,
    TaskChange, TaskId, TaskState, start,
};
use crate::harness::{
    AgentHarness, AgentReply, AgentTurn, CheckJob, CheckRun, Checker, GoalOutcome, RunWatcher,
    TurnEvents,
};
use crate::workspaces::{Attempt, Keep, Workspaces};
use crate::{Call, MemoryWorkspaces};

/// Something a scripted turn does, with the person's checkout.
pub(super) type During = Arc<dyn Fn(&Path) + Send + Sync>;

/// One turn of a scripted agent.
#[derive(Clone, Default)]
pub(super) struct Script {
    /// Files it writes in its folder.
    pub writes: Vec<(String, String)>,
    pub reply: String,
    pub goal: Option<GoalOutcome>,
    /// Done during the turn, with the person's checkout.
    pub during: Option<During>,
    /// The turn never ends, as when the run is cut off mid-turn.
    pub hangs: bool,
    /// The turn waits for this before it ends.
    pub gate: Option<Gate>,
}

/// What a gated turn waits for.
pub(super) type Gate = Arc<Mutex<Option<oneshot::Receiver<()>>>>;

impl Script {
    /// A turn that ends once the sender sends.
    pub(super) fn gated() -> (Self, oneshot::Sender<()>) {
        let (open, wait) = oneshot::channel();
        (
            Self {
                gate: Some(Arc::new(Mutex::new(Some(wait)))),
                ..Self::default()
            },
            open,
        )
    }

    pub(super) fn writes(path: &str, contents: &str) -> Self {
        Self {
            writes: vec![(path.to_owned(), contents.to_owned())],
            ..Self::default()
        }
    }
}

/// Agents whose turns follow scripts, by task, and keep every turn asked.
#[derive(Default)]
pub(super) struct Scripted {
    scripts: Mutex<HashMap<u32, VecDeque<Script>>>,
    turns: Mutex<Vec<AgentTurn>>,
    threads: AtomicU32,
}

impl Scripted {
    pub(super) fn script(&self, task: u32, script: Script) {
        lock(&self.scripts)
            .entry(task)
            .or_default()
            .push_back(script);
    }

    pub(super) fn turns(&self) -> Vec<AgentTurn> {
        lock(&self.turns).clone()
    }
}

/// The task a prompt is about: the number after its first "task".
fn task_of(prompt: &str) -> u32 {
    let lower = prompt.to_lowercase();
    let at = lower.find("task ").map_or(0, |at| at + 5);
    lower[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

impl AgentHarness for Scripted {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            let task = task_of(&turn.prompt);
            let script = lock(&self.scripts)
                .get_mut(&task)
                .and_then(VecDeque::pop_front)
                .unwrap_or_default();
            lock(&self.turns).push(turn.clone());
            let thread = turn.thread.clone().unwrap_or_else(|| {
                format!("thread-{}", self.threads.fetch_add(1, Ordering::SeqCst) + 1)
            });
            events.started(&thread);
            // Let other agents' turns go on meanwhile.
            for _ in 0..3 {
                YieldNow(false).await;
            }
            if script.hangs {
                futures::future::pending::<()>().await;
            }
            let gate = script.gate.as_ref().and_then(|gate| lock(gate).take());
            if let Some(gate) = gate {
                let _ = gate.await;
            }
            for (path, contents) in &script.writes {
                std::fs::write(turn.root.join(path), contents)?;
            }
            if let Some(during) = &script.during {
                during(&turn.workspace);
            }
            Ok(AgentReply {
                thread,
                text: if script.reply.is_empty() {
                    "Done.".to_owned()
                } else {
                    script.reply.clone()
                },
                goal: Some(script.goal.clone().unwrap_or(GoalOutcome::Met)),
            })
        })
    }
}

struct YieldNow(bool);

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// Checks that pass unless told to fail, writing a few lines of output.
#[derive(Default)]
pub(super) struct Checks {
    fails: Mutex<HashMap<String, VecDeque<bool>>>,
    runs: Mutex<Vec<(String, PathBuf)>>,
    takes: Mutex<HashMap<String, std::time::Duration>>,
    /// Commands whose output differs on every run.
    varies: Mutex<HashSet<String>>,
    /// Commands it won't run, with why.
    refuses: Mutex<HashMap<String, String>>,
}

impl Checks {
    /// It won't run `command`, for this reason.
    pub(super) fn refuses(&self, command: &str, why: &str) {
        lock(&self.refuses).insert(command.to_owned(), why.to_owned());
    }

    /// Each run of `command` writes something new, so no two of its
    /// failures look the same.
    pub(super) fn varies(&self, command: &str) {
        lock(&self.varies).insert(command.to_owned());
    }

    /// Each run of `command` takes this long.
    pub(super) fn takes(&self, command: &str, span: std::time::Duration) {
        lock(&self.takes).insert(command.to_owned(), span);
    }

    /// `command`'s next runs pass or fail in this order, then pass.
    pub(super) fn results(&self, command: &str, passes: &[bool]) {
        lock(&self.fails).insert(command.to_owned(), passes.iter().copied().collect());
    }

    pub(super) fn runs(&self) -> Vec<(String, PathBuf)> {
        lock(&self.runs).clone()
    }
}

impl Checker for Checks {
    fn admit(&self, command: &str) -> Result<(), String> {
        lock(&self.refuses)
            .get(command)
            .map_or(Ok(()), |why| Err(why.clone()))
    }

    fn check<'a>(&'a self, job: CheckJob<'a>) -> BoxFuture<'a, Result<CheckRun>> {
        Box::pin(async move {
            let span = lock(&self.takes).get(job.command).copied();
            if let Some(span) = span {
                tokio::time::sleep(span).await;
            }
            let passed = lock(&self.fails)
                .get_mut(job.command)
                .and_then(VecDeque::pop_front)
                .unwrap_or(true);
            let run = lock(&self.runs).len();
            let varies = lock(&self.varies).contains(job.command);
            std::fs::write(
                job.log,
                format!(
                    "running {}\nit {}{}\n",
                    job.command,
                    if passed { "passed" } else { "failed" },
                    if varies {
                        format!(" on line {run}")
                    } else {
                        String::new()
                    }
                ),
            )?;
            lock(&self.runs).push((job.command.to_owned(), job.cwd.to_path_buf()));
            Ok(CheckRun {
                passed,
                ending: if passed { "exit 0" } else { "exit 1" }.to_owned(),
            })
        })
    }
}

/// Sends every status it hears.
pub(super) struct Heard(pub(super) mpsc::UnboundedSender<Status>);

impl RunWatcher for Heard {
    fn run_status(&self, status: &Status) {
        let _ = self.0.unbounded_send(status.clone());
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) type Driver = BoxFuture<'static, Result<()>>;

/// Drive the run until it is in a state `wanted` accepts.
pub(super) async fn until(
    driver: &mut Driver,
    heard: &mut mpsc::UnboundedReceiver<Status>,
    wanted: impl Fn(&Status) -> bool,
) -> Status {
    let wait = async {
        while let Some(status) = heard.next().await {
            if wanted(&status) {
                return status;
            }
        }
        panic!("the watcher went away");
    };
    futures::pin_mut!(wait);
    match futures::future::select(driver, wait).await {
        Either::Left((ended, _)) => panic!("the run ended first: {ended:?}"),
        Either::Right((status, _)) => status,
    }
}

pub(super) fn state(status: &Status, task: u32) -> Option<&TaskState> {
    status
        .tasks
        .iter()
        .find(|each| each.id == TaskId(task))
        .map(|each| &each.state)
}

pub(super) fn landed(task: u32) -> impl Fn(&Status) -> bool {
    move |status| matches!(state(status, task), Some(TaskState::Landed { .. }))
}

pub(super) fn agent(name: &str) -> NewAgent {
    NewAgent {
        name: name.to_owned(),
        harness: "scripted".to_owned(),
        model: "model".to_owned(),
        effort: ThinkingLevel::Medium,
        profile: ToolProfile::default(),
        about: String::new(),
    }
}

pub(super) fn task(sentence: &str, commands: &[&str]) -> NewTask {
    NewTask {
        sentence: sentence.to_owned(),
        goal: format!("{sentence}, and it shows"),
        eval: Eval {
            reading: vec!["the change reads well".to_owned()],
            commands: commands.iter().map(|&command| command.to_owned()).collect(),
        },
        origin: "test".to_owned(),
        ..NewTask::default()
    }
}

/// A run on workspaces in memory, with its parts kept to look at.
pub(super) struct Bench {
    _dir: tempfile::TempDir,
    workspace: PathBuf,
    pub(super) log: PathBuf,
    spaces: Arc<MemoryWorkspaces>,
    pub(super) harness: Arc<Scripted>,
    checks: Arc<Checks>,
}

impl Bench {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().expect("a folder");
        let root = dir.path().canonicalize().expect("a path");
        let workspace = root.join("repo");
        std::fs::create_dir_all(&workspace).expect("a checkout");
        std::fs::write(workspace.join("README.md"), "A test repository.\n").expect("a file");
        Self {
            spaces: Arc::new(
                MemoryWorkspaces::new(root.join("folders")).with_existing_line("thread/one"),
            ),
            log: root.join("bot").join("run.jsonl"),
            workspace,
            _dir: dir,
            harness: Arc::default(),
            checks: Arc::default(),
        }
    }

    pub(super) async fn start(&self) -> (RunHandle, Driver, mpsc::UnboundedReceiver<Status>) {
        self.start_with(Limits::default()).await
    }

    async fn start_with(
        &self,
        limits: Limits,
    ) -> (RunHandle, Driver, mpsc::UnboundedReceiver<Status>) {
        self.begin(limits, self.harness.clone()).await
    }

    /// The same run, its agents on another harness.
    pub(super) async fn start_on(
        &self,
        harness: Arc<dyn AgentHarness>,
    ) -> (RunHandle, Driver, mpsc::UnboundedReceiver<Status>) {
        self.begin(Limits::default(), harness).await
    }

    async fn begin(
        &self,
        limits: Limits,
        harness: Arc<dyn AgentHarness>,
    ) -> (RunHandle, Driver, mpsc::UnboundedReceiver<Status>) {
        let (watch, heard) = mpsc::unbounded();
        let (handle, driver) = start(
            RunHost {
                harnesses: HashMap::from([("scripted".to_owned(), harness)]),
                workspaces: self.spaces.clone(),
                checker: self.checks.clone(),
                watcher: Arc::new(Heard(watch)),
            },
            RunStart {
                workspace: self.workspace.clone(),
                line: "thread/one".to_owned(),
                key: "one".to_owned(),
                session: None,
                log: self.log.clone(),
                limits,
            },
        )
        .await
        .expect("the run starts");
        (handle, driver, heard)
    }

    /// The run's state as its log reads back.
    pub(super) fn replayed(&self) -> Status {
        Book::read(RunLog::new(self.log.clone()).read().expect("the log reads"))
            .status("thread/one")
    }
}

pub(super) async fn finish(handle: RunHandle, driver: Driver) {
    handle.stop();
    driver.await.expect("the run ends cleanly");
}

fn by(agent: u32, task: u32, number: u32) -> Attempt {
    Attempt {
        agent: Some(agent),
        ..Attempt::new(task, number)
    }
}

#[tokio::test]
async fn a_run_whose_eval_wait_is_under_the_slow_limit_does_not_start() {
    let bench = Bench::new();
    let (watch, _heard) = mpsc::unbounded();
    let refused = start(
        RunHost {
            harnesses: HashMap::from([(
                "scripted".to_owned(),
                bench.harness.clone() as Arc<dyn AgentHarness>,
            )]),
            workspaces: bench.spaces.clone(),
            checker: bench.checks.clone(),
            watcher: Arc::new(Heard(watch)),
        },
        RunStart {
            workspace: bench.workspace.clone(),
            line: "thread/one".to_owned(),
            key: "one".to_owned(),
            session: None,
            log: bench.log.clone(),
            limits: Limits {
                eval_wait: Some(std::time::Duration::from_secs(5 * 60)),
                ..Limits::default()
            },
        },
    )
    .await;
    let Err(error) = refused else {
        panic!("a wait under the slow limit lands every slow eval unchecked");
    };
    assert_eq!(
        error.to_string(),
        "The wait for an eval (5 min) must be longer than the slow limit (30 min)"
    );
    assert!(!bench.log.exists(), "a refused run writes no log");
}

/// A service that only says how long it lets a slow job run.
struct Says(Option<std::time::Duration>, crate::evals::EnvironmentDigest);

impl crate::Evals for Says {
    fn environment(&self) -> &crate::evals::EnvironmentDigest {
        &self.1
    }

    fn slow_limit(&self) -> Option<std::time::Duration> {
        self.0
    }

    fn submit(&self, _: crate::evals::EvalJob) -> BoxFuture<'_, Result<crate::evals::JobId>> {
        Box::pin(async { anyhow::bail!("Says runs nothing") })
    }

    fn receipt(&self, _: crate::evals::JobId) -> BoxFuture<'_, Result<Option<crate::Receipt>>> {
        Box::pin(async { Ok(None) })
    }

    fn cancel(&self, _: crate::evals::JobId) {}
}

#[test]
fn a_service_that_names_its_slow_limit_bounds_the_wait_instead_of_the_checker() {
    let bench = Bench::new();
    let host = RunHost {
        harnesses: HashMap::new(),
        workspaces: bench.spaces.clone(),
        checker: bench.checks.clone(),
        watcher: Arc::new(Heard(mpsc::unbounded().0)),
    };
    let minutes = |n: u64| std::time::Duration::from_secs(n * 60);
    let digest = || crate::evals::EnvironmentDigest("says".into());
    let checker = bench.checks.settings().slow_limit;
    assert_eq!(super::handle::slow_limit(&host, None).ok(), checker);
    assert_eq!(
        super::handle::slow_limit(&host, Some(&Says(None, digest()))).ok(),
        checker
    );
    let team = Says(Some(minutes(60)), digest());
    let slow = super::handle::slow_limit(&host, Some(&team)).expect("a slow limit");
    assert_eq!(slow, minutes(60));
    let error = Limits::default()
        .check(slow)
        .expect_err("a team that lets a slow eval run an hour outlasts the default wait");
    assert_eq!(
        error.to_string(),
        "The wait for an eval (45 min) must be longer than the slow limit (60 min)"
    );
}

#[tokio::test(start_paused = true)]
async fn an_eval_whose_commands_outlast_its_wait_lands_the_task_unchecked() {
    let bench = Bench::new();
    let minutes = |n: u64| std::time::Duration::from_secs(n * 60);
    bench.checks.takes("first", minutes(20));
    bench.checks.takes("second", minutes(20));
    bench
        .harness
        .script(1, Script::writes("count.txt", "(3)\n"));
    let (handle, mut driver, mut heard) = bench
        .start_with(Limits {
            eval_wait: Some(minutes(31)),
            ..Limits::default()
        })
        .await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Put the count in parentheses", &["first", "second"]))
        .await
        .expect("a task");
    let started = tokio::time::Instant::now();
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    let landed = &status.tasks[0];
    assert!(
        landed.unchecked,
        "the second command was cut off at the wait"
    );
    assert_eq!(
        landed.unchecked_why,
        Some(super::Unchecked::Wait {
            after_ms: 31 * 60 * 1000
        })
    );
    assert!(started.elapsed() < minutes(32), "{:?}", started.elapsed());
    finish(handle, driver).await;
}

#[tokio::test]
async fn an_empty_run_takes_an_agent_and_a_task_and_lands_it() {
    let bench = Bench::new();
    bench
        .harness
        .script(1, Script::writes("count.txt", "(3)\n"));
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Put the count in parentheses", &["check"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    let a = by(1, 1, 1);
    assert_eq!(
        bench.spaces.calls(),
        vec![
            Call::Adopt {
                name: "thread/one".to_owned()
            },
            Call::Recover(Vec::new()),
            Call::Open(a),
            Call::TurnContext(a),
            Call::Complete(a),
            Call::Open(a),
            Call::Land(vec![a]),
            Call::Close(a, Keep::Nothing),
        ]
    );
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(
        (turns[0].role.as_str(), turns[0].name.as_str()),
        ("run-agent", "Ada"),
        "the turn names the agent it is for"
    );
    assert!(
        turns[0]
            .prompt
            .starts_with("Task 1: Put the count in parentheses"),
        "{}",
        turns[0].prompt
    );
    assert!(
        turns[0].prompt.contains("`check` must pass"),
        "{}",
        turns[0].prompt
    );
    assert_eq!(
        turns[0].goal.as_deref(),
        Some("Put the count in parentheses, and it shows")
    );
    assert!(turns[0].root.ends_with("a1"), "{}", turns[0].root.display());
    assert_eq!(bench.checks.runs().len(), 1);
    assert_eq!(status.agents[0].thread.as_deref(), Some("thread-1"));
    assert_eq!(status.agents[0].task, None);
    finish(handle, driver).await;
    let mut replayed = bench.replayed();
    replayed.state = status.state;
    assert_eq!(replayed, status, "the log reads back to the same state");
}

#[tokio::test]
async fn an_agents_second_task_carries_on_its_thread_in_its_folder() {
    let bench = Bench::new();
    bench.harness.script(1, Script::writes("one.txt", "one\n"));
    bench.harness.script(2, Script::writes("two.txt", "two\n"));
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Write one", &[]))
        .await
        .expect("a task");
    let two = handle
        .add_task(task("Write two", &[]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    handle.assign(two, ada).await.expect("assigned");
    until(&mut driver, &mut heard, landed(2)).await;
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].thread, None);
    assert_eq!(turns[1].thread.as_deref(), Some("thread-1"));
    assert_eq!(turns[0].root, turns[1].root);
    assert!(
        turns[1].prompt.starts_with("Task 2: Write two"),
        "{}",
        turns[1].prompt
    );
    let calls = bench.spaces.calls();
    let second = calls
        .iter()
        .position(|call| *call == Call::Open(by(1, 2, 1)))
        .expect("the second try opened");
    let landed_first = calls
        .iter()
        .position(|call| *call == Call::Land(vec![by(1, 1, 1)]))
        .expect("the first landed");
    assert!(
        landed_first < second,
        "the second try started after the first landed"
    );
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_failed_eval_command_is_the_agents_next_message() {
    let bench = Bench::new();
    bench.checks.results("check", &[false, true]);
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Fix it", &["check"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, landed(1)).await;
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 2);
    assert!(
        turns[1]
            .prompt
            .starts_with("`check` failed on your work: it ended with exit 1"),
        "{}",
        turns[1].prompt
    );
    assert!(turns[1].prompt.contains("it failed"), "{}", turns[1].prompt);
    assert_eq!(bench.checks.runs().len(), 2);
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_command_the_checker_refuses_is_refused_when_the_task_is_added() {
    let bench = Bench::new();
    bench
        .checks
        .refuses("curl example.com", "it reaches the network");
    let (handle, driver, _heard) = bench.start().await;
    let refused = handle
        .add_task(task("Fetch it", &["true", "curl example.com"]))
        .await
        .expect_err("a command the checker won't run");
    assert_eq!(
        refused.to_string(),
        "`curl example.com` can't run here: it reaches the network"
    );
    let one = handle
        .add_task(task("Fetch it", &["true"]))
        .await
        .expect("a task");
    let refused = handle
        .change_task(
            one,
            TaskChange {
                eval: Some(task("Fetch it", &["curl example.com"]).eval),
                ..TaskChange::default()
            },
        )
        .await
        .expect_err("a change to a command the checker won't run");
    assert!(refused.to_string().contains("can't run here"), "{refused}");
    assert_eq!(handle.status().tasks.len(), 1);
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_task_with_no_command_lands_unchecked() {
    let bench = Bench::new();
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Tidy the notes", &[]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    assert!(status.tasks[0].unchecked);
    assert_eq!(
        status.tasks[0].unchecked_why,
        Some(super::Unchecked::NoCommands)
    );
    assert!(bench.checks.runs().is_empty());
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_failure_seen_three_times_starts_the_agent_fresh_once() {
    let bench = Bench::new();
    bench.checks.results("check", &[false, false, false]);
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Fix it", &["check"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    assert!(status.cards.is_empty(), "a fresh start asks nobody");
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 4);
    assert_eq!(turns[2].thread.as_deref(), Some("thread-1"));
    assert_eq!(turns[3].thread, None, "a new conversation");
    let prompt = &turns[3].prompt;
    assert!(prompt.starts_with("Task 1: Fix it"), "{prompt}");
    assert!(
        prompt.contains(
            "An earlier conversation on task 1 stopped: `check` failed the same way 3 times."
        ),
        "{prompt}"
    );
    assert!(
        prompt.contains("What was tried:\n- `check` failed with exit 1, 3 times"),
        "{prompt}"
    );
    assert_eq!(
        status.agents[0].thread.as_deref(),
        Some("thread-2"),
        "the agent carries on in its new conversation"
    );
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_second_stop_in_a_try_puts_the_task_on_a_failed_card() {
    let bench = Bench::new();
    bench.checks.results("check", &[false; 6]);
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Fix it", &["check"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, |status| !status.cards.is_empty()).await;
    assert_eq!(
        state(&status, 1),
        Some(&TaskState::Failed {
            reason: "`check` failed the same way 3 times".to_owned()
        })
    );
    assert_eq!(status.cards[0].title, "Task 1 failed");
    assert_eq!(bench.harness.turns().len(), 6);
    handle
        .answer(status.cards[0].id, DROP_IT)
        .await
        .expect("answered");
    let status = until(&mut driver, &mut heard, |status| {
        state(status, 1) == Some(&TaskState::Dropped)
    })
    .await;
    assert!(status.cards.is_empty());
    assert!(
        bench
            .spaces
            .calls()
            .contains(&Call::Close(by(1, 1, 1), Keep::Work))
    );
    finish(handle, driver).await;
}

#[tokio::test]
async fn failures_that_alternate_between_two_commands_stop_at_the_total() {
    let bench = Bench::new();
    bench.checks.varies("first");
    bench.checks.varies("second");
    bench
        .checks
        .results("first", &[false, true, false, true, false, true]);
    bench.checks.results("second", &[false, false, false]);
    let (handle, mut driver, mut heard) = bench
        .start_with(Limits {
            fresh_starts: 0,
            ..Limits::default()
        })
        .await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Fix both", &["first", "second"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, |status| !status.cards.is_empty()).await;
    assert_eq!(
        state(&status, 1),
        Some(&TaskState::Failed {
            reason: "6 evals failed in this try".to_owned()
        })
    );
    assert_eq!(bench.harness.turns().len(), 6);
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_failure_that_changes_each_time_carries_on_until_the_total() {
    let bench = Bench::new();
    bench.checks.varies("check");
    bench.checks.results("check", &[false; 5]);
    let (handle, mut driver, mut heard) = bench
        .start_with(Limits {
            fresh_starts: 0,
            ..Limits::default()
        })
        .await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Fix it", &["check"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    assert!(
        status.cards.is_empty(),
        "five changing failures stop nothing"
    );
    assert_eq!(bench.harness.turns().len(), 6);
    finish(handle, driver).await;
}

#[tokio::test(start_paused = true)]
async fn a_turn_past_the_try_time_stops_with_its_work_kept() {
    let bench = Bench::new();
    bench.harness.script(
        1,
        Script {
            hangs: true,
            ..Script::default()
        },
    );
    let (handle, mut driver, mut heard) = bench
        .start_with(Limits {
            try_time: Some(std::time::Duration::from_secs(60 * 60)),
            fresh_starts: 0,
            ..Limits::default()
        })
        .await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Fix it", &["check"]))
        .await
        .expect("a task");
    let started = tokio::time::Instant::now();
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, |status| !status.cards.is_empty()).await;
    assert_eq!(
        state(&status, 1),
        Some(&TaskState::Failed {
            reason: "Worked 1 h without its eval passing".to_owned()
        })
    );
    assert_eq!(started.elapsed(), std::time::Duration::from_secs(60 * 60));
    assert!(
        bench.checks.runs().is_empty(),
        "no eval ran on the cut turn"
    );
    handle
        .answer(status.cards[0].id, DROP_IT)
        .await
        .expect("answered");
    until(&mut driver, &mut heard, |status| {
        state(status, 1) == Some(&TaskState::Dropped)
    })
    .await;
    assert!(
        bench
            .spaces
            .calls()
            .contains(&Call::Close(by(1, 1, 1), Keep::Work)),
        "the cut turn's work is kept"
    );
    finish(handle, driver).await;
}

#[tokio::test(start_paused = true)]
async fn waiting_for_an_eval_slot_does_not_count_toward_the_try_time() {
    let bench = Bench::new();
    bench
        .checks
        .takes("check", std::time::Duration::from_secs(25 * 60));
    bench.checks.varies("check");
    bench.checks.results("check", &[false, false]);
    let (handle, mut driver, mut heard) = bench
        .start_with(Limits {
            try_time: Some(std::time::Duration::from_secs(60 * 60)),
            fresh_starts: 0,
            ..Limits::default()
        })
        .await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Fix it", &["check"]))
        .await
        .expect("a task");
    let started = tokio::time::Instant::now();
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    assert!(status.cards.is_empty());
    assert!(started.elapsed() >= std::time::Duration::from_secs(75 * 60));
    finish(handle, driver).await;
}

#[tokio::test]
async fn try_again_resets_the_counts_the_clock_and_the_fresh_start() {
    let bench = Bench::new();
    bench.checks.results("check", &[false; 9]);
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Fix it", &["check"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, |status| !status.cards.is_empty()).await;
    assert_eq!(bench.harness.turns().len(), 6);
    handle
        .answer(status.cards[0].id, TRY_AGAIN)
        .await
        .expect("answered");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    assert!(status.cards.is_empty(), "the try's fresh start came back");
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 10);
    assert_eq!(turns[9].thread, None);
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_stuck_turn_is_a_card_and_trying_again_gives_another_turn() {
    let bench = Bench::new();
    bench.harness.script(
        1,
        Script {
            goal: Some(GoalOutcome::Stuck("It needs a key".to_owned())),
            ..Script::default()
        },
    );
    bench
        .harness
        .script(1, Script::writes("done.txt", "done\n"));
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Call the service", &[]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, |status| !status.cards.is_empty()).await;
    assert_eq!(
        state(&status, 1),
        Some(&TaskState::Waiting {
            reason: "It needs a key".to_owned()
        })
    );
    assert_eq!(status.cards[0].title, "Task 1 is stuck");
    assert_eq!(status.cards[0].choices, vec!["Try again", "Drop it"]);
    handle
        .answer(status.cards[0].id, TRY_AGAIN)
        .await
        .expect("answered");
    until(&mut driver, &mut heard, landed(1)).await;
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 2);
    assert!(
        turns[1]
            .prompt
            .starts_with("The person asked you to try task 1 again."),
        "{}",
        turns[1].prompt
    );
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_goal_that_couldnt_be_checked_is_judged_by_the_eval() {
    let bench = Bench::new();
    bench.harness.script(
        1,
        Script {
            goal: Some(GoalOutcome::Unchecked("No checker".to_owned())),
            ..Script::writes("x.txt", "x\n")
        },
    );
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Write x", &["check"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, landed(1)).await;
    assert_eq!(bench.checks.runs().len(), 1);
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_task_changed_mid_turn_hears_of_it_when_the_turn_ends() {
    let bench = Bench::new();
    let (first, open) = Script::gated();
    bench.harness.script(1, first);
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle.add_task(task("Write x", &[])).await.expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, |status| {
        status
            .agents
            .first()
            .is_some_and(|ada| ada.thread.is_some())
    })
    .await;
    handle
        .change_task(
            one,
            TaskChange {
                goal: Some("x reads well".to_owned()),
                ..TaskChange::default()
            },
        )
        .await
        .expect("changed");
    let _ = open.send(());
    until(&mut driver, &mut heard, landed(1)).await;
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 2);
    assert!(
        turns[1].prompt.starts_with("Task 1 changed."),
        "{}",
        turns[1].prompt
    );
    assert!(
        turns[1].prompt.contains("Done when: x reads well"),
        "{}",
        turns[1].prompt
    );
    assert_eq!(turns[1].goal.as_deref(), Some("x reads well"));
    finish(handle, driver).await;
}

#[tokio::test]
async fn what_the_run_refuses() {
    let bench = Bench::new();
    let (handle, mut driver, mut heard) = bench.start().await;
    let checking = handle.clone();
    let round = tokio::spawn(async move {
        checking
            .check_round(
                "one",
                &checking.line().base,
                task("Check it", &["check"]).eval,
            )
            .await
    });
    assert!(
        round.await.expect("the round returns").is_err(),
        "An answer without exact revisions cannot vouch for a push"
    );
    let mut empty = task("Write x", &[]);
    empty.goal = "  ".to_owned();
    assert!(handle.add_task(empty).await.is_err(), "an empty goal");
    let mut stranger = agent("Bo");
    stranger.harness = "nowhere".to_owned();
    assert!(
        handle.add_agent(stranger).await.is_err(),
        "an unknown harness"
    );
    assert!(
        handle.end_agent(AgentId(9)).await.is_err(),
        "ending an unknown agent"
    );
    let one = handle.add_task(task("Write x", &[])).await.expect("a task");
    assert!(
        handle.assign(one, AgentId(9)).await.is_err(),
        "an unknown agent"
    );
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    assert!(
        handle.add_agent(agent("Ada")).await.is_err(),
        "a name another agent has"
    );
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, landed(1)).await;
    assert!(
        handle
            .change_task(
                one,
                TaskChange {
                    sentence: Some("Write y".to_owned()),
                    ..TaskChange::default()
                }
            )
            .await
            .is_err(),
        "a change to a landed task"
    );
    assert!(
        handle.drop_task(one).await.is_err(),
        "dropping a landed task"
    );
    assert!(handle.answer(7, 0).await.is_err(), "an answer to no card");
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_conflict_sets_the_try_aside_and_a_new_try_lands() {
    let bench = Bench::new();
    bench
        .harness
        .script(1, Script::writes("shared.txt", "one\n"));
    bench
        .harness
        .script(1, Script::writes("shared.txt", "both\n"));
    bench
        .harness
        .script(2, Script::writes("shared.txt", "two\n"));
    bench
        .harness
        .script(2, Script::writes("shared.txt", "both\n"));
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let bo = handle.add_agent(agent("Bo")).await.expect("an agent");
    let one = handle
        .add_task(task("Write one", &[]))
        .await
        .expect("a task");
    let two = handle
        .add_task(task("Write two", &[]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    handle.assign(two, bo).await.expect("assigned");
    let status = until(&mut driver, &mut heard, |status| {
        landed(1)(status) && landed(2)(status)
    })
    .await;
    // Whichever landed second was set aside and tried again.
    let second = status
        .tasks
        .iter()
        .find(|each| each.attempt == 2)
        .expect("a task tried twice");
    assert_eq!(
        status.tasks.iter().filter(|each| each.attempt == 2).count(),
        1
    );
    let n = second.id.0;
    let calls = bench.spaces.calls();
    assert!(calls.contains(&Call::SetAside(by(n, n, 1))), "{calls:?}");
    assert!(calls.contains(&Call::Open(by(n, n, 2))), "{calls:?}");
    let turns = bench.harness.turns();
    let last = turns.last().expect("a turn");
    assert!(
        last.prompt
            .contains("conflicted with work that landed on the line meanwhile, on shared.txt"),
        "{}",
        last.prompt
    );
    assert!(
        last.prompt.contains(&format!("thread/one.t{n}.try1")),
        "{}",
        last.prompt
    );
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_run_cut_off_mid_turn_carries_on_and_lands_once() {
    let bench = Bench::new();
    bench.harness.script(
        1,
        Script {
            hangs: true,
            ..Script::default()
        },
    );
    bench.harness.script(1, Script::writes("x.txt", "x\n"));
    {
        let (handle, mut driver, mut heard) = bench.start().await;
        let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
        let one = handle
            .add_task(task("Write x", &["check"]))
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
        // The process ends here: nothing more is written.
        drop(driver);
        drop(handle);
    }
    let (handle, mut driver, mut heard) = bench.start().await;
    until(&mut driver, &mut heard, landed(1)).await;
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1].thread.as_deref(), Some("thread-1"));
    assert!(
        turns[1]
            .prompt
            .starts_with("The run stopped while you worked on task 1."),
        "{}",
        turns[1].prompt
    );
    let lands = bench
        .spaces
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::Land(_)))
        .count();
    assert_eq!(lands, 1);
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_dropped_task_under_way_stops_and_keeps_its_work() {
    let bench = Bench::new();
    bench.harness.script(
        1,
        Script {
            hangs: true,
            ..Script::default()
        },
    );
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle.add_task(task("Write x", &[])).await.expect("a task");
    let two = handle.add_task(task("Write y", &[])).await.expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    handle.assign(two, ada).await.expect("assigned");
    until(&mut driver, &mut heard, |status| {
        status
            .agents
            .first()
            .is_some_and(|ada| ada.thread.is_some())
    })
    .await;
    handle.drop_task(one).await.expect("dropped");
    until(&mut driver, &mut heard, landed(2)).await;
    let calls = bench.spaces.calls();
    assert!(
        calls.contains(&Call::Close(by(1, 1, 1), Keep::Work)),
        "{calls:?}"
    );
    finish(handle, driver).await;
}

#[tokio::test]
async fn an_ended_agents_task_goes_to_the_next_with_its_work_kept_aside() {
    let bench = Bench::new();
    bench.harness.script(
        1,
        Script {
            hangs: true,
            ..Script::default()
        },
    );
    bench
        .harness
        .script(1, Script::writes("count.txt", "(3)\n"));
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle.add_task(task("Write x", &[])).await.expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, |status| {
        status
            .agents
            .first()
            .is_some_and(|ada| ada.thread.is_some())
    })
    .await;
    let root = bench.harness.turns()[0].root.clone();
    std::fs::write(root.join("half.txt"), "half\n").expect("half the work");
    handle.end_agent(ada).await.expect("ended");
    handle
        .end_agent(ada)
        .await
        .expect("ending again changes nothing");
    let status = until(&mut driver, &mut heard, |status| {
        status.agents[0].ended
            && status.tasks[0].agent.is_none()
            && status.tasks[0].state == TaskState::Queued
    })
    .await;
    assert_eq!(status.agents[0].task, None);
    assert_eq!(
        status.agents[0].thread.as_deref(),
        Some("thread-1"),
        "its conversation stays to be read"
    );
    assert!(
        handle.assign(one, ada).await.is_err(),
        "an agent that ended takes no task"
    );
    let bo = handle.add_agent(agent("Bo")).await.expect("another agent");
    handle.assign(one, bo).await.expect("assigned to the next");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    let calls = bench.spaces.calls();
    let ada_try = by(1, 1, 1);
    let bo_try = by(2, 1, 2);
    let kept = calls
        .iter()
        .position(|call| *call == Call::SetAside(ada_try))
        .expect("the try Ada left is set aside");
    let opened = calls
        .iter()
        .position(|call| *call == Call::Open(bo_try))
        .expect("Bo works on a try of its own");
    assert!(kept < opened, "{calls:?}");
    assert_eq!(
        bench
            .spaces
            .kept(handle.line(), Some("thread/one.t1.try1"), 1, "half.txt"),
        Some("half\n".to_owned()),
        "what Ada did is kept"
    );
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1].name, "Bo");
    assert_eq!(turns[1].thread, None, "Bo starts a conversation of its own");
    assert!(
        turns[1].prompt.starts_with("Task 1: Write x"),
        "{}",
        turns[1].prompt
    );
    assert!(
        turns[1]
            .prompt
            .contains("kept on the branch thread/one.t1.try1"),
        "{}",
        turns[1].prompt
    );
    assert_eq!(status.tasks[0].agent, Some(bo));
    finish(handle, driver).await;
    let mut replayed = bench.replayed();
    replayed.state = status.state;
    assert_eq!(replayed, status, "the log reads back to the same state");
}

#[tokio::test]
async fn a_changed_agent_takes_its_change_at_its_next_turn() {
    let bench = Bench::new();
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let bo = handle.add_agent(agent("Bo")).await.expect("an agent");
    handle
        .change_agent(
            ada,
            AgentChange {
                name: Some("Shots".to_owned()),
                model: Some("other".to_owned()),
                effort: Some(ThinkingLevel::High),
                about: Some("Takes the photographs".to_owned()),
                ..AgentChange::default()
            },
        )
        .await
        .expect("changed");
    let one = handle.add_task(task("Write x", &[])).await.expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    let turns = bench.harness.turns();
    assert_eq!(
        (
            turns[0].name.as_str(),
            turns[0].model.as_str(),
            turns[0].effort
        ),
        ("Shots", "other", ThinkingLevel::High)
    );
    let shots = &status.agents[0];
    assert_eq!(
        (
            shots.name.as_str(),
            shots.model.as_str(),
            shots.about.as_str()
        ),
        ("Shots", "other", "Takes the photographs")
    );
    let renamed = |name: &str| AgentChange {
        name: Some(name.to_owned()),
        ..AgentChange::default()
    };
    assert!(
        handle.change_agent(bo, renamed(" Shots ")).await.is_err(),
        "a name another agent has"
    );
    assert!(
        handle.change_agent(bo, renamed("  ")).await.is_err(),
        "an empty name"
    );
    assert!(
        handle
            .change_agent(AgentId(9), renamed("Cy"))
            .await
            .is_err(),
        "an unknown agent"
    );
    handle.end_agent(bo).await.expect("ended");
    assert!(
        handle.change_agent(bo, renamed("Cy")).await.is_err(),
        "an agent that ended"
    );
    handle
        .add_agent(agent("Bo"))
        .await
        .expect("the name of an agent that ended is free");
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_log_of_another_line_is_refused() {
    let bench = Bench::new();
    let (handle, driver, _heard) = bench.start().await;
    finish(handle, driver).await;
    let (watch, _heard) = mpsc::unbounded();
    let refused = start(
        RunHost {
            harnesses: HashMap::new(),
            workspaces: bench.spaces.clone() as Arc<dyn Workspaces>,
            checker: bench.checks.clone(),
            watcher: Arc::new(Heard(watch)),
        },
        RunStart {
            workspace: bench.workspace.clone(),
            line: "thread/two".to_owned(),
            key: "two".to_owned(),
            session: None,
            log: bench.log.clone(),
            limits: Limits::default(),
        },
    )
    .await;
    assert!(refused.is_err());
}

#[tokio::test]
async fn an_approval_that_falls_due_after_stop_cannot_hold_the_run_open() {
    let bench = Bench::new();
    let (handle, driver, _heard) = bench.start().await;
    handle.stop();
    let answer = handle.inner.ask_person(
        None,
        crate::Question {
            title: "Land this change?".into(),
            detail: None,
            choices: vec!["Land".into(), "Return".into()],
        },
    );
    assert!(handle.status().cards.is_empty());
    assert_eq!(answer.await, None);
    driver.await.expect("stopped");
}
