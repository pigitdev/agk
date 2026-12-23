//! A plan whose tasks have evals (RFC-129), judged in Snout's own sandbox.

use std::sync::Mutex;

use agenkitty_core::plan::{EvalResult, RunTask};
use agk_core::ThinkingLevel;
use anyhow::{Context as _, ensure};

use super::*;
use crate::plan::run::engine::evals_folder;
use crate::plan::run::log::Progress;

/// Each task writes its file. Task 1's says "wrong" until a turn hears why
/// its eval failed, unless it never learns.
#[derive(Default)]
struct Worker {
    turns: Mutex<Vec<(u32, String, ThinkingLevel)>>,
    never_learns: bool,
}

impl AgentHarness for Worker {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            let done = |text: &str| AgentReply {
                thread: turn.thread.clone().unwrap_or_else(|| "a-thread".to_owned()),
                text: text.to_owned(),
                goal: None,
            };
            if turn.prompt.contains(GOAL_CHECK) {
                return Ok(done(GOAL_MET));
            }
            if turn.prompt.contains("keeps failing") {
                return Ok(done(r#"{"action":"ask","why":"The test may be wrong."}"#));
            }
            let task = (1..=4)
                .find(|number| turn.root.ends_with(format!("t{number}")))
                .with_context(|| format!("whose folder is {}", turn.root.display()))?;
            events.started(&format!("thread-{task}"));
            let name = ["one", "two", "three", "four"][task as usize - 1];
            let told = turn.prompt.contains("Its eval failed");
            let text = match task {
                1 if self.never_learns || !told => "wrong\n",
                _ => "right\n",
            };
            std::fs::write(turn.root.join(format!("{name}.txt")), text)?;
            let heard = (task, turn.prompt.clone(), turn.effort);
            self.turns.lock().expect("the turns").push(heard);
            Ok(done("Done."))
        })
    }
}

impl Worker {
    fn of(&self, task: u32) -> Vec<(String, ThinkingLevel)> {
        let turns = self.turns.lock().expect("the turns");
        turns
            .iter()
            .filter(|(number, ..)| *number == task)
            .map(|(_, prompt, effort)| (prompt.clone(), *effort))
            .collect()
    }
}

/// The plan, with `commands` as task 1's eval.
fn judged_by(commands: &[&str]) -> Fixture {
    let fixture = fixture();
    let evals: String = commands
        .iter()
        .map(|command| format!("  Eval: {command}\n"))
        .collect();
    let plan = plan_text(&fixture).replace(
        "  Put one.txt at the root.\n",
        &format!("  Put one.txt at the root.\n{evals}"),
    );
    std::fs::write(fixture.repo.join(".agenkitty/plans/three.md"), plan).expect("the plan");
    fixture
}

async fn run(
    fixture: &Fixture,
    worker: &Arc<Worker>,
    checker: Arc<dyn Checker>,
    reply: impl Fn(&RunCard) -> Reply,
) -> Result<(PlanRunStatus, Vec<RunCard>, RunLock)> {
    let lock = RunLock::take(&fixture.repo, "three")?;
    let request = request(fixture, ToolProfile::Auto);
    Ok(run_to_end(fixture, request, worker.clone(), checker, lock, reply).await)
}

fn no_card(card: &RunCard) -> Reply {
    panic!("no card: {card:?}")
}

fn one(status: &PlanRunStatus) -> Result<&RunTask> {
    status
        .tasks
        .iter()
        .find(|task| task.number == 1)
        .context("task 1")
}

fn results(task: &RunTask) -> Vec<EvalResult> {
    let eval = task.eval.iter();
    eval.flat_map(|eval| eval.tries.iter().map(|tried| tried.result))
        .collect()
}

