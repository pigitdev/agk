//! A plan whose script sends work to another machine: a stand-in that is a
//! folder of this computer.

use std::sync::Mutex;

use agenkitty_core::plan::{CheckRunState, Moved, RunStep};
use agk_core::ThinkingLevel;
use anyhow::{Context as _, bail, ensure};

use super::*;
use crate::machines::work::tests::TestMachine;
use crate::plan::run::PlanMachines;
use crate::plan::run::log::Progress;

struct Turn {
    task: u32,
    prompt: String,
    effort: ThinkingLevel,
    machine: Option<String>,
}

/// Each task writes its file with a command on the machine it was given,
/// or here when it has none.
#[derive(Default)]
struct Builder {
    turns: Mutex<Vec<Turn>>,
    /// Task 3's first command on a machine makes it stop answering.
    drops: Option<PathBuf>,
    /// Task 3 works on while it is here, until it is stopped.
    stays: bool,
}

impl AgentHarness for Builder {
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
            let task = (1..=4)
                .find(|number| turn.root.ends_with(format!("t{number}")))
                .with_context(|| format!("whose folder is {}", turn.root.display()))?;
            events.started(&format!("thread-{task}"));
            let machine = turn.machine.as_ref().map(|on| on.machine().to_owned());
            self.turns.lock().expect("the turns").push(Turn {
                task,
                prompt: turn.prompt.clone(),
                effort: turn.effort,
                machine,
            });
            let name = ["one", "two", "three", "four"][task as usize - 1];
            match &turn.machine {
                Some(on) => {
                    let log = tempfile::NamedTempFile::new()?;
                    if let Some(down) = self.drops.as_ref().filter(|_| task == 3) {
                        std::fs::write(down, "")?;
                    }
                    let command = format!("echo {name} > {name}.txt; mkdir -p \"$PLAN_CACHE\"");
                    let run = on.run(&command, None, log.path()).await?;
                    ensure!(run.changed, "the file came back");
                }
                None if self.stays && task == 3 => std::future::pending().await,
                None => std::fs::write(turn.root.join(format!("{name}.txt")), name)?,
            }
            Ok(done("Done."))
        })
    }
}

/// The plan, with task 3 and the check on build-box, and the machine.
fn on_build_box(machines: &str) -> Result<(Fixture, TestMachine)> {
    let mut fixture = fixture();
    let root = fixture._dir.path().canonicalize()?;
    let machine = TestMachine::new(&root)?;
    let registry = root.join("machines.toml");
    std::fs::write(
        &registry,
        crate::machines::registry::serialize(&[TestMachine::spec("build-box")])?,
    )?;
    fixture.machines = Some(PlanMachines::new(registry, machine.ssh.clone()));
    let plan =
        plan_text(&fixture).replace("at_once: 2", &format!("at_once: 2\nmachines: {machines}"));
    std::fs::write(fixture.repo.join(".agenkitty/plans/three.md"), plan)?;
    let script = SCRIPT
        .replace(
            r#"task(3, "local/default", "medium")"#,
            r#"task(3, "local/default", "low", { on: "build-box" })"#,
        )
        .replace(
            r#"check("test -f one.txt")"#,
            r#"check("test -f one.txt", { on: "build-box" })"#,
        );
    std::fs::write(fixture.repo.join(".agenkitty/plans/three.js"), script)?;
    Ok((fixture, machine))
}

struct Going {
    control: RunControl,
    statuses: mpsc::UnboundedReceiver<PlanRunStatus>,
    run: tokio::task::JoinHandle<(PlanRunStatus, RunLock)>,
}

fn start(fixture: &Fixture, builder: &Arc<Builder>) -> Result<Going> {
    let (sender, statuses) = mpsc::unbounded_channel();
    let host = RunHost {
        harness: builder.clone(),
        checker: Arc::new(FlakyChecker(AtomicUsize::new(1))),
        watcher: Arc::new(Statuses(sender)),
        workspaces: Arc::new(GitWorktrees::new(Some(fixture.worktrees.clone()))),
        trust: Some(crate::plan::PlanTrust::new(fixture.trust.clone())),
        machines: fixture.machines.clone(),
    };
    let lock = RunLock::take(&fixture.repo, "three").context("the plan is free")?;
    let (run, control) = PlanRun::new(request(fixture, ToolProfile::Auto), host, lock)?;
    Ok(Going {
        control,
        statuses,
        run: tokio::spawn(run.run()),
    })
}

impl Going {
    async fn until(&mut self, holds: impl Fn(&PlanRunStatus) -> bool) -> Result<PlanRunStatus> {
        loop {
            let status = self.statuses.recv().await.context("the run went on")?;
            if holds(&status) {
                return Ok(status);
            }
        }
    }

    async fn done(mut self) -> Result<PlanRunStatus> {
        while let Some(status) = self.statuses.recv().await {
            ensure!(status.cards.is_empty(), "no card: {:?}", status.cards);
        }
        let (status, _) = self.run.await?;
        assert_eq!(status.state, RunState::Done, "{:?}", status.error);
        Ok(status)
    }
}

fn task_three(status: &PlanRunStatus) -> Result<&agenkitty_core::plan::RunTask> {
    status
        .tasks
        .iter()
        .find(|task| task.number == 3)
        .context("task 3")
}

