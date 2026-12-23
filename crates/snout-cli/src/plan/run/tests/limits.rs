//! The limits a run keeps to: what it may spend, and which of its workers'
//! questions the coordinator may answer.

use std::sync::Mutex;

use snout_run::ThreadCost;

use super::*;

const TURN_COSTS: u64 = 1_000_000;

/// Costs a dollar a turn, and finishes each with no changes. Task 2 asks a
/// question first, when `question` holds one.
#[derive(Default)]
struct Meter {
    turns: Mutex<Vec<AgentTurn>>,
    question: Option<&'static str>,
    /// What the coordinator answers it.
    ruling: &'static str,
    unpriced: bool,
}

impl AgentHarness for Meter {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>> {
        Box::pin(async move {
            let mut turns = self.turns.lock().expect("the turns");
            let thread = turn
                .thread
                .clone()
                .unwrap_or_else(|| format!("thread-{}", turns.len()));
            events.started(&thread);
            let earlier = turns
                .iter()
                .filter(|before| before.thread.as_ref() == Some(&thread))
                .count() as u64;
            events.spent(
                &thread,
                ThreadCost {
                    micros: TURN_COSTS * (earlier + 1),
                    unpriced: self.unpriced,
                },
            );
            let text = if turn.prompt.contains(GOAL_CHECK) {
                GOAL_MET
            } else if turn.prompt.contains("The worker on task 2 asks") {
                self.ruling
            } else if turn.prompt.contains("Your task, 2:") {
                self.question.unwrap_or("Done.")
            } else {
                "Done."
            };
            turns.push(AgentTurn {
                machine: None,
                thread: Some(thread.clone()),
                ..turn
            });
            Ok(AgentReply {
                thread,
                text: text.to_owned(),
                goal: None,
            })
        })
    }
}

fn change_plan(fixture: &Fixture, from: &str, to: &str) {
    let text = plan_text(fixture);
    assert!(text.contains(from), "{text}");
    std::fs::write(
        fixture.repo.join(".agenkitty/plans/three.md"),
        text.replace(from, to),
    )
    .expect("the plan is written");
}

async fn run_with(
    fixture: &Fixture,
    meter: &Arc<Meter>,
    lock: RunLock,
    reply: impl Fn(&RunCard) -> Reply,
) -> (PlanRunStatus, Vec<RunCard>, RunLock) {
    run_to_end(
        fixture,
        request(fixture, ToolProfile::Auto),
        meter.clone(),
        Arc::new(FlakyChecker(AtomicUsize::new(1))),
        lock,
        reply,
    )
    .await
}

fn lock(fixture: &Fixture) -> RunLock {
    RunLock::take(&fixture.repo, "three").expect("the plan is free")
}

#[tokio::test]
async fn a_spent_budget_starts_nothing_new_until_the_person_raises_it() {
    let fixture = fixture();
    change_plan(&fixture, "at_once: 2\n", "at_once: 2\nbudget: 2.00\n");
    let trust = crate::plan::PlanTrust::new(fixture.trust.clone());
    trust.trust(&fixture.repo, "three").expect("trusted");
    let meter = Arc::new(Meter::default());
    let started = meter.clone();
    let (status, cards, _) = run_with(&fixture, &meter, lock(&fixture), move |card| {
        assert_eq!(card.title, "The plan has spent its budget");
        if card.choices[0] == "Raise it to $4.00" {
            assert_eq!(
                started.turns.lock().expect("the turns").len(),
                2,
                "both of group A's tasks, and nothing after them"
            );
        }
        Reply::Choose(0)
    })
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    // Four tasks and the goal check, a dollar each.
    assert_eq!(status.cost.micros, 5 * TURN_COSTS);
    assert_eq!(
        cards
            .iter()
            .map(|card| card.choices.clone())
            .collect::<Vec<_>>(),
        [
            [
                "Raise it to $4.00",
                "Carry on with no budget",
                "Stop the plan"
            ],
            [
                "Raise it to $8.00",
                "Carry on with no budget",
                "Stop the plan"
            ],
        ]
    );
    let text = plan_text(&fixture);
    assert!(text.contains("budget: 8.00"), "{text}");
    assert!(
        trust
            .is_trusted(&fixture.repo, "three")
            .expect("the trust reads"),
        "the person's own choice keeps the plan trusted"
    );
}

#[tokio::test]
async fn what_a_run_spent_counts_when_it_carries_on() {
    let fixture = fixture();
    change_plan(&fixture, "at_once: 2\n", "at_once: 2\nbudget: 2.00\n");
    let meter = Arc::new(Meter::default());
    let (status, _, held) = run_with(&fixture, &meter, lock(&fixture), |_| Reply::Pause).await;
    assert_eq!(status.state, RunState::Paused, "{status:#?}");
    assert_eq!(status.budget_micros, Some(2 * TURN_COSTS));
    let idle = super::super::idle_status(&fixture.repo, "three")
        .expect("the log reads")
        .expect("it ran");
    assert_eq!(idle.cost.micros, 2 * TURN_COSTS);

    let (status, cards, _) = run_with(&fixture, &meter, held, |_| Reply::Choose(1)).await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert_eq!(cards.len(), 1, "no budget, so it isn't asked again");
    assert_eq!(status.budget_micros, None);
    assert!(!plan_text(&fixture).contains("budget:"));
}

