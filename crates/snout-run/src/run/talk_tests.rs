//! Each step waits for a message from the script, including the end of
//! the turn. No clock decides which side of the end a steer reached.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::future::BoxFuture;

use super::tests::{Checks, Heard, agent, landed, task};
use super::*;
use crate::{
    AgentHarness, AgentReply, AgentTurn, LiveTurn, MemoryWorkspaces, TurnEvents, Workspaces,
};

struct Script(mpsc::UnboundedSender<Turn>);

struct Turn {
    turn: AgentTurn,
    events: Arc<dyn TurnEvents>,
    reply: oneshot::Sender<String>,
    offered: mpsc::UnboundedReceiver<(SteerId, String)>,
    aborted: Arc<AtomicBool>,
}

struct Live {
    offered: mpsc::UnboundedSender<(SteerId, String)>,
    reply: Option<oneshot::Receiver<String>>,
    aborted: Arc<AtomicBool>,
}

impl LiveTurn for Live {
    fn steer(&self, id: SteerId, text: &str) -> bool {
        self.offered.unbounded_send((id, text.to_owned())).is_ok() && text != "refuse"
    }

    fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }

    fn finish(&mut self) -> BoxFuture<'static, Result<AgentReply>> {
        let reply = self.reply.take().expect("finish once");
        Box::pin(async move {
            Ok(AgentReply {
                thread: "one".into(),
                text: reply.await?,
                goal: None,
            })
        })
    }
}

impl AgentHarness for Script {
    fn run<'a>(
        &'a self,
        _: AgentTurn,
        _: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async { bail!("Expected start") })
    }

    fn start<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<Box<dyn LiveTurn + 'a>>> {
        Box::pin(async move {
            events.started("one");
            let (send, offered) = mpsc::unbounded();
            let (reply, wait) = oneshot::channel();
            let aborted = Arc::new(AtomicBool::new(false));
            self.0
                .unbounded_send(Turn {
                    turn,
                    events,
                    reply,
                    offered,
                    aborted: aborted.clone(),
                })
                .expect("script");
            Ok(Box::new(Live {
                offered: send,
                reply: Some(wait),
                aborted,
            }) as Box<dyn LiveTurn>)
        })
    }
}

struct Bench {
    dir: tempfile::TempDir,
    host: RunHost,
    start: RunStart,
    turns: mpsc::UnboundedReceiver<Turn>,
    heard: mpsc::UnboundedReceiver<Status>,
}

type Driver = tokio::task::JoinHandle<Result<()>>;

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("folder");
        let workspace = dir.path().join("repo");
        std::fs::create_dir(&workspace).expect("repo");
        let spaces = MemoryWorkspaces::new(dir.path().join("tries")).with_existing_line("line");
        Self::with_spaces(dir, workspace, Arc::new(spaces))
    }

    fn with_spaces(
        dir: tempfile::TempDir,
        workspace: std::path::PathBuf,
        workspaces: Arc<dyn Workspaces>,
    ) -> Self {
        let (send, turns) = mpsc::unbounded();
        let (watch, heard) = mpsc::unbounded();
        let start = RunStart {
            workspace,
            line: "line".into(),
            key: "test".into(),
            session: None,
            log: dir.path().join("run.jsonl"),
            limits: Limits::default(),
        };
        let host = RunHost {
            harnesses: HashMap::from([(
                "scripted".into(),
                Arc::new(Script(send)) as Arc<dyn AgentHarness>,
            )]),
            workspaces,
            checker: Arc::new(Checks::default()),
            watcher: Arc::new(Heard(watch)),
        };
        Self {
            dir,
            host,
            start,
            turns,
            heard,
        }
    }

    async fn resume(&self) -> Result<(RunHandle, Driver)> {
        let (handle, driver) = start(self.host.clone(), self.start.clone()).await?;
        Ok((handle, tokio::spawn(driver)))
    }

    async fn begin(&self) -> Result<(RunHandle, Driver)> {
        let (run, driver) = self.resume().await?;
        let ada = run.add_agent(agent("Ada")).await?;
        assert_eq!(
            run.steer(ada, host("idle"))
                .await
                .unwrap_err()
                .downcast_ref::<SteerRefusal>(),
            Some(&SteerRefusal::Idle)
        );
        let one = run.add_task(task("Write one", &[])).await?;
        run.assign(one, ada).await?;
        Ok((run, driver))
    }

    async fn turn(&mut self) -> Turn {
        self.turns.next().await.expect("a turn")
    }

    async fn until(&mut self, wanted: impl Fn(&Status) -> bool) -> Status {
        loop {
            let status = self.heard.next().await.expect("a run");
            if wanted(&status) {
                return status;
            }
        }
    }
}

