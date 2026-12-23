//! Adding a task to a plan at work, and to one that is paused (RFC-129).

use std::sync::Mutex;
use std::time::Duration;

use agenkitty_core::plan::{ProgressKind, RunStep, TaskDraft};
use anyhow::Context as _;
use tokio::sync::Notify;

use super::*;
use crate::plan::run::PlanRuns;

/// Each task writes a file by its number. Task 1 waits to be let go, and
/// the coordinator answers a wish with the next of `drafts`.
#[derive(Default)]
struct Crew {
    drafts: Mutex<Vec<String>>,
    wishes: Mutex<Vec<String>>,
    go: Notify,
    held: bool,
}

impl Crew {
    fn drafting(held: bool, drafts: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            drafts: Mutex::new(
                drafts
                    .iter()
                    .rev()
                    .map(|draft| (*draft).to_owned())
                    .collect(),
            ),
            held,
            ..Self::default()
        })
    }
}

impl AgentHarness for Crew {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            let done = |text: &str| AgentReply {
                thread: "a-thread".to_owned(),
                text: text.to_owned(),
                goal: None,
            };
            if turn.prompt.contains(GOAL_CHECK) {
                return Ok(done(GOAL_MET));
            }
            let wish = ["The person asks for:", "That answer doesn't work"];
            if wish.iter().any(|asked| turn.prompt.contains(asked)) {
                self.wishes.lock().expect("the wishes").push(turn.prompt);
                let draft = self.drafts.lock().expect("the drafts").pop();
                return Ok(done(&draft.context("a draft too many")?));
            }
            let task = (1..=9)
                .find(|number| turn.root.ends_with(format!("t{number}")))
                .with_context(|| format!("whose folder is {}", turn.root.display()))?;
            events.started(&format!("thread-{task}"));
            if task == 1 && self.held {
                self.go.notified().await;
            }
            std::fs::write(turn.root.join(format!("{task}.txt")), "done\n")?;
            Ok(done("Done."))
        })
    }
}

const JOINS_B: &str = r#"{"action": "add", "title": "Write five", "brief": ["Put 5.txt at the root."],
"done_when": "Done when 5.txt is there.", "evals": ["test -f 5.txt"], "model": "local/default",
"effort": "low", "group": "B", "why": "No task writes it."}"#;

fn own_group() -> String {
    JOINS_B.replace("\"B\"", "\"new\"")
}

struct Passing;

impl Checker for Passing {
    fn check<'a>(&'a self, job: CheckJob<'a>) -> BoxFuture<'a, Result<CheckRun>> {
        Box::pin(async move {
            std::fs::write(job.log, "")?;
            Ok(CheckRun {
                passed: true,
                ending: "exit 0".to_owned(),
            })
        })
    }
}

fn host(fixture: &Fixture, crew: &Arc<Crew>, watcher: Arc<dyn RunWatcher>) -> RunHost {
    RunHost {
        harness: crew.clone(),
        checker: Arc::new(Passing),
        watcher,
        workspaces: Arc::new(GitWorktrees::new(Some(fixture.worktrees.clone()))),
        trust: Some(crate::plan::PlanTrust::new(fixture.trust.clone())),
        machines: None,
    }
}

/// The first state that `wanted` says is it.
async fn until(
    statuses: &mut mpsc::UnboundedReceiver<PlanRunStatus>,
    wanted: impl Fn(&PlanRunStatus) -> bool,
) -> Result<PlanRunStatus> {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status = statuses.recv().await.context("the run is over")?;
            if wanted(&status) {
                return Ok(status);
            }
        }
    })
    .await
    .context("it never came")?
}

fn drafted(status: &PlanRunStatus) -> Option<(u64, Option<TaskDraft>)> {
    let adding = status.adding.as_ref()?;
    Some((adding.card?, adding.draft.clone()))
}

fn group_names(status: &PlanRunStatus) -> Vec<&str> {
    let steps = status.steps.iter();
    steps
        .filter_map(|step| match step {
            RunStep::Group { name, .. } => Some(name.as_str()),
            RunStep::Check { .. } => None,
        })
        .collect()
}