#[tokio::test]
async fn a_failed_eval_goes_back_to_its_agent_and_a_second_try_passes() -> Result<()> {
    let fixture = judged_by(&[]);
    // It also tries to write outside its slot. The sandbox leaves /tmp to
    // every command, so the place it tries is beside this test's program.
    let program = std::env::current_exe()?;
    let outside = tempfile::tempdir_in(program.parent().context("its folder")?)?;
    let escape = outside.path().join("escaped");
    let command = format!(
        "touch '{}' 2>/dev/null; test ! -e two.txt && cat one.txt && grep -q right one.txt",
        escape.display()
    );
    let plan = plan_text(&fixture).replace(
        "  Put one.txt at the root.\n",
        &format!("  Put one.txt at the root.\n  Eval: test -f one.txt\n  Eval: {command}\n"),
    );
    std::fs::write(fixture.repo.join(".agenkitty/plans/three.md"), plan)?;

    let worker = Arc::new(Worker::default());
    let (status, _, lock) = run(&fixture, &worker, Arc::new(SandboxChecker), no_card).await?;
    assert_eq!(status.state, RunState::Done, "{:?}", status.error);
    assert!(!escape.exists(), "an eval wrote outside its slot");
    let task = one(&status)?;
    assert_eq!(results(task), [EvalResult::Failed, EvalResult::Passed]);
    assert_eq!(task.attempt, 2);
    let eval = task.eval.as_ref().context("its eval")?;
    assert!(!eval.unchecked && eval.now.is_none());
    assert_ne!(eval.tries[0].commit, eval.tries[1].commit);
    assert_eq!(eval.tries[0].command.as_deref(), Some(command.as_str()));

    let turns = worker.of(1);
    assert_eq!(turns.len(), 2);
    let (retry, effort) = &turns[1];
    assert!(
        retry.contains("ended with exit 1\nThe end of its output:\nwrong"),
        "{retry}"
    );
    assert_eq!(*effort, ThinkingLevel::Medium, "it thinks harder");
    assert_eq!(worker.of(2).len(), 1, "the other task has no eval");

    // The outputs stay to read; the slots give back their room.
    let progress = Progress::read(&RunLog::new(
        fixture.repo.join(".agenkitty/plans/three.log.jsonl"),
    ))?;
    let worktrees = progress.setup.context("the run began")?.worktrees;
    assert!(
        eval.tries[1]
            .logs
            .iter()
            .all(|log| Path::new(log).is_file())
    );
    assert!(!evals_folder(&worktrees).join("slots").exists());

    let root = Some(fixture.worktrees.as_path());
    super::super::delete::delete(&fixture.repo, "three", None, root, lock).await?;
    assert!(!worktrees.exists(), "the plan's folder is gone");
    Ok(())
}

/// No command can run.
struct NoSandbox;

impl Checker for NoSandbox {
    fn check<'a>(&'a self, _: CheckJob<'a>) -> BoxFuture<'a, Result<CheckRun>> {
        Box::pin(async { anyhow::bail!("No space is left on the disk") })
    }
}

#[tokio::test]
async fn an_eval_that_couldnt_run_waits_on_the_person_and_can_be_taken_unchecked() -> Result<()> {
    let fixture = judged_by(&["true"]);
    // The plan's own check needs no shell here.
    let script = SCRIPT.replace("await check(\"test -f one.txt\")\n", "");
    std::fs::write(fixture.repo.join(".agenkitty/plans/three.js"), script)?;
    let asked = AtomicUsize::new(0);
    let worker = Arc::new(Worker::default());
    let (status, cards, _) = run(&fixture, &worker, Arc::new(NoSandbox), |card| {
        assert_eq!(card.title, "Task 1's eval couldn't run");
        assert_eq!(
            card.choices,
            ["Run it again", "Take it unchecked", "Stop the plan"]
        );
        assert!(
            card.detail
                .as_deref()
                .is_some_and(|why| why.contains("No space"))
        );
        Reply::Choose(asked.fetch_add(1, Ordering::SeqCst))
    })
    .await?;
    assert_eq!(status.state, RunState::Done, "{:?}", status.error);
    assert_eq!(cards.len(), 2, "it ran again once");
    assert!(
        one(&status)?
            .eval
            .as_ref()
            .is_some_and(|eval| eval.unchecked)
    );
    assert_eq!(worker.of(1).len(), 1, "its agent did nothing wrong");
    Ok(())
}

#[tokio::test]
async fn work_that_keeps_failing_its_eval_can_be_taken_unchecked() -> Result<()> {
    let fixture = judged_by(&["grep right one.txt"]);
    let worker = Arc::new(Worker {
        never_learns: true,
        ..Worker::default()
    });
    let (status, cards, _) = run(&fixture, &worker, Arc::new(SandboxChecker), |card| {
        assert_eq!(card.choices[3], "Take it unchecked", "{card:?}");
        Reply::Choose(3)
    })
    .await?;
    assert_eq!(status.state, RunState::Done, "{:?}", status.error);
    assert_eq!(cards.len(), 1);
    let task = one(&status)?;
    // The second try changed nothing, so the answer it had still stands.
    assert!(
        results(task)
            .iter()
            .all(|result| *result == EvalResult::Failed)
    );
    assert!(task.eval.as_ref().is_some_and(|eval| eval.unchecked));
    assert_eq!(git(&fixture.repo, &["show", "plan/three:one.txt"]), "wrong");
    Ok(())
}