fn host(text: &str) -> NewSteer {
    NewSteer {
        text: text.into(),
        by: Steerer::Host { todo: None },
    }
}

#[tokio::test]
async fn only_unread_steers_open_the_next_turn_in_order() -> Result<()> {
    let mut bench = Bench::new();
    let (run, driver) = bench.begin().await?;
    let mut first = bench.turn().await;
    assert_eq!(first.events.assignment(), Some((AgentId(1), TaskId(1))));
    for text in ["read", "refuse", "unread", "too late"] {
        let id = run.steer(AgentId(1), host(text)).await?;
        assert_eq!(first.offered.next().await, Some((id, text.into())));
        match text {
            "read" => first.events.steered(id, Ok(())),
            "unread" => first.events.steered(id, Err("missed".into())),
            _ => {}
        }
    }
    first.reply.send("Done".into()).expect("reply");
    let second = bench.turn().await;
    assert!(
        second
            .turn
            .prompt
            .starts_with("refuse\n\nunread\n\ntoo late\n")
    );
    second.reply.send("BLOCKED: ask".into()).expect("reply");
    bench.until(|s| !s.cards.is_empty()).await;
    run.steer(AgentId(1), host("carry on")).await?;
    assert!(run.status().cards.is_empty());
    let third = bench.turn().await;
    assert!(third.turn.prompt.starts_with("carry on"));
    assert!(!third.turn.prompt.contains("too late"));
    third.reply.send("Done".into()).expect("reply");
    bench.until(landed(1)).await;
    run.stop();
    driver.await??;
    check_cuts(&bench, &run).await
}

#[tokio::test]
async fn a_turn_takes_its_unread_words_before_it_stops_and_aborts_with_its_run() -> Result<()> {
    let mut bench = Bench::new();
    let (run, driver) = bench.begin().await?;
    let first = bench.turn().await;
    run.steer(AgentId(1), host("more")).await?;
    assert_eq!(
        first.events.stopping("").await,
        Stopping::CarryOn("more".into())
    );
    assert!(matches!(
        first.events.stopping("").await,
        Stopping::Check { .. }
    ));
    run.stop();
    driver.await??;
    assert!(first.aborted.load(Ordering::SeqCst));
    Ok(())
}

#[tokio::test]
async fn a_stop_leaves_the_landing_to_finish_freeing_the_agents_folder() -> Result<()> {
    use super::engine::Worker;
    use super::log::{Goal, RunEvent};
    let bench = Bench::new();
    let (run, _driver) = start(bench.host.clone(), bench.start.clone()).await?;
    let agent = run.add_agent(agent("Ada")).await?;
    let task = run.add_task(task("One", &[])).await?;
    run.assign(task, agent).await?;
    run.inner.record(RunEvent::TurnEnded {
        task,
        goal: Goal::Met,
        spent_ms: 0,
    })?;
    run.inner
        .record(RunEvent::Completed { task, commit: None })?;
    run.inner.record(RunEvent::EvalPassed {
        task,
        guarded: false,
    })?;
    run.inner.record(RunEvent::Landed {
        task,
        commit: None,
        files: Vec::new(),
    })?;
    let (abort, _registration) = futures::future::AbortHandle::new_pair();
    run.inner.workers().insert(
        task,
        Worker {
            agent,
            abort: abort.clone(),
        },
    );
    run.stop();
    assert!(!abort.is_aborted());
    Ok(())
}

#[tokio::test]
async fn a_steer_beats_an_old_completion_or_eval_but_comes_too_late_for_landing() -> Result<()> {
    use super::book::Phase;
    use super::log::{Goal, RunEvent};
    for after in 0..3 {
        let bench = Bench::new();
        let (run, _driver) = start(bench.host.clone(), bench.start.clone()).await?;
        let ada = run.add_agent(agent("Ada")).await?;
        let task = run.add_task(task("One", &[])).await?;
        run.assign(task, ada).await?;
        run.inner.record(RunEvent::TurnEnded {
            task,
            goal: Goal::Met,
            spent_ms: 0,
        })?;
        let complete = RunEvent::Completed { task, commit: None };
        let eval = RunEvent::EvalPassed {
            task,
            guarded: false,
        };
        if after >= 1 {
            run.inner.record(complete.clone())?;
        }
        if after == 2 {
            run.inner.record(eval.clone())?;
            let before = run.inner.log.read()?;
            let error = run
                .deliver(ada, "Mia".into(), "Too late".into())
                .await
                .expect_err("landing");
            assert_eq!(error.to_string(), super::steers::LANDING);
            assert_eq!(before, run.inner.log.read()?);
        }
        let steer = run.steer(ada, host("another")).await;
        if after == 2 {
            assert!(steer.expect_err("late").to_string().contains("landing"));
            assert!(matches!(
                run.inner.log.read()?.last(),
                Some(RunEvent::SteerLate { .. })
            ));
        } else {
            steer?;
            if after == 0 {
                run.inner.record(complete)?;
            } else {
                run.inner.record(eval)?;
            }
            assert_eq!(run.inner.book().task(task).expect("one").phase, Phase::Turn);
        }
    }
    Ok(())
}