#[tokio::test]
async fn a_task_added_while_a_group_works_runs_later_and_no_agent_restarts() -> Result<()> {
    let fixture = fixture();
    let own = own_group();
    let crew = Crew::drafting(true, &["no JSON here", JOINS_B, &own]);
    let trust = crate::plan::PlanTrust::new(fixture.trust.clone());
    trust.trust(&fixture.repo, "three")?;
    let (sender, mut statuses) = mpsc::unbounded_channel();
    let lock = RunLock::take(&fixture.repo, "three")?;
    let host = host(&fixture, &crew, Arc::new(Statuses(sender)));
    let (run, control) = PlanRun::new(request(&fixture, ToolProfile::Auto), host, lock)?;
    let running = tokio::spawn(run.run());
    until(&mut statuses, |status| {
        status.tasks.iter().any(|task| task.thread.is_some())
    })
    .await?;

    assert!(control.add_task(" ".to_owned(), None).await.is_err());
    control.add_task("write five".to_owned(), None).await?;
    let again = control.add_task("write six".to_owned(), None).await;
    assert!(again.is_err(), "one task is added at a time");
    let status = until(&mut statuses, |status| drafted(status).is_some()).await?;
    let (card, draft) = drafted(&status).context("the draft")?;
    let draft = draft.context("a task")?;
    assert_eq!((draft.number, draft.group.as_str()), (5, "B"));
    assert_eq!(draft.runs, "in group B");
    // Only groups that haven't started are offered.
    let wish = crew.wishes.lock().expect("the wishes")[0].clone();
    assert!(wish.contains("(B, C)"), "{wish}");

    // Other words change the draft, which isn't in the plan yet.
    control.answer(card, 1).await?;
    assert!(!plan_text(&fixture).contains("Write five"));
    let words = "in a group of its own".to_owned();
    control.add_task(words, Some(draft)).await?;
    let status = until(&mut statuses, |status| {
        drafted(status).is_some_and(|(new, _)| new != card)
    })
    .await?;
    let wish = crew.wishes.lock().expect("the wishes").last().cloned();
    assert!(wish.is_some_and(|wish| wish.contains("Eval: test -f 5.txt")));
    let (card, draft) = drafted(&status).context("the draft")?;
    let runs = draft.context("a task")?.runs;
    assert_eq!(runs, "in a new group D, after C is taken");
    control.answer(card, 0).await?;
    let status = until(&mut statuses, |status| status.tasks.len() == 5).await?;
    assert_eq!(group_names(&status), ["A", "B", "C", "D"]);
    assert!(trust.is_trusted(&fixture.repo, "three")?);

    crew.go.notify_one();
    let (status, _) = running.await?;
    assert_eq!(status.state, RunState::Done, "{:?}", status.error);
    let own = status.tasks.iter().find(|task| task.number == 5);
    let own = own.context("task 5")?;
    assert_eq!((own.state, own.group.as_str()), (TaskRunState::Taken, "D"));
    assert!(own.eval.as_ref().is_some_and(|eval| eval.tries.len() == 1));
    for task in 1..=5 {
        assert_eq!(task_starts(&fixture, task), 1, "task {task}");
        git(
            &fixture.repo,
            &["cat-file", "-e", &format!("plan/three:{task}.txt")],
        );
    }
    let plan = parse(&plan_text(&fixture)).map_err(anyhow::Error::msg)?;
    let mut notes = plan.progress.iter();
    assert!(
        notes.any(|note| note.kind == ProgressKind::Added),
        "{plan:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_paused_plan_takes_a_task_and_can_carry_on_while_one_is_drafted() -> Result<()> {
    let fixture = fixture();
    let crew = Crew::drafting(
        true,
        &[
            r#"{"action": "covered", "task": 4, "why": "It writes that."}"#,
            JOINS_B,
            &own_group().replace("five", "six").replace("5.txt", "6.txt"),
        ],
    );
    let runs = PlanRuns::default();
    let mut statuses = runs.listen();
    let asked = || request(&fixture, ToolProfile::Auto);
    let hosted = |watcher| host(&fixture, &crew, watcher);
    let slug = "three";
    // A plan that never started has no run to add to.
    let early = runs.add_task(asked(), "x".to_owned(), None, hosted).await;
    assert!(format!("{:#}", early.expect_err("not started")).contains("hasn't started"));

    runs.start(asked(), hosted)?;
    until(&mut statuses, |status| {
        status.tasks.iter().any(|task| task.thread.is_some())
    })
    .await?;
    let control = runs.control(&fixture.repo, slug).context("it runs")?;
    control.pause();
    crew.go.notify_one();
    let over = |state| move |status: &PlanRunStatus| status.state == state;
    until(&mut statuses, over(RunState::Paused)).await?;
    while runs.is_running(&fixture.repo, slug) {
        tokio::task::yield_now().await;
    }

    // Paused, it says what covers the words, and stays paused.
    runs.add_task(asked(), "write four".to_owned(), None, hosted)
        .await?;
    let status = until(&mut statuses, |status| drafted(status).is_some()).await?;
    assert_eq!(status.state, RunState::Paused);
    assert_eq!(status.cards[0].title, "Task 4 covers that already");
    assert_eq!(status.cards[0].choices, ["Change it", "Drop it"]);
    let control = runs.control(&fixture.repo, slug).context("it drafts")?;
    control.answer(status.cards[0].id, 1).await?;
    while runs.is_running(&fixture.repo, slug) {
        tokio::task::yield_now().await;
    }

    // Adding one keeps it paused too.
    runs.add_task(asked(), "write five".to_owned(), None, hosted)
        .await?;
    let status = until(&mut statuses, |status| drafted(status).is_some()).await?;
    let control = runs.control(&fixture.repo, slug).context("it drafts")?;
    control.answer(status.cards[0].id, 0).await?;
    let status = until(&mut statuses, |status| status.tasks.len() == 5).await?;
    assert_eq!(status.state, RunState::Paused);
    while runs.is_running(&fixture.repo, slug) {
        tokio::task::yield_now().await;
    }
    assert_eq!(task_starts(&fixture, 3), 0);

    // Carried on with a draft open, the draft stays for an answer.
    runs.add_task(asked(), "write six".to_owned(), None, hosted)
        .await?;
    until(&mut statuses, |status| drafted(status).is_some()).await?;
    runs.start(asked(), hosted)?;
    let status = until(&mut statuses, |status| {
        status.state == RunState::Running && drafted(status).is_some() && status.step > 0
    })
    .await?;
    let control = runs.control(&fixture.repo, slug).context("it runs")?;
    let (card, _) = drafted(&status).context("the draft")?;
    control.answer(card, 0).await?;
    let status = until(&mut statuses, |status| status.state.is_over()).await?;
    assert_eq!(status.state, RunState::Done, "{:?}", status.error);
    assert_eq!(status.tasks.len(), 6);
    for task in 1..=6 {
        assert_eq!(task_starts(&fixture, task), 1, "task {task}");
    }
    Ok(())
}