/// Counts the commands it runs in the sandbox, and holds the first.
struct Held {
    ran: AtomicUsize,
    started: mpsc::UnboundedSender<()>,
}

impl Checker for Held {
    fn check<'a>(&'a self, job: CheckJob<'a>) -> BoxFuture<'a, Result<CheckRun>> {
        Box::pin(async move {
            if job.command == "true" && self.ran.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = self.started.send(());
                return std::future::pending().await;
            }
            SandboxChecker.check(job).await
        })
    }
}

#[tokio::test]
async fn an_eval_cut_off_by_a_stop_runs_when_the_plan_carries_on() -> Result<()> {
    let fixture = judged_by(&["true"]);
    let (started, mut running) = mpsc::unbounded_channel();
    let checker = Arc::new(Held {
        ran: AtomicUsize::new(0),
        started,
    });
    let worker = Arc::new(Worker::default());
    let (sender, mut statuses) = mpsc::unbounded_channel();
    let host = RunHost {
        harness: worker.clone(),
        checker: checker.clone(),
        watcher: Arc::new(Statuses(sender)),
        workspaces: Arc::new(GitWorktrees::new(Some(fixture.worktrees.clone()))),
        trust: None,
        machines: None,
    };
    let lock = RunLock::take(&fixture.repo, "three")?;
    let (going, control) = PlanRun::new(request(&fixture, ToolProfile::Auto), host, lock)?;
    let going = tokio::spawn(going.run());
    running.recv().await.context("the eval began")?;
    loop {
        let status = statuses.recv().await.context("the run went on")?;
        let task = one(&status)?;
        let log = task
            .eval
            .as_ref()
            .and_then(|eval| eval.now.as_ref()?.log.clone());
        if log.is_some() {
            assert_eq!(task.state, TaskRunState::Checking);
            break;
        }
    }
    control.stop();
    let (status, lock) = going.await?;
    assert_eq!(status.state, RunState::Stopped);
    assert_eq!(one(&status)?.state, TaskRunState::Waiting);

    let again = request(&fixture, ToolProfile::Auto);
    let checking = checker.clone();
    let (status, _, _) = run_to_end(&fixture, again, worker.clone(), checking, lock, no_card).await;
    assert_eq!(status.state, RunState::Done, "{:?}", status.error);
    assert_eq!(results(one(&status)?), [EvalResult::Passed]);
    assert_eq!(worker.of(1).len(), 1, "its agent's work was done");
    ensure!(checker.ran.load(Ordering::SeqCst) == 2, "it ran once more");
    Ok(())
}

#[test]
fn a_new_plan_that_changes_or_drops_an_eval_says_so() -> Result<()> {
    let plan = |evals: &str| {
        let brief = "  Put one.txt at the root.\n";
        parse(&PLAN.replace(brief, &format!("{brief}{evals}")))
            .map_err(|error| anyhow::anyhow!("line {}: {}", error.line, error.message))
    };
    let old = plan("  Eval: just one\n")?;
    let weakened = |new: &agenkitty_core::plan::Plan, progress: &Progress| {
        crate::plan::run::engine::weakened(&old, new, progress)
    };
    let fresh = Progress::default();
    assert!(weakened(&old, &fresh).is_empty());
    let more = plan("  Eval: just one\n  Eval: just lint\n")?;
    assert!(
        weakened(&more, &fresh).is_empty(),
        "more to pass is no less"
    );
    assert_eq!(
        weakened(&plan("  Eval: true\n")?, &fresh),
        ["Task 1's eval was `just one` and is `true` now."]
    );
    assert_eq!(
        weakened(&plan("")?, &fresh),
        ["Task 1's eval `just one` is gone."]
    );
    // One that finished has had its eval.
    let done = Progress::from_events(vec![(
        1,
        RunEvent::TaskFinished {
            task: 1,
            commit: None,
            report: None,
            unchecked: false,
        },
    )]);
    assert!(weakened(&plan("")?, &done).is_empty());
    Ok(())
}