async fn person(run: &RunHandle, turn: &mut Turn, text: &str) -> Result<SteerId> {
    let id = run
        .steer(
            AgentId(1),
            NewSteer {
                text: text.into(),
                by: Steerer::Person("Mia".into()),
            },
        )
        .await?;
    let (sent, words) = turn.offered.next().await.expect("steer");
    assert_eq!(sent, id);
    assert!(words.starts_with(text));
    turn.events.steered(id, Ok(()));
    Ok(id)
}

#[tokio::test]
async fn a_persons_words_are_an_item_before_the_host_decides_what_they_mean() -> Result<()> {
    let mut bench = Bench::new();
    let (run, driver) = bench.begin().await?;
    let mut first = bench.turn().await;
    let id = person(&run, &mut first, "Add a test").await?;
    let todos = &run.status().tasks[0].todos;
    assert_eq!(todos[0].text, "Add a test");
    assert_eq!(todos[0].state, TodoState::Open);
    assert!(futures::poll!(first.events.stopping("")).is_pending());
    run.absorb(id, Absorbed::Same).await?;
    let id = person(&run, &mut first, "One more").await?;
    run.absorb(id, Absorbed::Conflict).await?;
    assert_eq!(run.status().tasks[0].todos[1].state, TodoState::Held);
    run.absorb(
        id,
        Absorbed::Withdrawn {
            why: "already done".into(),
        },
    )
    .await?;
    assert_eq!(
        run.status().tasks[0].todos[1].state,
        TodoState::Dropped {
            reason: Some("already done".into())
        }
    );
    let id = person(&run, &mut first, "Another task").await?;
    assert_eq!(
        run.absorb(id, Absorbed::NewTask(task("Another", &[])))
            .await?,
        Some(TaskId(2))
    );
    let next = &run.status().tasks[1];
    assert_eq!(next.agent, Some(AgentId(1)));
    assert_eq!(next.todos[0].text, "Another task");
    let id = person(&run, &mut first, "Both").await?;
    run.absorb(
        id,
        Absorbed::GoalChanged {
            goal: "both pass".into(),
            eval: task("Both", &["check"]).eval,
        },
    )
    .await?;
    let (sent, words) = first.offered.next().await.expect("new goal");
    assert!(words.contains("both pass") && words.contains("check"));
    first.events.steered(sent, Ok(()));
    assert_eq!(run.status().tasks[0].goal, "both pass");
    assert_eq!(run.status().tasks[0].todos[3].state, TodoState::Absorbed);
    run.stop();
    driver.await??;
    check_cuts(&bench, &run).await
}

