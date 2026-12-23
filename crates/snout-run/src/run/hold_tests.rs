//! A run its people hold, and tasks that wait for one another.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Result;
use futures::future::BoxFuture;

use super::tests::{Bench, Script, agent, finish, landed, state, task, until};
use super::{AgentId, RunState, Status, TaskChange, TaskId, TaskState};
use crate::harness::{AgentHarness, AgentReply, AgentTurn, GoalOutcome, TurnEvents};

/// Done once the run has had time to do what it would do on its own.
async fn settle(driver: &mut super::tests::Driver) {
    let wait = tokio::time::sleep(Duration::from_millis(300));
    tokio::select! {
        ended = driver => panic!("the run ended: {ended:?}"),
        () = wait => {}
    }
}

#[tokio::test]
async fn a_task_waits_for_the_one_it_names_and_its_agent_takes_the_next_meanwhile() {
    let bench = Bench::new();
    let (gated, open) = Script::gated();
    bench.harness.script(1, gated);
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let bea = handle.add_agent(agent("Bea")).await.expect("an agent");
    let one = handle
        .add_task(task("Hide a zero", &["true"]))
        .await
        .expect("a task");
    let mut photograph = task("Photograph it", &["true"]);
    photograph.after = Some(one);
    let two = handle.add_task(photograph).await.expect("a task");
    let three = handle
        .add_task(task("Label the link", &["true"]))
        .await
        .expect("a task");
    handle.assign(two, bea).await.expect("assigned");
    handle.assign(three, bea).await.expect("assigned");
    handle.assign(one, ada).await.expect("assigned");
    let status = until(&mut driver, &mut heard, landed(3)).await;
    assert_eq!(
        state(&status, 2),
        Some(&TaskState::Queued),
        "1 hasn't landed"
    );
    assert_eq!(status.tasks[1].after, Some(one));
    open.send(()).expect("the turn waits");
    let status = until(&mut driver, &mut heard, landed(2)).await;
    assert!(landed(1)(&status));
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_task_lets_go_of_one_that_was_dropped_and_none_waits_in_a_circle() {
    let bench = Bench::new();
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Hide a zero", &["true"]))
        .await
        .expect("a task");
    let mut second = task("Photograph it", &["true"]);
    second.after = Some(one);
    let two = handle.add_task(second).await.expect("a task");
    let wait = |after| TaskChange {
        after: Some(after),
        ..TaskChange::default()
    };
    for (task, after, why) in [
        (one, two, "Task 2 waits for task 1"),
        (one, one, "A task can't wait for itself"),
        (one, TaskId(9), "There is no task 9 to wait for"),
    ] {
        let refused = handle.change_task(task, wait(Some(after))).await;
        assert_eq!(refused.expect_err("refused").to_string(), why);
    }
    let mut lost = task("Note it", &["true"]);
    lost.after = Some(TaskId(7));
    assert!(handle.add_task(lost).await.is_err());
    handle.assign(two, ada).await.expect("assigned");
    settle(&mut driver).await;
    assert!(bench.harness.turns().is_empty(), "2 waits for 1");
    handle.drop_task(one).await.expect("dropped");
    until(&mut driver, &mut heard, landed(2)).await;
    let refused = handle.change_task(two, wait(None)).await;
    assert!(refused.is_err(), "a landed task is a record");
    finish(handle, driver).await;
}

#[test]
fn a_change_tells_a_field_that_was_cleared_from_one_left_out() {
    let change = TaskChange {
        after: Some(None),
        milestone: Some(Some(2)),
        ..TaskChange::default()
    };
    let line = serde_json::to_string(&change).expect("a line");
    assert_eq!(line, r#"{"milestone":2,"after":null}"#);
    assert_eq!(
        serde_json::from_str::<TaskChange>(&line).expect("reads"),
        change
    );
    let none: TaskChange = serde_json::from_str("{}").expect("reads");
    assert_eq!((none.after, none.milestone), (None, None));
    assert!(!change.says_more());
}

#[tokio::test]
async fn a_held_run_starts_nothing_even_after_a_restart_until_its_people_let_it_go_on() {
    let bench = Bench::new();
    let (handle, mut driver, _heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Hide a zero", &["true"]))
        .await
        .expect("a task");
    handle.hold("Mia").expect("held");
    handle.hold("Lee").expect("held already");
    handle.assign(one, ada).await.expect("assigned");
    settle(&mut driver).await;
    assert!(bench.harness.turns().is_empty());
    let status = handle.status();
    assert_eq!(status.state, RunState::Paused);
    assert_eq!(status.held.expect("held").by, "Mia");
    finish(handle, driver).await;
    let (handle, mut driver, mut heard) = bench.start().await;
    settle(&mut driver).await;
    assert_eq!(
        handle.status().state,
        RunState::Paused,
        "a restart keeps the hold"
    );
    assert!(bench.harness.turns().is_empty());
    handle.go_on("Mia").expect("goes on");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    assert_eq!((status.state, status.held), (RunState::Running, None));
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_landing_waits_out_a_hold_that_came_during_the_turn() {
    let bench = Bench::new();
    let (mut gated, open) = Script::gated();
    gated.writes = vec![("count.txt".into(), "(3)\n".into())];
    bench.harness.script(1, gated);
    let (handle, mut driver, mut heard) = bench.start().await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Hide a zero", &["true"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, |s| {
        state(s, 1) == Some(&TaskState::Working)
    })
    .await;
    handle.hold("You").expect("held");
    open.send(()).expect("the turn waits");
    settle(&mut driver).await;
    assert_eq!(state(&handle.status(), 1), Some(&TaskState::Working));
    assert_eq!(bench.harness.turns().len(), 1);
    handle.go_on("You").expect("goes on");
    until(&mut driver, &mut heard, landed(1)).await;
    assert_eq!(bench.harness.turns().len(), 1, "the turn's work was kept");
    finish(handle, driver).await;
}

#[tokio::test]
async fn a_halted_run_cuts_its_turns_and_each_starts_again_with_its_work() {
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
    let one = handle
        .add_task(task("Hide a zero", &["true"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, |s| {
        state(s, 1) == Some(&TaskState::Working)
    })
    .await;
    handle.halt("You").expect("stopped");
    settle(&mut driver).await;
    let status = handle.status();
    assert_eq!(status.state, RunState::Stopped);
    assert!(status.held.expect("held").stopped);
    assert_eq!(bench.replayed().state, RunState::Stopped);
    handle.go_on("You").expect("goes on");
    until(&mut driver, &mut heard, landed(1)).await;
    let turns = bench.harness.turns();
    assert_eq!(turns.len(), 2);
    assert!(
        turns[1]
            .prompt
            .contains("The run stopped while you worked on task 1")
    );
    finish(handle, driver).await;
}

/// An agent whose harness hears of a hold itself: it says what it was told
/// to carry on with, and how long it worked.
#[derive(Default)]
struct Stops {
    told: Mutex<Vec<String>>,
}

impl AgentHarness for Stops {
    fn run<'a>(
        &'a self,
        _: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            events.started("thread-1");
            let mut hold = events.hold().expect("a run can be held");
            let _ = hold.wait_for(|held| *held).await;
            let _ = hold.wait_for(|held| !held).await;
            let words = events.carry_on();
            self.told
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(words);
            Ok(AgentReply {
                thread: "thread-1".into(),
                text: "Done.".into(),
                goal: Some(GoalOutcome::Met),
            })
        })
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_held_for_hours_hears_the_change_once_and_loses_no_time_of_its_try() {
    let bench = Bench::new();
    let stops = Arc::new(Stops::default());
    let (handle, mut driver, mut heard) = bench.start_on(stops.clone()).await;
    let ada = handle.add_agent(agent("Ada")).await.expect("an agent");
    let one = handle
        .add_task(task("Hide a zero", &["true"]))
        .await
        .expect("a task");
    handle.assign(one, ada).await.expect("assigned");
    until(&mut driver, &mut heard, |s| {
        state(s, 1) == Some(&TaskState::Working) && s.agents[0].thread.is_some()
    })
    .await;
    handle.hold("You").expect("held");
    tokio::select! {
        ended = &mut driver => panic!("the run ended: {ended:?}"),
        () = tokio::time::sleep(Duration::from_secs(5 * 60 * 60)) => {}
    }
    let change = TaskChange {
        sentence: Some("Hide a zero and its brackets".into()),
        ..TaskChange::default()
    };
    handle.change_task(one, change).await.expect("changed");
    handle.go_on("You").expect("goes on");
    let status = until(&mut driver, &mut heard, landed(1)).await;
    assert!(!status.tasks[0].unchecked);
    let told = stops
        .told
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(told.len(), 1, "it heard the change in its turn: {told:?}");
    assert!(told[0].contains("Task 1 changed meanwhile"));
    assert!(told[0].contains("Hide a zero and its brackets"));
    let log = std::fs::read_to_string(&bench.log).expect("the log");
    let spent: u64 = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|line| line["event"] == "turn_ended")
        .filter_map(|line| line["spent_ms"].as_u64())
        .sum();
    assert!(spent < 60_000, "the hold is not the try's time: {spent} ms");
    finish(handle, driver).await;
}

#[test]
fn a_log_from_before_holds_and_waits_reads_as_a_run_nobody_holds() {
    let lines = [
        r#"{"event":"task_added","task":1,"sentence":"Do it","goal":"Done","eval":{},"origin":"bot"}"#,
        r#"{"event":"paused"}"#,
        r#"{"event":"resumed"}"#,
    ];
    let events = lines.map(|line| serde_json::from_str(line).expect("an old line reads"));
    let status: Status = super::book::Book::read(events).status("thread/one");
    assert_eq!((status.state, status.held), (RunState::Running, None));
    assert_eq!(
        (status.tasks[0].after, status.tasks[0].milestone),
        (None, None)
    );
    assert_eq!(status.agents.iter().find(|a| a.id == AgentId(1)), None);
}
