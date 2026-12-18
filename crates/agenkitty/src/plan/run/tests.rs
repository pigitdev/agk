//! Plan runs end to end, on a temporary git repository, with agk's own
//! harness over the mock provider.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::{PlanRunStatus, RunCard, RunState, TaskRunState, TaskStatus, parse};
use agk::prelude::{Agenkit, ModelRef};
use agk::server::{MockProvider, ToolCall, ToolDecision, ToolEnded, ToolOutcome};
use anyhow::Result;
use futures::future::BoxFuture;
use serde_json::json;
use tokio::sync::mpsc;

use super::agk::{AgkHarness, Runners};
use super::engine::{PlanRun, RunControl, RunHost, RunLock, RunRequest};
use super::log::{RunEvent, RunLog};
use super::{GitWorktrees, SandboxChecker};
use crate::settings::SessionSettings;
use crate::supervisor::{AgentRunOptions, FrameworkRunner};
use agenkitty_run::{
    AgentHarness, AgentReply, AgentTurn, Attempt, Call, CheckJob, CheckRun, Checker, Line,
    MemoryWorkspaces, RunWatcher, TurnEvents, Workspaces,
};

const PLAN: &str = "---
plan: three
state: planning
coordinator:
  model: local/default
  effort: low
workers:
  models: [local/*]
  effort: medium
at_once: 2
answers: not-critical
---

# Three files

## Goal
Write one file per task.

## Tasks

### A · its tasks run at once
- [ ] 1 Write one
  Put one.txt at the root.
- [ ] 2 Write two

### B · starts when A is taken
- [ ] 3 Write three

### C · starts when B is taken
- [ ] 4 Write four
";

const SCRIPT: &str = r#"
await group("A", [
  task(1, "local/default", "low"),
  task(2, "local/default", "low"),
])
await check("test -f one.txt")
await group("B", [task(3, "local/default", "medium")])
await group("C", [task(4, "local/default", "low")])
"#;

/// A repository with one commit and the plan beside it, untracked, and
/// the folder runs keep their worktrees in.
struct Fixture {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    worktrees: PathBuf,
    /// Where agk keeps the plans it trusts.
    trust: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let root = dir.path().canonicalize().expect("the folder resolves");
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".agenkitty/plans")).expect("the plans folder");
    git(&repo, &["init", "--quiet", "--initial-branch", "main"]);
    for (key, value) in [
        ("user.name", "Plan Test"),
        ("user.email", "plan@example.invalid"),
        ("commit.gpgsign", "false"),
    ] {
        git(&repo, &["config", key, value]);
    }
    std::fs::write(repo.join("README.md"), "A test repository.\n").expect("the readme");
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "--quiet", "-m", "init"]);
    std::fs::write(repo.join(".agenkitty/plans/three.md"), PLAN).expect("the plan");
    std::fs::write(repo.join(".agenkitty/plans/three.js"), SCRIPT).expect("the script");
    Fixture {
        _dir: dir,
        worktrees: root.join("data/worktrees"),
        trust: root.join("data/plan-trust.json"),
        repo,
    }
}

/// What the plan's goal check asks, and the coordinator's answer that the
/// goal is met.
const GOAL_CHECK: &str = "Every group of the plan is taken";
const GOAL_MET: &str = r#"{"verdict": "met", "why": "Each task's file is on the branch."}"#;

/// Each task writes its file; task 2 can be made to fail every time.
fn provider(task_two_fails: bool) -> MockProvider {
    let mut provider = MockProvider::new("local")
        .default_text("Done.")
        .on_prompt_text(GOAL_CHECK, GOAL_MET);
    if task_two_fails {
        provider = provider
            .on_prompt_text("Your task, 2:", "FAILED: two.txt is locked")
            .on_prompt_text("attempt at task 2", "FAILED: still locked");
    }
    for (number, name) in [(1, "one"), (2, "two"), (3, "three"), (4, "four")] {
        provider = provider.on_prompt_tool(
            format!("Your task, {number}:"),
            "fs.write",
            json!({"path": format!("{name}.txt"), "content": format!("{name}\n")}),
        );
    }
    provider
}

/// agk's runners over the mock provider, saving threads with the main
/// workspace's sessions.
struct MockRunners {
    provider: MockProvider,
    sessions: PathBuf,
}

impl Runners for MockRunners {
    fn runner<'a>(
        &'a self,
        root: &'a Path,
    ) -> BoxFuture<'a, Result<(FrameworkRunner, AgentRunOptions)>> {
        Box::pin(async move {
            let builder = Agenkit::builder()
                .provider(self.provider.clone())
                .default_model(ModelRef::new("local/default"));
            let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
                builder,
                root,
                &self.sessions,
            )?
            .with_session_settings(SessionSettings {
                registry: Default::default(),
                workspace: root.to_path_buf(),
                models: vec!["local/default".into()],
                default_effort: None,
                thought_summaries: false,
                default_profile: ToolProfile::Auto,
                overrides: Default::default(),
            });
            let options = AgentRunOptions {
                agent_id: "agenkitty".to_owned(),
                model: "local/default".to_owned(),
                system: String::new(),
                prompt: String::new(),
                thread_id: None,
                max_steps_per_turn: 0,
                tool_ids: vec!["fs.read".to_owned(), "fs.write".to_owned()],
            };
            Ok((runner, options))
        })
    }
}

struct Statuses(mpsc::UnboundedSender<PlanRunStatus>);

impl RunWatcher for Statuses {
    fn status(&self, status: &PlanRunStatus) {
        let _ = self.0.send(status.clone());
    }
}

/// Fails the first time it is asked, then passes.
struct FlakyChecker(AtomicUsize);

impl Checker for FlakyChecker {
    fn check<'a>(&'a self, job: CheckJob<'a>) -> BoxFuture<'a, Result<CheckRun>> {
        let first = self.0.fetch_add(1, Ordering::SeqCst) == 0;
        Box::pin(async move {
            std::fs::write(job.log, "not yet\n")?;
            Ok(CheckRun {
                passed: !first,
                ending: if first { "exit 1" } else { "exit 0" }.to_owned(),
            })
        })
    }
}

fn request(fixture: &Fixture, profile: ToolProfile) -> RunRequest {
    RunRequest {
        workspace: fixture.repo.clone(),
        slug: "three".to_owned(),
        session: "session-1".to_owned(),
        profile,
    }
}

fn harness(fixture: &Fixture, task_two_fails: bool) -> Arc<dyn AgentHarness> {
    Arc::new(AgkHarness::new(Arc::new(MockRunners {
        provider: provider(task_two_fails),
        sessions: fixture.repo.join(".agenkitty/sessions"),
    })))
}

/// What the person does with a card: answer it, or pause the plan.
enum Reply {
    Choose(usize),
    Pause,
}

/// Run until the run ends, replying to each card as `reply` says, and
/// return its last state, every card it showed and its lock.
async fn run_to_end(
    fixture: &Fixture,
    request: RunRequest,
    harness: Arc<dyn AgentHarness>,
    checker: Arc<dyn Checker>,
    lock: RunLock,
    reply: impl Fn(&RunCard) -> Reply,
) -> (PlanRunStatus, Vec<RunCard>, RunLock) {
    let workspaces = Arc::new(GitWorktrees::new(Some(fixture.worktrees.clone())));
    run_on(fixture, workspaces, request, harness, checker, lock, reply).await
}

/// [`run_to_end`], with the run's tasks working in `workspaces`.
async fn run_on(
    fixture: &Fixture,
    workspaces: Arc<dyn Workspaces>,
    request: RunRequest,
    harness: Arc<dyn AgentHarness>,
    checker: Arc<dyn Checker>,
    lock: RunLock,
    reply: impl Fn(&RunCard) -> Reply,
) -> (PlanRunStatus, Vec<RunCard>, RunLock) {
    let (sender, mut statuses) = mpsc::unbounded_channel();
    let host = RunHost {
        harness,
        checker,
        watcher: Arc::new(Statuses(sender)),
        workspaces,
        trust: Some(crate::plan::PlanTrust::new(fixture.trust.clone())),
    };
    let (run, control): (PlanRun, RunControl) =
        PlanRun::new(request, host, lock).expect("the run is set up");
    let running = tokio::spawn(run.run());
    let mut cards: Vec<RunCard> = Vec::new();
    while let Some(status) = statuses.recv().await {
        for card in status.cards {
            if cards.iter().any(|seen| seen.id == card.id) {
                continue;
            }
            match reply(&card) {
                Reply::Choose(choice) => control
                    .answer(card.id, choice)
                    .await
                    .expect("the card is answered"),
                Reply::Pause => control.pause(),
            }
            cards.push(card);
        }
    }
    let (status, lock) = running.await.expect("the run ends");
    (status, cards, lock)
}

fn allow_everything(card: &RunCard) -> Reply {
    assert_eq!(
        card.choices,
        ["Allow", "Deny"],
        "an unexpected card: {card:?}"
    );
    Reply::Choose(0)
}

fn plan_text(fixture: &Fixture) -> String {
    std::fs::read_to_string(fixture.repo.join(".agenkitty/plans/three.md")).expect("the plan reads")
}

fn task_starts(fixture: &Fixture, task: u32) -> usize {
    RunLog::new(fixture.repo.join(".agenkitty/plans/three.log.jsonl"))
        .read()
        .expect("the log reads")
        .into_iter()
        .filter(|(_, event)| matches!(event, RunEvent::TaskStarted { task: started, .. } if *started == task))
        .count()
}

#[tokio::test]
async fn a_three_group_plan_runs_to_done_on_its_own_branch() {
    let fixture = fixture();
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Configured),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(
        status
            .tasks
            .iter()
            .all(|task| task.state == TaskRunState::Taken),
        "{status:#?}"
    );
    assert!(
        !cards.is_empty(),
        "writes under the configured profile ask first"
    );

    // One commit per group on the plan's branch; the person's own branch and
    // working tree as they were.
    let log = git(&fixture.repo, &["log", "--format=%s", "plan/three"]);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "Group C: Write four",
            "Group B: Write three",
            "Group A: Write one; Write two",
            "init"
        ]
    );
    for name in ["one", "two", "three", "four"] {
        let shown = git(&fixture.repo, &["show", &format!("plan/three:{name}.txt")]);
        assert_eq!(shown, name);
    }
    assert_eq!(git(&fixture.repo, &["log", "--format=%s", "main"]), "init");
    assert_eq!(
        git(&fixture.repo, &["status", "--porcelain"]),
        "?? .agenkitty/"
    );
    assert_eq!(
        git(&fixture.repo, &["branch", "--list", "plan/three.*"]),
        ""
    );

    // The plan file says how it went, in place.
    let text = plan_text(&fixture);
    let plan = parse(&text).expect("the plan still parses");
    assert_eq!(plan.front_matter.state.to_string(), "done");
    assert_eq!(plan.front_matter.branch.as_deref(), Some("plan/three"));
    assert_eq!(
        plan.front_matter.session.as_deref(),
        Some("session-1"),
        "a plan written by hand belongs to the session that starts it"
    );
    assert!(plan.front_matter.base.is_some());
    assert!(
        plan.groups
            .iter()
            .flat_map(|group| &group.tasks)
            .all(|task| task.status == TaskStatus::Taken)
    );
    assert!(text.contains("Started on plan/three — "), "{text}");
    assert!(
        text.contains("Checked: the goal is met\n  Each task's file is on the branch."),
        "{text}"
    );
    assert!(text.contains("Taken: group A — "), "{text}");
    assert!(text.contains(" Done.\n"), "{text}");
    for task in 1..=4 {
        assert_eq!(task_starts(&fixture, task), 1);
    }
}

#[tokio::test]
async fn a_task_the_coordinator_cant_help_waits_on_a_card_and_can_be_dropped() {
    let fixture = fixture();
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    // The mock coordinator only ever says "Done.", which isn't an answer.
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, true),
        Arc::new(SandboxChecker),
        lock,
        |card| {
            if card.title == "Task 2 needs you" {
                let detail = card.detail.as_deref().unwrap_or_default();
                assert!(detail.starts_with("still locked\n\n"), "{detail}");
                assert!(detail.contains("couldn't look into it"), "{detail}");
                assert_eq!(
                    card.choices,
                    ["Run it again", "Replan", "Drop it", "Stop the plan"]
                );
                Reply::Choose(2)
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.iter().any(|card| card.title == "Task 2 needs you"));
    let two = status
        .tasks
        .iter()
        .find(|task| task.number == 2)
        .expect("task 2");
    assert_eq!(two.state, TaskRunState::Dropped);
    assert_eq!(
        two.effort, "medium",
        "the retry thinks harder, up to the plan's limit"
    );
    assert_eq!(task_starts(&fixture, 2), 2, "one retry, then the card");
    let log = git(&fixture.repo, &["log", "--format=%s", "plan/three"]);
    assert!(log.contains("Group A: Write one\n"), "{log}");
    let files = git(&fixture.repo, &["ls-tree", "--name-only", "plan/three"]);
    assert!(!files.contains("two.txt"), "{files}");
    assert!(plan_text(&fixture).contains("- [-] 2 Write two"));
}

#[tokio::test]
async fn a_paused_plan_carries_on_without_running_its_finished_tasks_again() {
    let fixture = fixture();
    let checker = Arc::new(FlakyChecker(AtomicUsize::new(0)));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, lock) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        checker.clone(),
        lock,
        |card| {
            if card.title.starts_with("The check") {
                Reply::Pause
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    assert_eq!(status.state, RunState::Paused, "{status:#?}");
    assert!(
        cards
            .iter()
            .any(|card| card.title == "The check \"test -f one.txt\" failed")
    );
    assert!(plan_text(&fixture).contains("state: paused"));

    let (status, _, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        checker.clone(),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert_eq!(checker.0.load(Ordering::SeqCst), 2, "the check runs again");
    for task in 1..=4 {
        assert_eq!(task_starts(&fixture, task), 1, "task {task} ran once");
    }
}

#[tokio::test]
async fn a_plan_has_one_run_at_a_time() {
    let fixture = fixture();
    let _held = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let error = RunLock::take(&fixture.repo, "three")
        .err()
        .expect("a second run is refused");
    assert!(
        error.to_string().contains("running in another agk"),
        "{error}"
    );
}

#[tokio::test]
async fn a_blocked_task_waits_on_a_card_without_running_again() {
    let fixture = fixture();
    // Rules match in order, so the block comes before task 2's write.
    let mut provider = MockProvider::new("local")
        .default_text("Done.")
        .on_prompt_text(GOAL_CHECK, GOAL_MET)
        .on_prompt_text(
            "keeps failing",
            "```json\n{\"action\": \"ask\", \"why\": \"Only you can mount the disk.\"}\n```",
        )
        .on_prompt_text(
            "Your task, 2:",
            "BLOCKED: two.txt is on a disk that isn't mounted",
        );
    for (number, name) in [(1, "one"), (3, "three"), (4, "four")] {
        provider = provider.on_prompt_tool(
            format!("Your task, {number}:"),
            "fs.write",
            json!({"path": format!("{name}.txt"), "content": format!("{name}\n")}),
        );
    }
    let harness = Arc::new(AgkHarness::new(Arc::new(MockRunners {
        provider,
        sessions: fixture.repo.join(".agenkitty/sessions"),
    })));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness,
        Arc::new(SandboxChecker),
        lock,
        |card| {
            if card.title == "Task 2 needs you" {
                assert_eq!(
                    card.detail.as_deref(),
                    Some("two.txt is on a disk that isn't mounted\n\nOnly you can mount the disk.")
                );
                Reply::Choose(2)
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.iter().any(|card| card.title == "Task 2 needs you"));
    assert_eq!(task_starts(&fixture, 2), 1, "a block isn't retried");
}

/// Remembers every turn it is asked for and finishes each with no changes;
/// task 2's first turn fails.
#[derive(Default)]
struct Recorder(std::sync::Mutex<Vec<AgentTurn>>);

impl AgentHarness for Recorder {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            let mut turns = self.0.lock().expect("the turns");
            let thread = format!("thread-{}", turns.len());
            events.started(&thread);
            if turn.prompt.contains(GOAL_CHECK) {
                return Ok(AgentReply {
                    thread,
                    text: GOAL_MET.to_owned(),
                    goal: None,
                });
            }
            let first_of_two = turn.prompt.contains("Your task, 2:");
            turns.push(turn);
            Ok(AgentReply {
                thread,
                text: if first_of_two {
                    "FAILED: not yet".to_owned()
                } else {
                    "Done.".to_owned()
                },
                goal: None,
            })
        })
    }
}

#[tokio::test]
async fn a_task_works_toward_its_brief_and_a_retry_thinks_harder() {
    let fixture = fixture();
    let plan = fixture.repo.join(".agenkitty/plans/three.md");
    let text = std::fs::read_to_string(&plan).expect("the plan");
    std::fs::write(
        &plan,
        text.replace(
            "  Put one.txt at the root.\n",
            "  Put one.txt at the root. Done when one.txt\n  exists.\n",
        ),
    )
    .expect("the plan is written");
    let recorder = Arc::new(Recorder::default());
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        recorder.clone(),
        Arc::new(FlakyChecker(AtomicUsize::new(1))),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    let turns = recorder.0.lock().expect("the turns");
    let three = turns
        .iter()
        .find(|turn| turn.prompt.contains("Your task, 3:"))
        .expect("task 3 ran");
    assert!(
        three
            .prompt
            .contains("What the tasks before yours reported:\n- Task 1, Write one: Done.\n"),
        "an earlier task's report reaches it: {}",
        three.prompt
    );
    let one = turns
        .iter()
        .find(|turn| turn.prompt.contains("Your task, 1:"))
        .expect("task 1 ran");
    assert_eq!(one.goal.as_deref(), Some("Done when one.txt exists."));
    let two: Vec<_> = turns
        .iter()
        .filter(|turn| {
            turn.prompt.contains("Your task, 2:") || turn.prompt.contains("attempt at task 2")
        })
        .collect();
    assert_eq!(two.len(), 2, "{turns:#?}");
    assert_eq!(two[0].effort, agk_core::ThinkingLevel::Low);
    assert_eq!(two[1].effort, agk_core::ThinkingLevel::Medium);
    assert_eq!(two[1].goal, None, "task 2's brief says no end");
}

#[tokio::test]
async fn a_failed_check_goes_to_an_agent_to_fix_before_the_person() {
    let fixture = fixture();
    // The goal checker reads the fixer's work and finds the check passes.
    let provider = MockProvider::new("local")
        .on_prompt_text(GOAL_CHECK, GOAL_MET)
        .on_prompt_structured(
            "Conversation:",
            json!({"verdict": "met", "reason": "It passes now", "next": ""}),
        )
        .default_text("Done.");
    let mut provider = provider;
    for (number, name) in [(1, "one"), (2, "two"), (3, "three"), (4, "four")] {
        provider = provider.on_prompt_tool(
            format!("Your task, {number}:"),
            "fs.write",
            json!({"path": format!("{name}.txt"), "content": format!("{name}\n")}),
        );
    }
    let harness = Arc::new(AgkHarness::new(Arc::new(MockRunners {
        provider,
        sessions: fixture.repo.join(".agenkitty/sessions"),
    })));
    let checker = Arc::new(FlakyChecker(AtomicUsize::new(0)));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness,
        checker.clone(),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(
        !cards.iter().any(|card| card.title.starts_with("The check")),
        "{cards:#?}"
    );
    assert_eq!(checker.0.load(Ordering::SeqCst), 2, "fixed, then run again");
    let fixed = RunLog::new(fixture.repo.join(".agenkitty/plans/three.log.jsonl"))
        .read()
        .expect("the log reads")
        .into_iter()
        .any(|(_, event)| matches!(event, RunEvent::CheckFixed { step: 1, .. }));
    assert!(fixed, "the fix is in the log");
    let fixer = status.steps.iter().find_map(|step| match step {
        agenkitty_core::plan::RunStep::Check { fixer, .. } => fixer.clone(),
        agenkitty_core::plan::RunStep::Group { .. } => None,
    });
    assert!(
        fixer.is_some(),
        "the fixer's thread is kept for its transcript"
    );
    let text = plan_text(&fixture);
    assert!(
        text.contains("Failed: the check `test -f one.txt`\n  An agent works on a fix."),
        "{text}"
    );
    assert!(
        text.contains("Taken: a fix for the check `test -f one.txt` — no changes"),
        "{text}"
    );
}

#[tokio::test]
async fn a_workers_thread_reads_back_from_the_session_that_ran_the_plan() {
    let fixture = fixture();
    let runners = MockRunners {
        provider: provider(false),
        sessions: fixture.repo.join(".agenkitty/sessions"),
    };
    let (runner, mut options) = runners.runner(&fixture.repo).await.expect("a runner");
    options.prompt = "plan it".to_owned();
    let session = runner.create_session(&options).await.expect("the session");
    let mut request = request(&fixture, ToolProfile::Auto);
    request.session = session.clone();
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, _) = run_to_end(
        &fixture,
        request,
        Arc::new(AgkHarness::new(Arc::new(runners))),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    let thread = status.tasks[0].thread.clone().expect("task 1's thread");
    let (history, _) = runner
        .agent_replay(&thread)
        .await
        .expect("its thread reads");
    assert!(
        history
            .iter()
            .any(|message| message.text().contains("Your task, 1:")),
        "{history:#?}"
    );
    // The session's own thread is no agent's.
    assert!(runner.agent_replay(&session).await.is_err());
}

/// Finishes each turn with no changes; task 2 says nothing either.
struct Silent;

impl AgentHarness for Silent {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            events.started("thread");
            let silent = turn.prompt.contains("task 2") || turn.prompt.contains("task, 2:");
            Ok(AgentReply {
                thread: "thread".to_owned(),
                text: if turn.prompt.contains(GOAL_CHECK) {
                    GOAL_MET.to_owned()
                } else if silent {
                    String::new()
                } else {
                    "Done.".to_owned()
                },
                goal: None,
            })
        })
    }
}

#[tokio::test]
async fn an_agent_that_ends_saying_and_changing_nothing_did_not_do_its_task() {
    let fixture = fixture();
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (_, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        Arc::new(Silent),
        Arc::new(FlakyChecker(AtomicUsize::new(1))),
        lock,
        |card| {
            if card.title == "Task 2 needs you" {
                Reply::Choose(2)
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    let card = cards
        .iter()
        .find(|card| card.title == "Task 2 needs you")
        .expect("task 2 waits on the person");
    assert!(
        card.detail.as_deref().is_some_and(
            |detail| detail.starts_with("Its agent ended with no reply and no changes")
        ),
        "{card:?}"
    );
}

/// Task 2 fails until its brief says to copy one.txt; tasks 1, 3 and 4
/// write their files. `rules` come first, so they answer before task 2's
/// failure does.
fn provider_with(rules: &[(&str, &str)]) -> MockProvider {
    // The coordinator's briefs say when a task is done, so its goal is
    // checked. The check quotes the task, so it answers first.
    let mut provider = MockProvider::new("local")
        .default_text("Done.")
        .on_prompt_text(GOAL_CHECK, GOAL_MET)
        .on_prompt_structured(
            "\n\nConversation:\n",
            json!({"verdict": "met", "reason": "two.txt is there"}),
        );
    for (prompt, reply) in rules {
        provider = provider.on_prompt_text(*prompt, *reply);
    }
    provider = provider
        .on_prompt_tool(
            "Copy one.txt to two.txt.",
            "fs.write",
            json!({"path": "two.txt", "content": "two\n"}),
        )
        .on_prompt_text("Your task, 2:", "FAILED: two.txt is locked")
        .on_prompt_text("attempt at task 2", "FAILED: still locked");
    for (number, name) in [(1, "one"), (3, "three"), (4, "four")] {
        provider = provider.on_prompt_tool(
            format!("Your task, {number}:"),
            "fs.write",
            json!({"path": format!("{name}.txt"), "content": format!("{name}\n")}),
        );
    }
    provider
}

fn harness_with(fixture: &Fixture, provider: MockProvider) -> Arc<dyn AgentHarness> {
    Arc::new(AgkHarness::new(Arc::new(MockRunners {
        provider,
        sessions: fixture.repo.join(".agenkitty/sessions"),
    })))
}

fn events(fixture: &Fixture) -> Vec<RunEvent> {
    RunLog::new(fixture.repo.join(".agenkitty/plans/three.log.jsonl"))
        .read()
        .expect("the log reads")
        .into_iter()
        .map(|(_, event)| event)
        .collect()
}

#[tokio::test]
async fn a_task_that_keeps_failing_runs_again_as_the_coordinator_changes_it() {
    let fixture = fixture();
    let retry = "Its file is locked.\n```json\n{\"action\": \"retry\", \"why\": \"two.txt is \
                 locked, so copy one.txt instead.\", \"model\": \"local/default\", \"effort\": \
                 \"low\", \"brief\": [\"Copy one.txt to two.txt.\", \"Done when two.txt is \
                 there.\"]}\n```";
    let harness = harness_with(&fixture, provider_with(&[("keeps failing", retry)]));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness,
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.is_empty(), "nothing waited on the person: {cards:?}");
    assert_eq!(
        task_starts(&fixture, 2),
        3,
        "a retry, then the changed task"
    );
    assert!(events(&fixture).iter().any(|event| matches!(
        event,
        RunEvent::Recovered { task: 2, model, .. } if model == "local/default"
    )));
    assert_eq!(
        git(&fixture.repo, &["show", "plan/three:two.txt"]),
        "two",
        "the changed task's work is taken"
    );
    assert!(
        plan_text(&fixture).contains("Learned: task 2 runs again — "),
        "{}",
        plan_text(&fixture)
    );
}

#[tokio::test]
async fn a_task_the_coordinator_cant_fix_gets_a_new_plan_to_read_before_it_carries_on() {
    let fixture = fixture();
    let replanned = PLAN.replace(
        "- [ ] 2 Write two\n",
        "- [ ] 2 Write two\n  Copy one.txt to two.txt.\n  Done when two.txt is there.\n",
    );
    let answer = format!(
        "Why: Task 2 copies one.txt, which isn't locked.\n```markdown\n{replanned}```\n```js\n{SCRIPT}```"
    );
    let rules = [
        ("Rewrite the plan's tasks", answer.as_str()),
        (
            "keeps failing",
            "{\"action\": \"replan\", \"why\": \"Writing two.txt can't work.\"}",
        ),
    ];
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, lock) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness_with(&fixture, provider_with(&rules)),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    // The plan answers only what isn't critical, so the person reads the
    // new plan first.
    assert_eq!(status.state, RunState::Paused, "{status:#?}");
    assert!(cards.is_empty(), "{cards:?}");
    let note = status.note.clone().unwrap_or_default();
    assert!(note.starts_with("Replanned after task 2 failed"), "{note}");
    let text = plan_text(&fixture);
    assert!(text.contains("  Copy one.txt to two.txt."), "{text}");
    assert!(
        text.contains("Learned: the tasks changed after task 2 failed"),
        "{text}"
    );
    assert!(
        crate::plan::PlanTrust::new(fixture.trust.clone())
            .is_trusted(&fixture.repo, "three")
            .expect("the trust store reads"),
        "the coordinator's plan stays trusted"
    );
    // While it waits, the state says why, from the log alone.
    let idle = super::idle_status(&fixture.repo, "three")
        .expect("the log reads")
        .expect("the plan ran");
    assert_eq!(idle.note, status.note);

    let (status, _, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness_with(&fixture, provider_with(&rules)),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert_eq!(status.note, None);
    assert_eq!(git(&fixture.repo, &["show", "plan/three:two.txt"]), "two");
    assert_eq!(task_starts(&fixture, 1), 1, "finished work stays");
}

/// Says when each turn starts, and never finishes it.
struct Hanging(mpsc::UnboundedSender<()>);

impl AgentHarness for Hanging {
    fn run<'a>(
        &'a self,
        _turn: AgentTurn,
        _events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            let _ = self.0.send(());
            futures::future::pending().await
        })
    }
}

/// Start the plan on agents that never finish, and stop it once group A's
/// two agents work.
async fn stopped_run(fixture: &Fixture) -> (PlanRunStatus, RunLock) {
    let (sender, _statuses) = mpsc::unbounded_channel();
    let (started, mut starts) = mpsc::unbounded_channel();
    let host = RunHost {
        harness: Arc::new(Hanging(started)),
        checker: Arc::new(SandboxChecker),
        watcher: Arc::new(Statuses(sender)),
        workspaces: Arc::new(GitWorktrees::new(Some(fixture.worktrees.clone()))),
        trust: None,
    };
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (run, control) =
        PlanRun::new(request(fixture, ToolProfile::Auto), host, lock).expect("the run is set up");
    let running = tokio::spawn(run.run());
    for _ in 0..2 {
        starts.recv().await.expect("an agent starts");
    }
    control.stop();
    running.await.expect("the run ends")
}

#[tokio::test]
async fn stop_ends_a_run_now_and_the_plan_carries_on_later() {
    let fixture = fixture();
    let (status, lock) = stopped_run(&fixture).await;
    assert_eq!(status.state, RunState::Stopped, "{status:#?}");
    assert!(plan_text(&fixture).contains("state: stopped"));
    assert!(matches!(events(&fixture).last(), Some(RunEvent::Stopped)));

    let (status, _, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
}

fn branches(fixture: &Fixture) -> String {
    git(
        &fixture.repo,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
    )
}

#[tokio::test]
async fn deleting_a_plan_takes_its_files_worktrees_and_branches_without_work() {
    let fixture = fixture();
    let (_, lock) = stopped_run(&fixture).await;
    assert!(branches(&fixture).contains("plan/three.t1"));
    let deleted = super::delete::delete(&fixture.repo, "three", lock)
        .await
        .expect("the plan is deleted");
    assert!(deleted.kept.is_empty(), "{deleted:?}");
    assert_eq!(branches(&fixture), "main");
    let plans = fixture.repo.join(".agenkitty/plans");
    assert_eq!(
        std::fs::read_dir(&plans).expect("the folder reads").count(),
        0,
        "every file of the plan is gone"
    );
    assert!(
        !git(&fixture.repo, &["worktree", "list"]).contains("data/worktrees"),
        "its worktrees are gone"
    );
    // Its name is free for a new plan.
    RunLock::take(&fixture.repo, "three").expect("the name is free");
}

#[tokio::test]
async fn deleting_a_plan_keeps_a_branch_with_its_work() {
    let fixture = fixture();
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, lock) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    let deleted = super::delete::delete(&fixture.repo, "three", lock)
        .await
        .expect("the plan is deleted");
    assert_eq!(deleted.kept, ["plan/three"]);
    assert_eq!(branches(&fixture), "main\nplan/three");
    assert!(!fixture.repo.join(".agenkitty/plans/three.md").exists());
}

/// Workers can't start, and the coordinator asked about them never answers.
struct SilentCoordinator(mpsc::UnboundedSender<()>);

impl AgentHarness for SilentCoordinator {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        _events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            if turn.role == crate::plan::COORDINATOR {
                let _ = self.0.send(());
                return futures::future::pending().await;
            }
            Err(agenkitty_run::Unstarted("its model is gone".to_owned()).into())
        })
    }
}

#[tokio::test]
async fn a_pause_lets_go_of_a_coordinator_that_never_answers() {
    let fixture = fixture();
    let (sender, _statuses) = mpsc::unbounded_channel();
    let (asked, mut asks) = mpsc::unbounded_channel();
    let host = RunHost {
        harness: Arc::new(SilentCoordinator(asked)),
        checker: Arc::new(SandboxChecker),
        watcher: Arc::new(Statuses(sender)),
        workspaces: Arc::new(GitWorktrees::new(Some(fixture.worktrees.clone()))),
        trust: None,
    };
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (run, control) =
        PlanRun::new(request(&fixture, ToolProfile::Auto), host, lock).expect("the run is set up");
    let running = tokio::spawn(run.run());
    // An agent that never started goes to the coordinator at once.
    for _ in 0..2 {
        asks.recv().await.expect("the coordinator is asked");
    }
    control.pause();
    let (status, lock) = running.await.expect("the run ends");
    assert_eq!(status.state, RunState::Paused, "{status:#?}");
    for number in [1, 2] {
        let task = status
            .tasks
            .iter()
            .find(|task| task.number == number)
            .expect("the task");
        assert_eq!(
            task.note.as_deref(),
            Some("The coordinator looks at it when the plan carries on"),
            "{task:?}"
        );
    }

    // Carrying on, the coordinator is asked again; this one can't help, so
    // the person runs each task again, from its brief.
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        |card| {
            if card.title.ends_with("needs you") {
                Reply::Choose(0)
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert_eq!(
        cards
            .iter()
            .filter(|card| card.title.ends_with("needs you"))
            .count(),
        2
    );
    assert_eq!(git(&fixture.repo, &["show", "plan/three:one.txt"]), "one");
}

/// Tasks 1 and 2 both write `shared.txt`, so task 2's work conflicts with
/// task 1's when group A is taken.
fn conflicting_provider() -> MockProvider {
    let mut provider = MockProvider::new("local")
        .default_text("Done.")
        .on_prompt_text(GOAL_CHECK, GOAL_MET)
        .on_prompt_tool(
            "Your task, 1:",
            "fs.write",
            json!({"path": "shared.txt", "content": "one\n"}),
        )
        .on_prompt_tool(
            "Your task, 2:",
            "fs.write",
            json!({"path": "shared.txt", "content": "one\ntwo\n"}),
        );
    for (number, name) in [(3, "three"), (4, "four")] {
        provider = provider.on_prompt_tool(
            format!("Your task, {number}:"),
            "fs.write",
            json!({"path": format!("{name}.txt"), "content": format!("{name}\n")}),
        );
    }
    provider
}

#[tokio::test]
async fn a_task_whose_work_conflicts_with_its_group_runs_again_on_top_of_the_rest() {
    let fixture = fixture();
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.js"),
        SCRIPT.replace("await check(\"test -f one.txt\")\n", ""),
    )
    .expect("the script");
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness_with(&fixture, conflicting_provider()),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.is_empty(), "no card asks to drop it: {cards:?}");
    // Task 1's work was taken first, and task 2 ran again on top of it.
    assert_eq!(
        git(&fixture.repo, &["show", "plan/three:shared.txt"]),
        "one\ntwo"
    );
    assert_eq!(task_starts(&fixture, 2), 2);
    let events = events(&fixture);
    assert!(events.iter().any(|event| matches!(
        event,
        RunEvent::GroupPartTaken { group, tasks, .. } if group == "A" && tasks == &[1]
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        RunEvent::TaskSetAside { task: 2, saved: Some(saved), files }
            if saved == "plan/three.t2.try1" && files == &["shared.txt"]
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        RunEvent::GroupTaken { group, tasks, .. } if group == "A" && tasks == &[2]
    )));
    // Its first try stays on a branch of its own.
    assert_eq!(
        git(&fixture.repo, &["show", "plan/three.t2.try1:shared.txt"]),
        "one\ntwo"
    );
    let text = plan_text(&fixture);
    assert!(
        text.contains("Moved: task 2 runs again on top of the rest of group A — "),
        "{text}"
    );
    assert!(
        text.contains("  Its work conflicted with the others' on shared.txt. Its first try is kept on plan/three.t2.try1.\n"),
        "{text}"
    );
}

#[tokio::test]
async fn dropping_a_task_has_the_coordinator_look_at_the_groups_after_it() {
    let fixture = fixture();
    let replanned = PLAN.replace(
        "- [ ] 3 Write three\n",
        "- [ ] 3 Write three\n  Write three.txt without two.txt.\n",
    );
    let answer = format!(
        "Why: Task 3 doesn't need two.txt.\n```markdown\n{replanned}```\n```js\n{SCRIPT}```"
    );
    let rules = [
        ("was dropped, so its work isn't on", answer.as_str()),
        (
            "keeps failing",
            "{\"action\": \"ask\", \"why\": \"Only you can unlock two.txt.\"}",
        ),
    ];
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness_with(&fixture, provider_with(&rules)),
        Arc::new(SandboxChecker),
        lock,
        |card| {
            if card.title == "Task 2 needs you" {
                Reply::Choose(2)
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    // The plan answers only what isn't critical, so the person reads the
    // new plan first.
    assert_eq!(status.state, RunState::Paused, "{status:#?}");
    let note = status.note.clone().unwrap_or_default();
    assert!(
        note.starts_with("Replanned after task 2 was dropped: Task 3 doesn't need two.txt."),
        "{note}"
    );
    assert!(events(&fixture).iter().any(|event| matches!(
        event,
        RunEvent::Replanned {
            task: Some(2),
            kind: super::log::ReplanKind::Dropped,
            ..
        }
    )));
    assert!(plan_text(&fixture).contains("  Write three.txt without two.txt."));
    // A dropped task's branch stays: its work is nowhere else.
    assert_eq!(
        git(&fixture.repo, &["branch", "--list", "plan/three.t2"]),
        "plan/three.t2"
    );
}

#[tokio::test]
async fn a_plan_whose_goal_isnt_met_gets_new_tasks_and_ends_when_it_is() {
    let fixture = fixture();
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.md"),
        PLAN.replace("answers: not-critical", "answers: all"),
    )
    .expect("the plan");
    let replanned = format!(
        "{}\n### D · starts when C is taken\n- [ ] 5 Write five\n",
        PLAN.replace("answers: not-critical", "answers: all")
    );
    let script = format!("{SCRIPT}await group(\"D\", [task(5, \"local/default\", \"low\")])\n");
    let answer =
        format!("Why: five.txt is missing.\n```markdown\n{replanned}```\n```js\n{script}```");
    let not_yet = r#"{"verdict": "not_yet", "why": "Four of five.", "missing": "five.txt"}"#;
    let provider = MockProvider::new("local")
        .default_text("Done.")
        .on_prompt_text("Rewrite the plan's tasks", answer.as_str())
        // The second check reads the note the first one left.
        .on_prompt_text("Checked: the goal isn't met yet", GOAL_MET)
        .on_prompt_text(GOAL_CHECK, not_yet);
    let mut provider = provider;
    for (number, name) in [
        (1, "one"),
        (2, "two"),
        (3, "three"),
        (4, "four"),
        (5, "five"),
    ] {
        provider = provider.on_prompt_tool(
            format!("Your task, {number}:"),
            "fs.write",
            json!({"path": format!("{name}.txt"), "content": format!("{name}\n")}),
        );
    }
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness_with(&fixture, provider),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.is_empty(), "{cards:?}");
    assert_eq!(git(&fixture.repo, &["show", "plan/three:five.txt"]), "five");
    let text = plan_text(&fixture);
    assert!(
        text.contains("Checked: the goal isn't met yet\n  Four of five.\n  five.txt"),
        "{text}"
    );
    assert!(
        text.contains("Learned: the tasks changed: the goal isn't met yet"),
        "{text}"
    );
    assert!(text.contains("Checked: the goal is met"), "{text}");
    assert!(text.contains("- [x] 5 Write five"), "{text}");
}

#[tokio::test]
async fn a_task_on_a_model_the_account_cant_run_moves_to_one_it_can() {
    let fixture = fixture();
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.js"),
        SCRIPT.replace(
            "task(1, \"local/default\", \"low\")",
            "task(1, \"local/gone\", \"low\")",
        ),
    )
    .expect("the script");
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.is_empty(), "{cards:?}");
    assert_eq!(task_starts(&fixture, 1), 1, "it never fails to start");
    let text = plan_text(&fixture);
    assert!(
        text.contains("Moved: task 1 to local/default\n  local/gone can't run for this account."),
        "{text}"
    );
}

/// What a run left in the repository and its log, without what differs from
/// one run to the next: every ref with the tree and subject of each commit
/// on it, then the log's lines with no times, commit or thread ids, or
/// temporary folder.
fn left_behind(fixture: &Fixture) -> String {
    fn plain(value: &mut serde_json::Value, root: &str) {
        match value {
            serde_json::Value::String(text) => {
                if text.len() == 40 && text.chars().all(|c| c.is_ascii_hexdigit()) {
                    *text = "<commit>".to_owned();
                } else if text.contains(root) {
                    *text = text.replace(root, "<root>");
                    // The worktrees' folder is named for a hash of where the
                    // repository is.
                    if let Some(at) = text.find("/repo-") {
                        let key = at + "/repo-".len();
                        text.replace_range(key..(key + 8).min(text.len()), "<key>");
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|item| plain(item, root)),
            serde_json::Value::Object(fields) => {
                fields.remove("at_ms");
                for (key, field) in fields.iter_mut() {
                    if key == "thread" && field.is_string() {
                        *field = json!("<thread>");
                    } else {
                        plain(field, root);
                    }
                }
            }
            _ => {}
        }
    }
    let mut left = String::new();
    for name in git(&fixture.repo, &["for-each-ref", "--format=%(refname)"]).lines() {
        left.push_str(name);
        left.push('\n');
        for commit in git(&fixture.repo, &["log", "--format=%T %s", name]).lines() {
            left.push_str("  ");
            left.push_str(commit);
            left.push('\n');
        }
    }
    left.push_str("The log:\n");
    let root = fixture
        .repo
        .parent()
        .expect("the repository is in a folder")
        .display()
        .to_string();
    let log = std::fs::read_to_string(fixture.repo.join(".agenkitty/plans/three.log.jsonl"))
        .expect("the log reads");
    for line in log.lines() {
        let mut value: serde_json::Value = serde_json::from_str(line).expect("a line reads");
        plain(&mut value, &root);
        left.push_str(&value.to_string());
        left.push('\n');
    }
    left
}

/// One run with a group whose second task conflicts with its first, a check
/// that fails until an agent fixes it, and two groups after: what it leaves
/// in Git and in its log stays the same while the run's Git moves behind
/// its seams.
#[tokio::test]
async fn a_scripted_run_leaves_the_same_refs_commits_and_log() {
    let fixture = fixture();
    // One task at a time, so the log's lines come in one order.
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.md"),
        PLAN.replace("at_once: 2", "at_once: 1"),
    )
    .expect("the plan");
    let provider = conflicting_provider()
        .on_prompt_structured(
            "Conversation:",
            json!({"verdict": "met", "reason": "It passes now", "next": ""}),
        )
        .on_prompt_tool(
            "The check `test -f one.txt` failed",
            "fs.write",
            json!({"path": "one.txt", "content": "one\n"}),
        );
    let checker = Arc::new(FlakyChecker(AtomicUsize::new(0)));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness_with(&fixture, provider),
        checker.clone(),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.is_empty(), "{cards:#?}");
    assert_eq!(checker.0.load(Ordering::SeqCst), 2, "fixed, then run again");
    let left = left_behind(&fixture);
    assert_eq!(left, include_str!("left_behind.txt"), "{left}");
}

/// The plan's line as the answer in memory keeps it.
fn memory_line(fixture: &Fixture) -> Line {
    Line {
        workspace: fixture.repo.clone(),
        name: "plan/three".to_owned(),
        base: "base".to_owned(),
        folder: fixture.worktrees.join("three"),
        log: agenkitty_run::HostLog::discard(),
    }
}

/// The person's repository holds only its own branch and checkout: the run
/// made no branch or worktree of its own.
fn assert_git_untouched(fixture: &Fixture) {
    assert_eq!(
        git(&fixture.repo, &["branch", "--format=%(refname)"]),
        "refs/heads/main"
    );
    assert_eq!(
        git(&fixture.repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_plan_runs_to_done_on_an_answer_that_keeps_its_work_in_memory() {
    let fixture = fixture();
    let memory = Arc::new(MemoryWorkspaces::new(fixture.worktrees.clone()));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_on(
        &fixture,
        memory.clone(),
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.is_empty(), "{cards:#?}");
    assert!(
        status
            .tasks
            .iter()
            .all(|task| task.state == TaskRunState::Taken),
        "{status:#?}"
    );
    let calls = memory.calls();
    assert_eq!(
        calls.first(),
        Some(&Call::Begin {
            name: "plan/three".to_owned()
        })
    );
    assert_eq!(calls.last(), Some(&Call::End));
    let history = memory
        .history(&memory_line(&fixture))
        .await
        .expect("the line has a history");
    let messages: Vec<&str> = history
        .changes
        .lines()
        .filter_map(|change| change.split_once(' ').map(|(_, message)| message))
        .collect();
    assert_eq!(
        messages,
        [
            "Group C: Write four",
            "Group B: Write three",
            "Group A: Write one; Write two",
        ]
    );
    assert_git_untouched(&fixture);
}

#[tokio::test]
async fn on_the_answer_in_memory_a_conflicting_task_runs_again_on_top_of_the_rest() {
    let fixture = fixture();
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.js"),
        SCRIPT.replace("await check(\"test -f one.txt\")\n", ""),
    )
    .expect("the script");
    let memory = Arc::new(MemoryWorkspaces::new(fixture.worktrees.clone()));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_on(
        &fixture,
        memory.clone(),
        request(&fixture, ToolProfile::Auto),
        harness_with(&fixture, conflicting_provider()),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.is_empty(), "{cards:#?}");
    let line = memory_line(&fixture);
    assert_eq!(
        memory
            .kept(&line, Some("plan/three.t2.try1"), 2, "shared.txt")
            .as_deref(),
        Some("one\ntwo\n"),
        "the first try is kept under its name"
    );
    let calls = memory.calls();
    let aside = calls
        .iter()
        .position(|call| *call == Call::SetAside(Attempt { task: 2, number: 1 }))
        .expect("task 2 was set aside");
    assert!(
        calls[aside..].contains(&Call::Open(Attempt { task: 2, number: 2 })),
        "its second try opened after: {calls:?}"
    );
    assert_git_untouched(&fixture);
}

#[tokio::test]
async fn on_the_answer_in_memory_a_failed_check_is_fixed_on_the_line() {
    let fixture = fixture();
    let provider = conflicting_provider()
        .on_prompt_structured(
            "Conversation:",
            json!({"verdict": "met", "reason": "It passes now", "next": ""}),
        )
        .on_prompt_tool(
            "The check `test -f one.txt` failed",
            "fs.write",
            json!({"path": "one.txt", "content": "one\n"}),
        );
    let memory = Arc::new(MemoryWorkspaces::new(fixture.worktrees.clone()));
    let checker = Arc::new(FlakyChecker(AtomicUsize::new(0)));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, _) = run_on(
        &fixture,
        memory.clone(),
        request(&fixture, ToolProfile::Auto),
        harness_with(&fixture, provider),
        checker.clone(),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert_eq!(checker.0.load(Ordering::SeqCst), 2, "fixed, then run again");
    assert!(memory.calls().contains(&Call::KeepFix));
    let history = memory
        .history(&memory_line(&fixture))
        .await
        .expect("the line has a history");
    assert!(
        history.changes.contains(" Fix the check: test -f one.txt"),
        "{history:?}"
    );
    assert_git_untouched(&fixture);
}

/// Runs a worker's turn as three tool batches of one call each, writing down
/// what its agent would see: the prompt's first line, each request to the
/// model, each block's reason, and each batch heard. It answers a
/// coordinator's goal check with the goal met.
struct BatchHarness {
    log: Arc<std::sync::Mutex<Vec<String>>>,
    turns: AtomicUsize,
}

impl BatchHarness {
    fn write(&self, line: String) {
        self.log.lock().expect("the log").push(line);
    }
}

impl AgentHarness for BatchHarness {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            if turn.role != super::WORKER {
                return Ok(AgentReply {
                    thread: "coordinator".to_owned(),
                    text: GOAL_MET.to_owned(),
                    goal: None,
                });
            }
            let number = self.turns.fetch_add(1, Ordering::SeqCst) + 1;
            let thread = format!("worker-{number}");
            events.started(&thread);
            self.write(format!(
                "prompt {}",
                turn.prompt.lines().next().unwrap_or_default()
            ));
            for (batch, tool) in ["fs.write", "process.run", "fs.write"]
                .into_iter()
                .enumerate()
            {
                self.write(format!("request {batch}"));
                let call = ToolCall::new(format!("call-{batch}"), tool, json!({}));
                let outcome = match events.before_tool(&call).await {
                    ToolDecision::Block { reason } => {
                        self.write(format!("blocked: {reason}"));
                        ToolOutcome::Blocked
                    }
                    _ => ToolOutcome::Completed,
                };
                events
                    .tools_ended(&[ToolEnded::new(call, outcome, Vec::new())])
                    .await;
                self.write(format!("heard {batch}"));
            }
            std::fs::write(turn.root.join(format!("work-{number}.txt")), "work\n")?;
            Ok(AgentReply {
                thread,
                text: "Done.".to_owned(),
                goal: None,
            })
        })
    }
}

#[tokio::test]
async fn a_tries_hooks_hear_each_tool_call_and_batch_and_lead_its_prompt() {
    let fixture = fixture();
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.md"),
        PLAN.replace("at_once: 2", "at_once: 1"),
    )
    .expect("the plan");
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.js"),
        SCRIPT.replace("await check(\"test -f one.txt\")\n", ""),
    )
    .expect("the script");
    let memory = Arc::new(
        MemoryWorkspaces::new(fixture.worktrees.clone())
            .blocking("process.run", "Commands don't run in this folder")
            .with_turn_context("Others changed: nothing yet."),
    );
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let harness = Arc::new(BatchHarness {
        log: log.clone(),
        turns: AtomicUsize::new(0),
    });
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, _) = run_on(
        &fixture,
        memory.clone(),
        request(&fixture, ToolProfile::Auto),
        harness,
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    // Each turn: the context first, each batch heard before the next
    // request, and the block's reason where the model would read it.
    let one_turn = [
        "prompt Others changed: nothing yet.",
        "request 0",
        "heard 0",
        "request 1",
        "blocked: Commands don't run in this folder",
        "heard 1",
        "request 2",
        "heard 2",
    ];
    let log = log.lock().expect("the log").clone();
    assert_eq!(log, one_turn.repeat(4), "{log:#?}");
    let first = Attempt { task: 1, number: 1 };
    let calls: Vec<Call> = memory
        .calls()
        .into_iter()
        .filter(|call| match call {
            Call::Open(attempt)
            | Call::TurnContext(attempt)
            | Call::Complete(attempt)
            | Call::BeforeTool { attempt, .. }
            | Call::ToolsEnded { attempt, .. } => *attempt == first,
            _ => false,
        })
        .collect();
    let tools = |tools: &[&str]| tools.iter().map(|tool| (*tool).to_owned()).collect();
    assert_eq!(
        calls,
        [
            Call::Open(first),
            Call::TurnContext(first),
            Call::BeforeTool {
                attempt: first,
                tool: "fs.write".to_owned()
            },
            Call::ToolsEnded {
                attempt: first,
                tools: tools(&["fs.write"])
            },
            Call::BeforeTool {
                attempt: first,
                tool: "process.run".to_owned()
            },
            Call::ToolsEnded {
                attempt: first,
                tools: tools(&["process.run"])
            },
            Call::BeforeTool {
                attempt: first,
                tool: "fs.write".to_owned()
            },
            Call::ToolsEnded {
                attempt: first,
                tools: tools(&["fs.write"])
            },
            Call::Complete(first),
        ]
    );
}

#[tokio::test]
async fn agks_own_harness_hands_a_tries_tool_calls_to_its_answer() {
    let fixture = fixture();
    let memory = Arc::new(MemoryWorkspaces::new(fixture.worktrees.clone()));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, _) = run_on(
        &fixture,
        memory.clone(),
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    let first = Attempt { task: 1, number: 1 };
    let calls = memory.calls();
    let at = |wanted: &Call| calls.iter().position(|call| call == wanted);
    let before = at(&Call::BeforeTool {
        attempt: first,
        tool: "fs.write".to_owned(),
    })
    .expect("task 1's write was heard before it ran");
    let ended = at(&Call::ToolsEnded {
        attempt: first,
        tools: vec!["fs.write".to_owned()],
    })
    .expect("task 1's batch was heard when it ended");
    let completed = at(&Call::Complete(first)).expect("task 1 completed");
    assert!(before < ended && ended < completed, "{calls:#?}");
}

#[tokio::test]
async fn a_call_the_person_refused_never_reaches_the_answer() {
    let fixture = fixture();
    // Nothing gets written, so there is nothing for a check to find.
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.js"),
        SCRIPT.replace("await check(\"test -f one.txt\")\n", ""),
    )
    .expect("the script");
    let memory = Arc::new(MemoryWorkspaces::new(fixture.worktrees.clone()));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_on(
        &fixture,
        memory.clone(),
        request(&fixture, ToolProfile::Configured),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        |card| {
            assert_eq!(
                card.choices,
                ["Allow", "Deny"],
                "an unexpected card: {card:?}"
            );
            Reply::Choose(1)
        },
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(
        !cards.is_empty(),
        "writes under the configured profile ask first"
    );
    assert!(
        !memory
            .calls()
            .iter()
            .any(|call| matches!(call, Call::BeforeTool { .. })),
        "a refused call reached the answer"
    );
}

/// The records the run's log holds, in order.
fn host_records(fixture: &Fixture) -> Vec<agenkitty_run::HostRecord> {
    events(fixture)
        .into_iter()
        .filter_map(|event| match event {
            RunEvent::Host { kind, body } => Some(agenkitty_run::HostRecord { kind, body }),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_answers_records_come_back_to_it_once_when_the_run_starts_again() {
    let fixture = fixture();
    let memory = Arc::new(MemoryWorkspaces::new(fixture.worktrees.clone()).journaling());
    let checker = Arc::new(FlakyChecker(AtomicUsize::new(0)));
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, lock) = run_on(
        &fixture,
        memory.clone(),
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        checker.clone(),
        lock,
        |card| {
            if card.title.starts_with("The check") {
                Reply::Pause
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    assert_eq!(status.state, RunState::Paused, "{status:#?}");
    // A fresh run has nothing to hear, and hears it before its first try.
    let first_start = memory.calls();
    let recovered = |calls: &[Call]| {
        calls
            .iter()
            .filter(|call| matches!(call, Call::Recover(_)))
            .count()
    };
    assert_eq!(recovered(&first_start), 1, "{first_start:#?}");
    let heard = first_start
        .iter()
        .position(|call| *call == Call::Recover(Vec::new()))
        .expect("the fresh run had no records");
    let opened = first_start
        .iter()
        .position(|call| matches!(call, Call::Open(_)))
        .expect("a try opened");
    assert!(heard < opened, "{first_start:#?}");
    let written = host_records(&fixture);
    let mut tasks: Vec<u64> = written
        .iter()
        .map(|record| {
            assert_eq!(record.kind, "opened");
            record.body["task"].as_u64().expect("a task")
        })
        .collect();
    tasks.sort_unstable();
    assert_eq!(tasks, [1, 2], "group A's two tries were written down");

    let (status, _, _) = run_on(
        &fixture,
        memory.clone(),
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        checker,
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    let second_start = memory.calls()[first_start.len()..].to_vec();
    assert_eq!(recovered(&second_start), 1, "{second_start:#?}");
    assert_eq!(
        second_start.first(),
        Some(&Call::Recover(written.clone())),
        "the second start hears the first's records, in order, first"
    );
    // The run went past its records as it read its log back.
    for task in 1..=4 {
        assert_eq!(task_starts(&fixture, task), 1, "task {task} ran once");
    }
    assert_eq!(
        host_records(&fixture).len(),
        4,
        "every try was written down"
    );
}

#[tokio::test]
async fn a_log_from_before_host_records_carries_on_to_the_end() {
    let fixture = fixture();
    let base = git(&fixture.repo, &["rev-parse", "HEAD"]).trim().to_owned();
    git(&fixture.repo, &["branch", "plan/three", &base]);
    let worktrees = fixture.worktrees.join("repo-old/three");
    // As the run wrote it before it kept host records: its line made, then
    // paused before its first task.
    let old = format!(
        concat!(
            "{{\"at_ms\":1,\"base\":\"{base}\",\"branch\":\"plan/three\",\"event\":\"started\",",
            "\"profile\":\"auto\",\"session\":\"session-1\",\"worktrees\":{worktrees}}}\n",
            "{{\"at_ms\":2,\"event\":\"paused\"}}\n",
        ),
        base = base,
        worktrees = serde_json::to_string(&worktrees).expect("a path"),
    );
    std::fs::write(fixture.repo.join(".agenkitty/plans/three.log.jsonl"), old).expect("the log");
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, _, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, false),
        Arc::new(SandboxChecker),
        lock,
        allow_everything,
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    for task in 1..=4 {
        assert_eq!(task_starts(&fixture, task), 1, "task {task} ran once");
    }
    for name in ["one", "two", "three", "four"] {
        let shown = git(&fixture.repo, &["show", &format!("plan/three:{name}.txt")]);
        assert_eq!(shown, name);
    }
    assert!(
        host_records(&fixture).is_empty(),
        "Git's answer keeps no records"
    );
}