#[tokio::test]
async fn a_rewrite_replaces_only_the_harness_steps_and_shortening_restores_the_list() -> Result<()>
{
    use serde_json::json;
    let mut bench = Bench::new();
    let (run, driver) = bench.begin().await?;
    let mut turn = bench.turn().await;
    let events = &turn.events;
    let given = run
        .todo(TaskId(1), "Test the count".into(), Basis::Reversible)
        .await?;
    let (notice, text) = turn.offered.next().await.expect("notice");
    assert!(text.contains("Test the count"));
    events.steered(notice, Ok(()));
    let step = |text: &str| OwnStep {
        text: text.into(),
        state: TodoState::Doing,
    };
    events.own_steps(&[step("Old"), step("Gone")]);
    events.own_steps(&[step("New")]);
    for expected in ["2  Old", "4  New"] {
        let (id, text) = turn.offered.next().await.expect("step numbers");
        assert!(text.contains(expected), "{text}");
        events.steered(id, Ok(()));
    }
    let list = &run.status().tasks[0].todos;
    assert_eq!(list[0].id, given);
    assert_eq!(list[1].state, TodoState::Dropped { reason: None });
    assert_eq!(list[2].state, TodoState::Dropped { reason: None });
    assert_eq!(list[3].id, TodoId(4));
    events.compacted();
    let (id, words) = turn.offered.next().await.expect("restored list");
    assert!(words.contains("New") && words.contains("Test the count"));
    events.steered(id, Ok(()));
    assert!(
        events
            .call("todo_drop", &json!({"id":given}))
            .await
            .is_err()
    );
    assert!(
        events
            .call("todo_drop", &json!({"id":given,"reason":"Already tested"}))
            .await
            .is_ok()
    );
    assert!(events.call("todo_done", &json!({"id":4})).await.is_ok());
    assert_eq!(
        events.call("todo_add", &json!({"text":"Read"})).await,
        Ok(json!(5))
    );
    assert!(matches!(events.stopping("").await,Stopping::CarryOn(s) if s.contains("Read")));
    assert!(events.call("todo_start", &json!({"id":5})).await.is_ok());
    assert!(matches!(events.stopping("").await, Stopping::CarryOn(_)));
    assert!(events.call("todo_drop", &json!({"id":5})).await.is_ok());
    assert!(
        matches!(events.stopping("").await,Stopping::Check{todos,..} if todos.contains("Already tested"))
    );
    turn.reply.send("Done".into()).expect("reply");
    bench.until(landed(1)).await;
    assert!(events.call("todo_list", &json!({})).await.is_err());
    run.stop();
    driver.await??;
    check_cuts(&bench, &run).await
}

#[tokio::test]
async fn two_stops_without_progress_give_the_person_a_card() -> Result<()> {
    let mut bench = Bench::new();
    let (run, driver) = bench.begin().await?;
    let turn = bench.turn().await;
    turn.events
        .call("todo_add", &serde_json::json!({"text":"Missing"}))
        .await
        .expect("an item");
    assert!(matches!(
        turn.events.stopping("").await,
        Stopping::CarryOn(_)
    ));
    std::fs::write(turn.turn.root.join("new"), "change")?;
    assert!(matches!(
        turn.events.stopping("").await,
        Stopping::CarryOn(_)
    ));
    assert!(run.status().cards.is_empty());
    std::fs::write(turn.turn.root.join("new"), "another change")?;
    assert!(matches!(
        turn.events.stopping("").await,
        Stopping::CarryOn(_)
    ));
    assert!(
        turn.events
            .call("todo_list", &serde_json::json!({}))
            .await
            .is_ok()
    );
    turn.events.stopping("").await;
    let status = bench.until(|s| !s.cards.is_empty()).await;
    assert!(
        status.cards[0]
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("Missing"))
    );
    run.stop();
    driver.await??;
    check_cuts(&bench, &run).await
}

#[tokio::test]
async fn only_a_passing_eval_closes_its_item_and_the_item_lets_the_turn_stop() -> Result<()> {
    let mut bench = Bench::new();
    let checks = Arc::new(Checks::default());
    checks.results("check", &[false, true]);
    bench.host.checker = checks;
    let (run, driver) = bench.resume().await?;
    let ada = run.add_agent(agent("Ada")).await?;
    let one = run.add_task(task("One", &["check"])).await?;
    run.assign(one, ada).await?;
    bench
        .turn()
        .await
        .reply
        .send("First".into())
        .expect("reply");
    let again = bench.turn().await;
    assert!(
        again
            .events
            .call("todo_done", &serde_json::json!({"id":1}))
            .await
            .is_err()
    );
    assert!(
        matches!(again.events.stopping("").await,Stopping::Check{todos,..} if todos.contains("engine closes"))
    );
    again.reply.send("Fixed".into()).expect("reply");
    assert_eq!(
        bench.until(landed(1)).await.tasks[0].todos[0].state,
        TodoState::Done
    );
    run.stop();
    driver.await??;
    check_cuts(&bench, &run).await
}

struct Answers(mpsc::UnboundedSender<(Asked, oneshot::Sender<Answer>)>);

impl Answerer for Answers {
    fn answer<'a>(&'a self, asked: &'a Asked) -> BoxFuture<'a, Option<Answer>> {
        Box::pin(async move {
            let (send, answer) = oneshot::channel();
            self.0.unbounded_send((asked.clone(), send)).ok()?;
            answer.await.ok()
        })
    }
}