/// The machine each turn of task 3 had.
fn places(builder: &Builder) -> Vec<Option<String>> {
    let turns = builder.turns.lock().expect("the turns");
    turns
        .iter()
        .filter(|turn| turn.task == 3)
        .map(|turn| turn.machine.clone())
        .collect()
}

#[tokio::test]
async fn work_goes_to_its_machine_comes_back_and_leaves_nothing_there() -> Result<()> {
    let (fixture, machine) = on_build_box("[here, build-box]")?;
    let builder = Arc::new(Builder::default());
    let status = start(&fixture, &builder)?.done().await?;

    assert_eq!(places(&builder), [Some("build-box".to_owned())]);
    assert_eq!(task_three(&status)?.machine.as_deref(), Some("build-box"));
    assert_eq!(
        git(&fixture.repo, &["show", "plan/three:three.txt"]),
        "three"
    );
    let RunStep::Check {
        machine: on, state, ..
    } = &status.steps[1]
    else {
        panic!("the check: {:?}", status.steps);
    };
    assert_eq!(on.as_deref(), Some("build-box"));
    assert_eq!(*state, CheckRunState::Passed);
    assert!(plan_text(&fixture).contains("task 3 on build-box"));
    let left: Vec<_> = std::fs::read_dir(machine.home.join("agk work"))?.collect();
    assert!(left.is_empty(), "{left:?}");
    Ok(())
}

#[tokio::test]
async fn a_task_whose_machine_is_gone_runs_here_until_the_person_has_it_wait() -> Result<()> {
    let (fixture, machine) = on_build_box("[here, build-box]")?;
    std::fs::write(&machine.down, "")?;
    let builder = Arc::new(Builder {
        stays: true,
        ..Builder::default()
    });
    let mut going = start(&fixture, &builder)?;
    let status = going
        .until(|status| {
            task_three(status).is_ok_and(|task| task.moved.is_some() && task.thread.is_some())
        })
        .await?;
    let Some(Moved { from, why }) = &task_three(&status)?.moved else {
        bail!("it moved");
    };
    assert_eq!(from, "build-box");
    assert!(why.contains("No route to host"), "{why}");
    assert_eq!(status.machines[0].problem.as_deref(), Some("offline"));
    assert_eq!(status.moved_task().map(|task| task.number), Some(3));

    // It waits while the machine is gone.
    going.control.send_back(3).await?;
    let status = going
        .until(|status| {
            task_three(status)
                .is_ok_and(|task| task.waits_for.is_some() && task.state == TaskRunState::Waiting)
        })
        .await?;
    assert_eq!(status.working(), 0);
    // Asked again, it waits no longer, and the machine answers by then.
    std::fs::remove_file(&machine.down)?;
    going.control.send_back(3).await?;
    let status = going.done().await?;
    assert_eq!(task_three(&status)?.moved, None);
    assert_eq!(places(&builder).last(), Some(&Some("build-box".to_owned())));
    assert!(plan_text(&fixture).contains("task 3 waits for build-box"));
    Ok(())
}

#[tokio::test]
async fn a_machine_that_drops_away_costs_a_try_and_the_next_is_elsewhere() -> Result<()> {
    let (fixture, machine) = on_build_box("[here, build-box]")?;
    let builder = Arc::new(Builder {
        drops: Some(machine.down.clone()),
        ..Builder::default()
    });
    let status = start(&fixture, &builder)?.done().await?;
    assert_eq!(places(&builder), [Some("build-box".to_owned()), None]);
    let moved = task_three(&status)?.moved.clone().context("it moved")?;
    assert_eq!(moved.why, "build-box stopped answering.");
    // The machine failed, not the task: it needs no more thought.
    let turns = builder.turns.lock().expect("the turns");
    let again = turns
        .iter()
        .rfind(|turn| turn.task == 3)
        .context("a turn")?;
    assert!(
        again.prompt.contains("build-box stopped answering"),
        "{}",
        again.prompt
    );
    assert_eq!(again.effort, ThinkingLevel::Low);
    Ok(())
}

#[tokio::test]
async fn work_no_allowed_machine_can_take_waits_on_the_person() -> Result<()> {
    let (fixture, machine) = on_build_box("[build-box]")?;
    std::fs::write(&machine.down, "")?;
    let builder = Arc::new(Builder::default());
    let mut going = start(&fixture, &builder)?;
    // The check comes first, and a task would come to the same.
    let status = going.until(|status| !status.cards.is_empty()).await?;
    let shown = format!("{:?}", status.cards);
    assert!(shown.contains("test -f one.txt"), "{shown}");
    assert!(places(&builder).is_empty());
    std::fs::remove_file(&machine.down)?;
    going.control.answer(status.cards[0].id, 0).await?;
    going.until(|status| status.cards.is_empty()).await?;
    going.done().await?;
    Ok(())
}

#[test]
fn the_log_keeps_where_work_went() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let log = RunLog::new(dir.path().join("log"));
    let place = crate::plan::run::log::Place {
        machine: None,
        from: Some("build-box".to_owned()),
        why: "It is busy.".to_owned(),
    };
    for event in [
        RunEvent::TaskPlaced { task: 3, place },
        RunEvent::TaskWaits {
            task: 3,
            wait: true,
        },
    ] {
        log.add(event)?;
    }
    let progress = Progress::read(&log)?;
    assert!(progress.tasks[&3].wait);
    assert_eq!(progress.tasks[&3].place, None);
    Ok(())
}