#[tokio::test]
async fn a_budget_no_price_can_keep_asks_the_person() {
    let fixture = fixture();
    change_plan(&fixture, "at_once: 2\n", "at_once: 2\nbudget: 50.00\n");
    let meter = Arc::new(Meter {
        unpriced: true,
        ..Meter::default()
    });
    let (status, cards, _) = run_with(&fixture, &meter, lock(&fixture), |card| {
        Reply::Choose(card.choices.len() - 1)
    })
    .await;
    assert_eq!(status.state, RunState::Stopped, "{status:#?}");
    assert_eq!(cards[0].title, "The plan's budget can't be kept");
    assert_eq!(
        cards[0].choices,
        ["Carry on with no budget", "Stop the plan"]
    );
}

#[tokio::test]
async fn snouts_own_harness_says_when_a_turn_has_no_price() {
    let fixture = fixture();
    change_plan(&fixture, "at_once: 2\n", "at_once: 2\nbudget: 50.00\n");
    let harness = Arc::new(SnoutHarness::new(Arc::new(MockRunners {
        provider: provider(false).with_usage(snout_core::Usage::new(100, 10)),
        sessions: fixture.repo.join(".agenkitty/sessions"),
    })));
    let (status, cards, _) = run_to_end(
        &fixture,
        request(&fixture, ToolProfile::Auto),
        harness,
        Arc::new(SandboxChecker),
        lock(&fixture),
        |_| Reply::Choose(0),
    )
    .await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(status.cost.unpriced);
    assert_eq!(cards[0].title, "The plan's budget can't be kept");
}

const QUESTION: &str = "QUESTION: Does two.txt end in a newline?\n1. Yes\n2. No";

/// The turns task 2's worker had.
fn turns_of_two(meter: &Meter) -> Vec<AgentTurn> {
    let turns = meter.turns.lock().expect("the turns");
    turns
        .iter()
        .filter(|turn| {
            turn.prompt.contains("Your task, 2:") || turn.prompt.contains("asked about task 2")
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn the_coordinator_answers_a_question_and_the_worker_carries_on() {
    let fixture = fixture();
    let meter = Arc::new(Meter {
        question: Some(QUESTION),
        ruling: r#"{"action": "answer", "choice": 1, "basis": "README.md ends in one."}"#,
        ..Meter::default()
    });
    let (status, cards, _) = run_with(&fixture, &meter, lock(&fixture), allow_everything).await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert!(cards.is_empty(), "{cards:#?}");
    let turns = turns_of_two(&meter);
    assert_eq!(turns.len(), 2, "{turns:#?}");
    assert_eq!(turns[0].thread, turns[1].thread, "on the same thread");
    assert!(
        turns[1].prompt.contains("The answer: Yes"),
        "{}",
        turns[1].prompt
    );
    let two = &status.tasks[1];
    assert_eq!((two.number, two.attempt), (2, 1), "asking isn't failing");
    let text = plan_text(&fixture);
    let plan = parse(&text).expect("the plan still parses");
    assert_eq!(plan.decisions.len(), 1, "{text}");
    assert_eq!(plan.decisions[0].author.as_deref(), Some("Coordinator"));
    assert!(text.contains("README.md ends in one."), "{text}");
    // The tasks after it are told.
    let turns = meter.turns.lock().expect("the turns");
    let three = turns
        .iter()
        .find(|turn| turn.prompt.contains("Your task, 3:"))
        .expect("task 3 ran");
    assert!(
        three
            .prompt
            .contains("- Does two.txt end in a newline? -> Yes"),
        "{}",
        three.prompt
    );
}

#[tokio::test]
async fn the_person_answers_what_the_coordinator_may_not() {
    for (answers, question) in [
        ("none", QUESTION),
        (
            "not-critical",
            "CRITICAL QUESTION: Delete the old file?\n1. Yes\n2. No",
        ),
    ] {
        let fixture = fixture();
        change_plan(
            &fixture,
            "answers: not-critical",
            &format!("answers: {answers}"),
        );
        let meter = Arc::new(Meter {
            question: Some(question),
            ruling: "never asked",
            ..Meter::default()
        });
        // Paused on the card first: the question waits for the next start.
        let (status, cards, held) =
            run_with(&fixture, &meter, lock(&fixture), |_| Reply::Pause).await;
        assert_eq!(status.state, RunState::Paused, "{status:#?}");
        assert!(cards[0].title.starts_with("Task 2 asks: "), "{cards:#?}");
        let (status, cards, _) = run_with(&fixture, &meter, held, |card| {
            assert_eq!(card.choices, ["Yes", "No"]);
            Reply::Choose(1)
        })
        .await;
        assert_eq!(status.state, RunState::Done, "{status:#?}");
        assert_eq!(cards.len(), 1);
        let turns = turns_of_two(&meter);
        assert_eq!(turns.len(), 2, "{turns:#?}");
        assert!(turns[1].prompt.contains("The answer: No"));
        let plan = parse(&plan_text(&fixture)).expect("the plan still parses");
        assert_eq!(plan.decisions[0].author.as_deref(), Some("You"));
    }
}

#[tokio::test]
async fn a_question_the_coordinator_leaves_goes_to_the_person_with_its_reason() {
    let fixture = fixture();
    let meter = Arc::new(Meter {
        question: Some(QUESTION),
        ruling: r#"{"action": "ask", "why": "Nothing in the plan says."}"#,
        ..Meter::default()
    });
    let (status, cards, _) = run_with(&fixture, &meter, lock(&fixture), |_| Reply::Choose(0)).await;
    assert_eq!(status.state, RunState::Done, "{status:#?}");
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0].detail.as_deref(),
        Some("Nothing in the plan says.")
    );
}