#[tokio::test]
async fn a_question_waits_in_its_turn_and_a_restart_brings_the_answer_to_the_next_one() -> Result<()>
{
    use serde_json::json;
    let mut bench = Bench::new();
    let (send, mut questions) = mpsc::unbounded();
    let answers = Arc::new(Answers(send));
    let (run, driver) =
        start_with_answerer(bench.host.clone(), bench.start.clone(), answers.clone()).await?;
    let driver = tokio::spawn(driver);
    let ada = run.add_agent(agent("Ada")).await?;
    let one = run.add_task(task("One", &[])).await?;
    run.assign(one, ada).await?;
    let turn = bench.turn().await;
    let input = json!({"question":"Both?","choices":["Yes","No"],"lean":"Yes, for consistency"});
    for (by, basis) in [
        (AnsweredBy::Rule("always".into()), None),
        (AnsweredBy::Host, None),
        (AnsweredBy::Person("Ada".into()), None),
        (AnsweredBy::Host, Some(Basis::Reversible)),
    ] {
        let mut result = turn.events.call("ask", &input);
        assert!(futures::poll!(&mut result).is_pending());
        let (asked, send) = questions.next().await.expect("question");
        assert!(!asked.turn_gone);
        assert_eq!(asked.thread.as_deref(), Some("one"));
        assert!(run.status().cards.is_empty());
        let adds = basis.is_some().then(|| "Check both".to_string());
        let answer = Answer {
            choice: Some(0),
            text: None,
            by,
            basis,
            adds,
        };
        send.send(answer.clone()).expect("answer");
        if answer.by == AnsweredBy::Host && answer.basis.is_none() {
            assert!(result.await.is_err());
        } else {
            assert_eq!(result.await, Ok(json!(answer)));
        }
    }
    assert_eq!(run.status().tasks[0].todos[0].text, "Check both");
    let mut result = turn.events.call("ask", &input);
    assert!(futures::poll!(&mut result).is_pending());
    let (asked, _) = questions.next().await.expect("question");
    run.stop();
    driver.await??;
    assert!(result.await.is_err());
    let (run, driver) =
        start_with_answerer(bench.host.clone(), bench.start.clone(), answers).await?;
    let driver = tokio::spawn(driver);
    let (again, send) = questions.next().await.expect("question again");
    assert_eq!(
        again,
        Asked {
            turn_gone: true,
            ..asked
        }
    );
    send.send(Answer {
        choice: Some(1),
        text: Some("Only one".into()),
        by: AnsweredBy::Person("Ada".into()),
        basis: None,
        adds: None,
    })
    .expect("answer");
    let next = bench.turn().await;
    assert!(
        next.turn
            .prompt
            .contains("You asked Both? The answer is No Only one"),
        "{}",
        next.turn.prompt
    );
    run.stop();
    driver.await??;
    check_cuts(&bench, &run).await?;
    let replay = super::book::Book::read(run.inner.log.read()?);
    assert!(replay.questions.is_empty());
    assert_eq!(replay.status("line"), run.status());
    Ok(())
}

async fn others(mut bench: Bench) -> Result<()> {
    use serde_json::json;
    let (run, driver) = bench.begin().await?;
    let first = bench.turn().await;
    let ada = run.add_agent(agent("Elle")).await?;
    let two = run.add_task(task("Write two", &[])).await?;
    run.assign(two, ada).await?;
    let second = bench.turn().await;
    std::fs::write(second.turn.root.join("shared file"), "mine\n")?;
    std::fs::write(first.turn.root.join("shared file"), "theirs\n")?;
    first.reply.send("Ready".into()).expect("reply");
    bench.until(landed(1)).await;
    let list = second
        .events
        .call("changes_others", &json!({}))
        .await
        .expect("list");
    assert!(
        list.as_str().is_some_and(
            |text| text.contains("shared file") && text.contains("you changed this file too")
        ),
        "{list}"
    );
    assert_eq!(
        second.events.call("changes_others", &json!({})).await,
        Ok(json!(""))
    );
    run.steer(ada, host("keep going")).await?;
    second.reply.send("Ready".into()).expect("reply");
    let again = bench.turn().await;
    assert!(
        again.turn.prompt.contains("shared file  task 1")
            && again
                .turn
                .prompt
                .contains("landed  you changed this file too"),
        "{}",
        again.turn.prompt
    );
    let diff = again
        .events
        .call("changes_show", &json!({"path":"shared file","task":1}))
        .await
        .expect("diff");
    assert!(
        diff.as_str().is_some_and(|s| s.contains("+theirs")),
        "{diff}"
    );
    for path in ["../shared file", "*", "not listed"] {
        assert!(
            again
                .events
                .call("changes_show", &json!({"path":path,"task":1}))
                .await
                .is_err()
        );
    }
    run.stop();
    driver.await??;
    check_cuts(&bench, &run).await
}

