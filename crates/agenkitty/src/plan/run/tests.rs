//! Plan runs end to end, on a temporary git repository, with agk's own
//! harness over the mock provider.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::{PlanRunStatus, RunCard, RunState, TaskRunState, TaskStatus, parse};
use agk::prelude::{Agenkit, ModelRef};
use agk::server::MockProvider;
use anyhow::Result;
use futures::future::BoxFuture;
use serde_json::json;
use tokio::sync::mpsc;

use super::SandboxChecker;
use super::agk::{AgkHarness, Runners};
use super::engine::{PlanRun, RunControl, RunHost, RunLock, RunRequest};
use super::harness::{
    AgentHarness, AgentReply, AgentTurn, CheckJob, CheckRun, Checker, RunWatcher, TurnEvents,
};
use super::log::{RunEvent, RunLog};
use crate::settings::SessionSettings;
use crate::supervisor::{AgentRunOptions, FrameworkRunner};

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
        repo,
    }
}

/// Each task writes its file; task 2 can be made to fail every time.
fn provider(task_two_fails: bool) -> MockProvider {
    let mut provider = MockProvider::new("local").default_text("Done.");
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
    let (sender, mut statuses) = mpsc::unbounded_channel();
    let host = RunHost {
        harness,
        checker,
        watcher: Arc::new(Statuses(sender)),
        worktrees: Some(fixture.worktrees.clone()),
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
    assert!(plan.front_matter.base.is_some());
    assert!(
        plan.groups
            .iter()
            .flat_map(|group| &group.tasks)
            .all(|task| task.status == TaskStatus::Taken)
    );
    assert!(text.contains("Started on plan/three from"), "{text}");
    assert!(text.contains("Taken: group A, "), "{text}");
    assert!(text.contains(" Done.\n"), "{text}");
    for task in 1..=4 {
        assert_eq!(task_starts(&fixture, task), 1);
    }
}

#[tokio::test]
async fn a_task_that_fails_twice_waits_on_a_card_and_can_be_dropped() {
    let fixture = fixture();
    let lock = RunLock::take(&fixture.repo, "three").expect("the plan is free");
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness(&fixture, true),
        Arc::new(SandboxChecker),
        lock,
        |card| {
            if card.title == "Task 2 failed twice" {
                assert_eq!(card.detail.as_deref(), Some("still locked"));
                Reply::Choose(1)
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.iter().any(|card| card.title == "Task 2 failed twice"));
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
            if card.title == "Task 2 is blocked" {
                assert_eq!(
                    card.detail.as_deref(),
                    Some("two.txt is on a disk that isn't mounted")
                );
                Reply::Choose(1)
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.iter().any(|card| card.title == "Task 2 is blocked"));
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
        text.contains("Failed: the check test -f one.txt. An agent works on a fix."),
        "{text}"
    );
    assert!(
        text.contains("Taken: a fix for the check test -f one.txt, no changes."),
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
                text: if silent {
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
            if card.title == "Task 2 failed twice" {
                Reply::Choose(1)
            } else {
                allow_everything(card)
            }
        },
    )
    .await;
    let card = cards
        .iter()
        .find(|card| card.title == "Task 2 failed twice")
        .expect("task 2 waits on the person");
    assert_eq!(
        card.detail.as_deref(),
        Some("Its agent ended with no reply and no changes")
    );
}