#[tokio::test]
async fn a_turn_sees_the_other_agents_landing_in_memory() -> Result<()> {
    others(Bench::new()).await
}

#[tokio::test]
async fn a_turn_sees_the_other_agents_landing_in_git() -> Result<()> {
    let (dir, repo, folders) = crate::conformance_tests::checkout(true)?;
    crate::git::git(&repo, &["branch", "line"]).await?;
    others(Bench::with_spaces(
        dir,
        repo,
        Arc::new(crate::GitWorktrees::new(Some(folders))),
    ))
    .await
}

/// Restart at every line, even between a decision and the lines it
/// entails. What the restart writes must be exactly the missing suffix,
/// followed by Resumed. A second restart must add only Resumed.
async fn check_cuts(bench: &Bench, run: &RunHandle) -> Result<()> {
    use super::book::Book;
    use super::log::{RunEvent, RunLog};
    let events = run.inner.log.read()?;
    let dir = tempfile::tempdir()?;
    let mut config = bench.start.clone();
    for (i, event) in events.iter().enumerate() {
        if !matches!(
            event,
            RunEvent::Direct { .. }
                | RunEvent::TaskAdded { .. }
                | RunEvent::Steered { .. }
                | RunEvent::SteerRefused { .. }
                | RunEvent::SteerLate { .. }
                | RunEvent::SteerRead { .. }
                | RunEvent::SteerCarried { .. }
                | RunEvent::Absorbed { .. }
                | RunEvent::TodoAdded { .. }
                | RunEvent::TodoMoved { .. }
                | RunEvent::OwnSteps { .. }
                | RunEvent::Asked { .. }
                | RunEvent::Answered { .. }
                | RunEvent::AnswerRefused { .. }
                | RunEvent::Landed { .. }
                | RunEvent::EvalFailed { .. }
                | RunEvent::EvalPassed { .. }
                | RunEvent::SetAside { .. }
        ) {
            continue;
        }
        config.log = dir.path().join(format!("cut-{i}"));
        let log = RunLog::new(config.log.clone());
        for row in &events[..=i] {
            log.add(row)?;
        }
        let (first, driver) = start(bench.host.clone(), config.clone()).await?;
        drop(driver);
        let rows = log.read()?;
        let len = rows.len() - 1;
        assert_eq!(rows[..len], events[..len], "after {event:?}");
        assert_eq!(rows[len], RunEvent::Resumed);
        let mut expected = Book::read(events[..len].iter().cloned());
        assert!(expected.due.is_empty(), "incomplete after {event:?}");
        expected.apply(&RunEvent::Resumed);
        let (second, _) = start(bench.host.clone(), config.clone()).await?;
        assert_eq!(log.read()?.len(), len + 2);
        for handle in [first, second] {
            let book = handle.inner.book();
            assert_eq!(book.status("line"), expected.status("line"));
            assert_eq!(book.steers, expected.steers);
            assert_eq!(book.questions, expected.questions);
            assert_eq!(book.landings, expected.landings);
            assert_eq!(book.waiting(), expected.waiting());
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_run_can_append_after_a_cut_character_or_a_missing_newline() -> Result<()> {
    use super::log::{RunEvent, RunLog};
    let dir = tempfile::tempdir()?;
    let log = RunLog::new(dir.path().join("run"));
    log.add(&RunEvent::Paused)?;
    let original = std::fs::read(log.path())?;
    for tail in [b"".as_slice(), b"\n{\"event\":\"steered\",\"text\":\"\xe2"] {
        let mut bytes = original[..original.len() - 1].to_vec();
        bytes.extend(tail);
        std::fs::write(log.path(), bytes)?;
        assert_eq!(log.read()?, [RunEvent::Paused]);
        log.add(&RunEvent::Resumed)?;
        assert_eq!(log.read()?, [RunEvent::Paused, RunEvent::Resumed]);
    }
    Ok(())
}

struct Notices(mpsc::UnboundedSender<SteerRead>);

impl crate::RunWatcher for Notices {
    fn steer_read(&self, read: &SteerRead) {
        self.0.unbounded_send(read.clone()).expect("a watcher");
    }
}

#[tokio::test]
async fn a_restart_reminds_the_host_once_and_the_goal_check_sees_its_decision() -> Result<()> {
    let mut bench = Bench::new();
    let (send, mut notices) = mpsc::unbounded();
    bench.host.watcher = Arc::new(Notices(send));
    let (run, driver) = bench.begin().await?;
    let mut turn = bench.turn().await;
    let steer = person(&run, &mut turn, "Both").await?;
    let read = notices.next().await.expect("read");
    assert_eq!(read.steer, steer);
    assert_eq!(read.task, TaskId(1));
    assert_eq!(read.text, "Both");
    turn.events.steered(steer, Ok(()));
    run.stop();
    driver.await??;

    let (run, driver) = bench.resume().await?;
    assert_eq!(notices.next().await, Some(read));
    assert!(notices.try_recv().is_err());
    let mut next = bench.turn().await;
    assert_eq!(next.turn.prompt.matches("Both").count(), 1);
    let mut check = next.events.stopping("Done");
    assert!(futures::poll!(&mut check).is_pending());
    run.absorb(
        steer,
        Absorbed::GoalChanged {
            goal: "Both pass".into(),
            eval: Eval::default(),
        },
    )
    .await?;
    let (goal, _) = next.offered.next().await.expect("goal");
    next.events.steered(goal, Ok(()));
    assert!(
        matches!(check.await,Stopping::Check{goal,todos} if goal=="Both pass" && todos.contains("absorbed"))
    );
    run.stop();
    driver.await??;
    Ok(())
}

#[tokio::test]
async fn a_turn_offers_only_the_runs_tools_and_rejects_malformed_calls() -> Result<()> {
    use serde_json::json;
    let mut bench = Bench::new();
    let (run, driver) = bench.begin().await?;
    let turn = bench.turn().await;
    let mut names = Vec::new();
    for tool in &turn.turn.tools {
        names.push(tool.name.as_str());
        assert_eq!(tool.input_schema["type"], "object");
        assert_eq!(tool.input_schema["additionalProperties"], false);
        assert!(!tool.description.is_empty());
    }
    names.sort();
    assert_eq!(
        names,
        [
            "ask",
            "changes_others",
            "changes_show",
            "todo_add",
            "todo_done",
            "todo_drop",
            "todo_list",
            "todo_start"
        ]
    );
    for (tool, input) in [
        ("other", json!({})),
        ("todo_add", json!({"text":"  "})),
        ("todo_start", json!({"id":-1})),
        ("todo_list", json!({"task":2})),
        ("changes_show", json!({"task":0})),
        ("ask", json!(null)),
    ] {
        assert!(turn.events.call(tool, &input).await.is_err());
    }
    assert!(run.status().tasks[0].todos.is_empty());
    run.stop();
    driver.await??;
    Ok(())
}

#[tokio::test]
async fn a_turn_can_read_another_trys_saved_work_only_at_the_paths_it_lists() -> Result<()> {
    use serde_json::json;
    let mut bench = Bench::new();
    let mut spaces =
        MemoryWorkspaces::new(bench.dir.path().join("saved")).with_existing_line("line");
    spaces.saved.push((
        crate::Working {
            attempt: crate::Attempt {
                task: 2,
                number: 1,
                agent: Some(2),
            },
            path: "notes".into(),
            saved_at_ms: 1,
        },
        "Saved after the edit".into(),
    ));
    bench.host.workspaces = Arc::new(spaces);
    let (run, driver) = bench.begin().await?;
    let turn = bench.turn().await;
    assert!(turn.turn.prompt.contains("notes  task 2") && turn.turn.prompt.contains("not landed"));
    let saved = turn
        .events
        .call("changes_show", &json!({"task":2,"path":"notes"}))
        .await;
    assert_eq!(saved, Ok(json!("Saved after the edit")));
    assert!(
        turn.events
            .call("changes_show", &json!({"task":2,"path":"other"}))
            .await
            .is_err()
    );
    run.stop();
    driver.await??;
    Ok(())
}

#[tokio::test]
async fn words_addressed_to_an_agent_add_an_item_without_waiting_for_the_host() -> Result<()> {
    let mut bench = Bench::new();
    let (run, driver) = bench.begin().await?;
    let mut turn = bench.turn().await;
    let id = run
        .steer(
            AgentId(1),
            NewSteer {
                by: Steerer::Direct("Mia".into()),
                text: "Also test it".into(),
            },
        )
        .await?;
    let (sent, words) = turn.offered.next().await.expect("steer");
    assert_eq!(sent, id);
    assert!(words.starts_with("Also test it"));
    turn.events.steered(id, Ok(()));
    assert!(
        matches!(run.status().tasks[0].todos[0].from, TodoFrom::Direct { steer, .. } if steer==id)
    );
    assert!(run.absorb(id, Absorbed::Same).await.is_err());
    assert!(matches!(
        turn.events.stopping("").await,
        Stopping::CarryOn(_)
    ));
    run.stop();
    driver.await??;
    Ok(())
}

fn released(status: &Status) -> bool {
    status
        .agents
        .first()
        .and_then(|a| a.direct.as_ref())
        .is_some_and(|w| !w.held)
}

#[tokio::test]
async fn a_direct_turn_holds_the_agent_and_the_first_try_takes_its_work() -> Result<()> {
    let mut bench = Bench::new();
    let (run, driver) = bench.resume().await?;
    let ada = run.add_agent(agent("Ada")).await?;
    let Delivery::Turn(first) = run.deliver(ada, "Mia".into(), "Write it".into()).await? else {
        bail!("no turn")
    };
    let mut turn = bench.turn().await;
    assert_eq!(turn.events.direct(), Some((ada, first)));
    assert_eq!(turn.events.assignment(), None);
    assert_eq!(turn.turn.prompt, "Write it");
    assert!(turn.turn.goal.is_none());
    assert!(run.status().tasks.is_empty());
    let other = run.add_task(task("Other", &[])).await?;
    assert!(run.assign(other, ada).await.is_err());
    let Delivery::Steer(id) = run.deliver(ada, "Mia".into(), "More".into()).await? else {
        bail!("no steer")
    };
    assert_eq!(turn.offered.next().await, Some((id, "More".into())));
    turn.events.steered(id, Ok(()));
    let path = turn.turn.root.join("file");
    std::fs::write(&path, "one")?;
    turn.reply.send("Ready".into()).expect("reply");
    let status = bench.until(released).await;
    let w = status.agents[0].direct.as_ref().expect("direct");
    assert!(w.turns[0].steers[0].read);
    assert!(run.direct_changes(w.attempt, first).await?.contains("file"));
    let task = run.hand_over(w.attempt, first, task("Try it", &[])).await?;
    let next = bench.turn().await;
    assert_eq!(next.events.assignment(), Some((ada, task)));
    assert_eq!(std::fs::read_to_string(next.turn.root.join("file"))?, "one");
    assert!(run.status().agents[0].direct.is_none());
    run.stop();
    driver.await??;
    check_cuts(&bench, &run).await
}

#[tokio::test]
async fn a_restart_keeps_a_held_agent_then_its_unlanded_work_and_unread_words() -> Result<()> {
    let mut bench = Bench::new();
    let (run, driver) = bench.resume().await?;
    let ada = run.add_agent(agent("Ada")).await?;
    run.deliver(ada, "Mia".into(), "Start".into()).await?;
    let first = bench.turn().await;
    std::fs::write(first.turn.root.join("file"), "one")?;
    first.events.tools_ended(&[]).await;
    run.stop();
    driver.await??;
    assert!(first.aborted.load(Ordering::SeqCst));
    let (run, driver) = bench.resume().await?;
    let again = bench.turn().await;
    assert_eq!(again.turn.thread.as_deref(), Some("one"));
    assert_eq!(again.turn.prompt, "Start");
    run.deliver(ada, "Mia".into(), "Missed".into()).await?;
    again.reply.send("Ready".into()).expect("reply");
    let last = bench.turn().await;
    assert_eq!(last.turn.prompt, "Missed");
    last.reply.send("Done".into()).expect("reply");
    let status = bench.until(released).await;
    let w = status.agents[0].direct.as_ref().expect("direct");
    assert_eq!(w.turns.len(), 2);
    run.stop();
    driver.await??;
    let (run, driver) = bench.resume().await?;
    assert_eq!(run.status().agents[0].direct.as_ref(), Some(w));
    assert!(
        run.discard_direct(w.attempt, w.turns[0].opening.id)
            .await
            .is_err()
    );
    assert!(
        run.land_direct(w.attempt, w.last_turn().expect("turn"), "One".into())
            .await?
            .is_some()
    );
    assert!(run.status().tasks.is_empty());
    run.deliver(ada, "Mia".into(), "Next".into()).await?;
    let next = bench.turn().await;
    next.reply.send("Done".into()).expect("reply");
    let status = bench
        .until(|s| {
            released(s)
                && s.agents[0]
                    .direct
                    .as_ref()
                    .is_some_and(|d| d.attempt != w.attempt)
        })
        .await;
    let w = status.agents[0].direct.as_ref().expect("direct");
    run.discard_direct(w.attempt, w.last_turn().expect("turn"))
        .await?;
    assert!(run.status().agents[0].direct.is_none());
    run.stop();
    driver.await??;
    Ok(())
}
