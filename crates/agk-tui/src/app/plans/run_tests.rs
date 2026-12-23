//! Plan runs in the pane: starting, the Run and Script views, cards, and
//! what the conversation hears.

use agenkitty_core::plan::{
    AddingTask, CheckRunState, EvalNow, EvalResult, EvalTry, Moved, PLAN_RUN_STATUS_EVENT,
    PlanRunStatus, RunCard, RunEval, RunMachine, RunState, RunStep, RunTask, TaskDraft,
    TaskRunState,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use super::click::PaneClick;
use super::state::{PaneTab, PlanKeyAction, PlanPane, PlanViewTab};
use super::store::PlanListStatus;
use super::tests::{PLAIN_PLAN_MD, STACKED_REVIEWS_MD, app_in, render_text, write_plan_file};

const SCRIPT: &str = "await group(\"A\", [task(1, \"qwen/coder\", \"low\")])\n";

fn press(pane: &mut PlanPane, code: KeyCode, workspace: &std::path::Path) -> PlanKeyAction {
    pane.key(KeyEvent::new(code, KeyModifiers::NONE), workspace)
}

fn view_of(pane: &PlanPane) -> PlanViewTab {
    match pane.active() {
        Some(PaneTab::Plan { view, .. }) => *view,
        other => panic!("not a plan tab: {other:?}"),
    }
}

fn task(number: u32, state: TaskRunState) -> RunTask {
    RunTask {
        number,
        group: "A".to_owned(),
        title: "Write the /plan section".to_owned(),
        model: "qwen/coder".to_owned(),
        effort: "low".to_owned(),
        state,
        attempt: 1,
        started_at_ms: None,
        finished_at_ms: None,
        thread: None,
        note: None,
        timeline: Vec::new(),
        machine: None,
        moved: None,
        waits_for: None,
        eval: None,
    }
}

fn run(workspace: &std::path::Path, state: RunState, cards: Vec<RunCard>) -> PlanRunStatus {
    PlanRunStatus {
        slug: "docs-for-plan".to_owned(),
        title: "Docs for /plan".to_owned(),
        workspace: workspace.display().to_string(),
        state,
        branch: Some("plan/docs-for-plan".to_owned()),
        step: 0,
        steps: vec![
            RunStep::Group {
                name: "A".to_owned(),
                commit: None,
            },
            RunStep::Check {
                command: "cargo test".to_owned(),
                state: CheckRunState::Waiting,
                log: None,
                fixer: None,
                machine: None,
                moved: None,
            },
        ],
        tasks: vec![task(1, TaskRunState::Working)],
        cards,
        error: None,
        note: None,
        cost: Default::default(),
        budget_micros: None,
        machines: Vec::new(),
        adding: None,
    }
}

fn card(id: u64) -> RunCard {
    RunCard {
        id,
        task: Some(1),
        title: "Asks to use fs.write".to_owned(),
        detail: Some("path: docs/plan.md".to_owned()),
        choices: vec!["Allow".to_owned(), "Deny".to_owned()],
    }
}

#[test]
fn tab_steps_through_doc_run_and_script_and_s_starts_into_run() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut pane = PlanPane::default();
    assert!(pane.open_plan(dir.path(), "docs-for-plan"));

    assert_eq!(view_of(&pane), PlanViewTab::Doc);
    for wanted in [PlanViewTab::Run, PlanViewTab::Script, PlanViewTab::Doc] {
        assert_eq!(
            press(&mut pane, KeyCode::Tab, dir.path()),
            PlanKeyAction::None
        );
        assert_eq!(view_of(&pane), wanted);
    }
    // A click on a view's name shows it.
    pane.click(PaneClick::View(PlanViewTab::Script), dir.path());
    assert_eq!(view_of(&pane), PlanViewTab::Script);

    assert_eq!(
        press(&mut pane, KeyCode::Char('s'), dir.path()),
        PlanKeyAction::StartRun("docs-for-plan".to_owned())
    );
    assert_eq!(view_of(&pane), PlanViewTab::Run);
}

#[test]
fn a_plan_with_open_questions_or_a_run_going_does_not_start() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut pane = PlanPane::default();
    pane.open_plan(dir.path(), "stacked-reviews");
    assert_eq!(
        press(&mut pane, KeyCode::Char('s'), dir.path()),
        PlanKeyAction::Flash("Answer the open questions first".to_owned())
    );

    pane.open_plan(dir.path(), "docs-for-plan");
    pane.run_status(dir.path(), run(dir.path(), RunState::Running, Vec::new()));
    assert_eq!(
        press(&mut pane, KeyCode::Char('s'), dir.path()),
        PlanKeyAction::Flash("This plan is running".to_owned())
    );
    // In Run, p pauses a running plan and carries on a paused one.
    press(&mut pane, KeyCode::Tab, dir.path());
    assert_eq!(
        press(&mut pane, KeyCode::Char('p'), dir.path()),
        PlanKeyAction::PauseRun("docs-for-plan".to_owned())
    );
    pane.run_status(dir.path(), run(dir.path(), RunState::Paused, Vec::new()));
    assert_eq!(
        press(&mut pane, KeyCode::Char('p'), dir.path()),
        PlanKeyAction::StartRun("docs-for-plan".to_owned())
    );
}

#[test]
fn a_card_marks_the_plan_as_needing_you_and_a_digit_or_click_answers_it() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut pane = PlanPane::default();
    pane.open_list(dir.path());
    pane.open_plan(dir.path(), "docs-for-plan");
    pane.run_status(dir.path(), run(dir.path(), RunState::Running, Vec::new()));
    assert_eq!(pane.entries[0].status, PlanListStatus::Running);
    assert_eq!(pane.counts().working, 1);

    pane.run_status(
        dir.path(),
        run(dir.path(), RunState::Running, vec![card(7)]),
    );
    assert_eq!(pane.entries[0].status, PlanListStatus::NeedsYou);
    assert_eq!(pane.counts().needs_you, 1);

    press(&mut pane, KeyCode::Tab, dir.path());
    assert_eq!(
        press(&mut pane, KeyCode::Char('2'), dir.path()),
        PlanKeyAction::AnswerCard {
            slug: "docs-for-plan".to_owned(),
            card: 7,
            choice: 2,
        }
    );
    // A card has only its own choices.
    assert_eq!(
        press(&mut pane, KeyCode::Char('3'), dir.path()),
        PlanKeyAction::None
    );
    assert_eq!(
        pane.click(PaneClick::Card { card: 7, choice: 1 }, dir.path()),
        PlanKeyAction::AnswerCard {
            slug: "docs-for-plan".to_owned(),
            card: 7,
            choice: 1,
        }
    );
}

#[test]
fn another_workspaces_run_is_not_this_panes() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let other = tempfile::tempdir().expect("another folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut pane = PlanPane::default();
    pane.run_status(dir.path(), run(other.path(), RunState::Running, Vec::new()));
    assert!(pane.runs.is_empty());
}

#[test]
fn the_run_view_shows_tasks_checks_and_the_card_with_its_choices() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": run(dir.path(), RunState::Running, vec![card(3)]),
    }));
    press(&mut app.plans, KeyCode::Tab, dir.path());

    let (rows, _) = render_text(&mut app, 120, 36);
    let screen = rows.join("\n");
    for wanted in [
        "Running · needs you",
        "Doc Run Script",
        "plan/docs-for-plan",
        "1 Write the /plan section",
        "check cargo test",
        "NEEDS YOU",
        "? Task 1: Asks to use fs.write",
        "path: docs/plan.md",
        "1 Allow   2 Deny",
        "1-9 answer",
        "p pause",
    ] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }
    // The conversation hears once that the plan needs the person.
    assert!(
        screen.contains("◇ Plan needs you  Docs for /plan"),
        "{screen}"
    );
    assert!(screen.contains("task 1: Asks to use fs.write"), "{screen}");
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": run(dir.path(), RunState::Running, vec![card(3), card(4)]),
    }));
    let (rows, _) = render_text(&mut app, 120, 36);
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("Plan needs you"))
            .count(),
        1
    );

    // Answered, and asked again while the person watches the Run view: the
    // card is in front of them, so the conversation hears nothing more.
    let mut taken = run(dir.path(), RunState::Running, Vec::new());
    taken.steps[0] = RunStep::Group {
        name: "A".to_owned(),
        commit: Some("305089eaaad21b513e629c68d7dfaad02a08b103".to_owned()),
    };
    app.receive(&json!({"jsonrpc": "2.0", "method": PLAN_RUN_STATUS_EVENT, "params": taken}));
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": run(dir.path(), RunState::Running, vec![card(5)]),
    }));
    let (rows, _) = render_text(&mut app, 120, 36);
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("Plan needs you"))
            .count(),
        1
    );
    app.receive(&json!({"jsonrpc": "2.0", "method": PLAN_RUN_STATUS_EVENT, "params": taken}));
    let (rows, _) = render_text(&mut app, 120, 36);
    let screen = rows.join("\n");
    assert!(
        screen.contains("A  ▪  taken 305089e\n") || screen.contains("taken 305089e "),
        "{screen}"
    );
    assert!(!screen.contains("305089ea"), "{screen}");
}

#[test]
fn the_script_view_numbers_the_lines_and_e_edits_the_script() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    write_plan_file(dir.path(), "docs-for-plan.js", SCRIPT);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    app.plans.focused = true;
    press(&mut app.plans, KeyCode::Tab, dir.path());
    press(&mut app.plans, KeyCode::Tab, dir.path());

    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("1 await group(\"A\""), "{screen}");
    assert!(screen.contains("s start"), "{screen}");
    let PlanKeyAction::EditPlan(path) = press(&mut app.plans, KeyCode::Char('e'), dir.path())
    else {
        panic!("e edits the script");
    };
    assert_eq!(path.extension().and_then(|ext| ext.to_str()), Some("js"));
}

#[test]
fn the_status_line_counts_plans_at_work_and_ctrl_slash_goes_to_the_one_that_waits() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": run(dir.path(), RunState::Running, Vec::new()),
    }));
    let (rows, _) = render_text(&mut app, 120, 24);
    let status = &rows[rows.len() - 2];
    assert!(status.contains("▪ 1 plan at work"), "{status}");

    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": run(dir.path(), RunState::Running, vec![card(1)]),
    }));
    let (rows, _) = render_text(&mut app, 120, 24);
    let status = &rows[rows.len() - 2];
    assert!(status.contains("▪ 1 plan needs you"), "{status}");

    app.plans.toggle_focus(dir.path());
    assert!(app.plans.focused);
    assert_eq!(view_of(&app.plans), PlanViewTab::Run);
}

/// Task 1 worked from a minute ago, waited on the person for a moment, and
/// works on; task 2 worked and finished before it.
fn run_with_agents(workspace: &std::path::Path) -> PlanRunStatus {
    use agenkitty_core::plan::TaskMark;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default();
    let mark = |ago_s: u64, state| TaskMark {
        at_ms: now - ago_s * 1000,
        state,
    };
    let mut status = run(workspace, RunState::Running, Vec::new());
    let mut one = task(1, TaskRunState::Working);
    one.thread = Some("thread-one".to_owned());
    one.timeline = vec![
        mark(60, TaskRunState::Working),
        mark(30, TaskRunState::NeedsYou),
        mark(25, TaskRunState::Working),
    ];
    let mut two = task(2, TaskRunState::Finished);
    two.model = "qwen/coder-plus".to_owned();
    two.thread = Some("thread-two".to_owned());
    two.timeline = vec![
        mark(60, TaskRunState::Working),
        mark(40, TaskRunState::Finished),
    ];
    status.tasks = vec![one, two];
    status
}

#[test]
fn the_run_view_draws_a_row_of_squares_per_agent_over_the_time_it_ran() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": run_with_agents(dir.path()),
    }));
    press(&mut app.plans, KeyCode::Tab, dir.path());
    let (rows, _) = render_text(&mut app, 140, 40);
    let screen = rows.join("\n");
    for wanted in [
        "AGENTS",
        "TASKS",
        "1 coder",
        "2 coder-plus",
        "1m ago",
        "now",
        "⏎ agent",
    ] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }
    let agent_row = rows
        .iter()
        .find(|row| row.contains("1 coder") && !row.contains("plus"))
        .expect("task 1's agent");
    assert!(agent_row.matches('▪').count() >= 2, "{agent_row}");
}

#[test]
fn enter_reads_the_agent_the_run_is_about_and_esc_goes_back() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    app.plans
        .run_status(dir.path(), run_with_agents(dir.path()));
    press(&mut app.plans, KeyCode::Tab, dir.path());
    assert_eq!(
        press(&mut app.plans, KeyCode::Enter, dir.path()),
        PlanKeyAction::LoadTranscript {
            slug: "docs-for-plan".to_owned(),
            thread: "thread-one".to_owned(),
        }
    );
    app.plans.agent_requested(7);
    let (rows, _) = render_text(&mut app, 120, 30);
    assert!(rows.join("\n").contains("Reading its thread"), "{rows:#?}");

    app.receive(&json!({
        "jsonrpc": "2.0", "id": 7,
        "result": {"slug": "docs-for-plan", "thread": "thread-one", "frames": [
            {"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "thread-one",
                "update": {"sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "Your task, 1: write the docs"}}}},
            {"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "thread-one",
                "update": {"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Wrote docs/plan.md."}}}}
        ]}
    }));
    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    for wanted in [
        "Task 1 · coder",
        "Your task, 1: write the docs",
        "Wrote docs/plan.md.",
        "esc back",
    ] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }

    // The run moves on, so the thread is read again.
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": run_with_agents(dir.path()),
    }));
    assert_eq!(
        app.plans.agent_to_reload(),
        Some(("docs-for-plan".to_owned(), "thread-one".to_owned()))
    );

    assert_eq!(
        press(&mut app.plans, KeyCode::Esc, dir.path()),
        PlanKeyAction::None
    );
    let (rows, _) = render_text(&mut app, 120, 30);
    assert!(rows.join("\n").contains("AGENTS"), "{rows:#?}");

    // A click on a task opens its own agent.
    assert_eq!(
        app.plans.click(PaneClick::Agent(2), dir.path()),
        PlanKeyAction::LoadTranscript {
            slug: "docs-for-plan".to_owned(),
            thread: "thread-two".to_owned(),
        }
    );
}

#[test]
fn a_plan_from_elsewhere_opens_with_start_held_and_a_refusal_comes_back_to_it() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    assert_eq!(app.plans.trust_to_ask().as_deref(), Some("docs-for-plan"));
    app.plans.trust_requested("docs-for-plan".to_owned(), 11);
    app.receive(&json!({
        "jsonrpc": "2.0", "id": 11,
        "result": {"slug": "docs-for-plan", "trusted": false}
    }));
    assert_eq!(app.plans.trust_to_ask(), None);
    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("From elsewhere · hold s"), "{screen}");
    assert!(screen.contains("hold s start"), "{screen}");
    assert!(matches!(
        press(&mut app.plans, KeyCode::Char('s'), dir.path()),
        PlanKeyAction::Flash(_)
    ));
    assert_eq!(view_of(&app.plans), PlanViewTab::Doc);

    // Snout refuses a plain start of a plan it doesn't trust.
    app.plans.set_trust("docs-for-plan", super::Trust::Trusted);
    press(&mut app.plans, KeyCode::Char('s'), dir.path());
    assert_eq!(view_of(&app.plans), PlanViewTab::Run);
    app.plans
        .run_requests
        .push((12, "docs-for-plan".to_owned()));
    app.receive(&json!({
        "jsonrpc": "2.0", "id": 12,
        "error": {"code": agenkitty_core::plan::PLAN_UNTRUSTED_ERROR, "message": "from elsewhere"}
    }));
    assert!(app.plans.came_from_elsewhere("docs-for-plan"));
    assert_eq!(view_of(&app.plans), PlanViewTab::Doc);
}

#[test]
fn stop_and_delete_wait_for_their_key_again() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut pane = PlanPane::default();
    pane.open_plan(dir.path(), "docs-for-plan");
    pane.run_status(dir.path(), run(dir.path(), RunState::Running, Vec::new()));
    press(&mut pane, KeyCode::Tab, dir.path());

    let stop = |pane: &mut PlanPane| press(pane, KeyCode::Char('S'), dir.path());
    assert!(matches!(stop(&mut pane), PlanKeyAction::Flash(why) if why.starts_with("S again")));
    assert_eq!(
        stop(&mut pane),
        PlanKeyAction::StopRun("docs-for-plan".to_owned())
    );
    // Any other key in between lets it go.
    stop(&mut pane);
    press(&mut pane, KeyCode::Char('j'), dir.path());
    assert!(matches!(stop(&mut pane), PlanKeyAction::Flash(_)));

    // A running plan isn't deleted; a stopped one is, on a second d.
    pane.open_list(dir.path());
    let delete = |pane: &mut PlanPane| press(pane, KeyCode::Char('d'), dir.path());
    assert_eq!(
        delete(&mut pane),
        PlanKeyAction::Flash("This plan is running · stop it first with S in Run".to_owned())
    );
    pane.run_status(dir.path(), run(dir.path(), RunState::Stopped, Vec::new()));
    assert!(
        matches!(delete(&mut pane), PlanKeyAction::Flash(why) if why.starts_with("d again deletes Docs for /plan"))
    );
    assert_eq!(
        delete(&mut pane),
        PlanKeyAction::DeletePlan("docs-for-plan".to_owned())
    );
}

#[test]
fn a_deleted_plan_closes_its_tabs_and_leaves_the_list() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    app.plans.open_list(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    app.plans
        .delete_requests
        .push((21, "docs-for-plan".to_owned()));
    std::fs::remove_dir_all(dir.path().join(".agenkitty")).expect("Snout deletes the files");
    app.receive(&json!({
        "jsonrpc": "2.0", "id": 21,
        "result": {"slug": "docs-for-plan", "kept": ["plan/docs-for-plan"]}
    }));
    assert!(matches!(app.plans.active(), Some(PaneTab::List { .. })));
    assert_eq!(app.plans.tabs.len(), 1);
    assert!(app.plans.entries.is_empty());
    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(
        screen.contains("Deleted docs-for-plan · kept plan/docs-for-plan with its work"),
        "{screen}"
    );
}

#[test]
fn a_rewritten_plan_says_so_in_run_and_running_offers_stop() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": run(dir.path(), RunState::Running, Vec::new()),
    }));
    press(&mut app.plans, KeyCode::Tab, dir.path());
    let (rows, _) = render_text(&mut app, 120, 30);
    assert!(rows.join("\n").contains("S stop"), "{rows:#?}");

    let mut paused = run(dir.path(), RunState::Paused, Vec::new());
    paused.note = Some(
        "Replanned after task 1 failed: the docs move to docs/plans. Read the plan, then carry on."
            .to_owned(),
    );
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": paused,
    }));
    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    for wanted in [
        "THE PLAN CHANGED",
        "Replanned after task 1 failed:",
        "p resume",
    ] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }
    assert!(!screen.contains("S stop"), "{screen}");
}

#[test]
fn the_run_view_says_how_far_it_is_and_what_it_cost() {
    let dir = tempfile::tempdir().expect("a workspace");
    let mut status = run(dir.path(), RunState::Running, Vec::new());
    status.tasks = vec![
        task(1, TaskRunState::Taken),
        task(2, TaskRunState::Working),
        task(3, TaskRunState::Dropped),
    ];
    assert_eq!(status.tally(), "1 of 2", "no cost is known yet");
    status.cost.micros = 3_100_000;
    status.budget_micros = Some(5_000_000);
    assert_eq!(status.tally(), "1 of 2 · $3.10 of $5.00");
    status.cost.unpriced = true;
    status.budget_micros = None;
    assert_eq!(status.tally(), "1 of 2 · $3.10+");
}

#[test]
fn a_task_that_moved_says_why_and_w_has_it_wait_for_its_machine() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    press(&mut app.plans, KeyCode::Tab, dir.path());
    let mut status = run(dir.path(), RunState::Running, Vec::new());
    status.machines = vec![RunMachine {
        name: "build-box".to_owned(),
        problem: Some("busy · load 15 of 16".to_owned()),
    }];
    status.tasks[0].moved = Some(Moved {
        from: "build-box".to_owned(),
        why: "build-box is busy, load 15 of 16, and its rule is when idle.".to_owned(),
    });
    let show = |app: &mut crate::app::App, status: &PlanRunStatus| {
        app.receive(&json!({
            "jsonrpc": "2.0",
            "method": PLAN_RUN_STATUS_EVENT,
            "params": status,
        }));
        render_text(app, 120, 36).0.join("\n")
    };
    let screen = show(&mut app, &status);
    for wanted in [
        "MACHINES",
        "busy · load 15 of 16",
        "this computer  1 task",
        "↩ here",
        "Task 1 moved here",
        "build-box is busy",
        "w wait for build-box instead",
        "w wait instead",
    ] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }
    assert_eq!(
        press(&mut app.plans, KeyCode::Char('w'), dir.path()),
        PlanKeyAction::WaitForMachine {
            slug: "docs-for-plan".to_owned(),
            task: 1,
        }
    );

    status.tasks[0].moved = None;
    status.tasks[0].state = TaskRunState::Waiting;
    status.tasks[0].waits_for = Some("build-box".to_owned());
    let screen = show(&mut app, &status);
    for wanted in [
        "waits for build-box",
        "w run it where it can",
        "w don't wait",
    ] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }

    // A plan that uses no machine says nothing of them.
    let screen = show(&mut app, &run(dir.path(), RunState::Running, Vec::new()));
    assert!(!screen.contains("MACHINES"), "{screen}");
    assert_eq!(
        press(&mut app.plans, KeyCode::Char('w'), dir.path()),
        PlanKeyAction::Flash("No task has moved".to_owned())
    );
}

/// Task 1's eval, tried once with `result`, on a log of its own.
fn judged(result: EvalResult, log: &std::path::Path) -> RunEval {
    let failed = result == EvalResult::Failed;
    RunEval {
        commands: vec!["cargo test -p agk-tui lane".to_owned()],
        tries: vec![EvalTry {
            commit: "7d28b1f0c0ffee".to_owned(),
            result,
            command: failed.then(|| "cargo test -p agk-tui lane".to_owned()),
            ending: failed.then(|| "exit 101".to_owned()),
            logs: vec![log.display().to_string()],
            took_ms: 38_000,
            at_ms: 1,
        }],
        now: None,
        unchecked: false,
    }
}

#[test]
fn each_state_of_an_eval_has_its_own_words_in_a_narrow_pane() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let log = dir.path().join("1.log");
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    press(&mut app.plans, KeyCode::Tab, dir.path());
    let mut show = |state: TaskRunState, eval: RunEval, ended: RunState| {
        let mut status = run(dir.path(), ended, Vec::new());
        status.tasks = vec![task(1, state), task(2, TaskRunState::Finished)];
        status.tasks[0].eval = Some(eval);
        app.receive(&json!({
            "jsonrpc": "2.0",
            "method": PLAN_RUN_STATUS_EVENT,
            "params": status,
        }));
        render_text(&mut app, 58, 30).0.join("\n")
    };
    let now = |log: Option<&str>| {
        let mut eval = judged(EvalResult::Passed, dir.path());
        eval.tries.clear();
        eval.now = Some(EvalNow {
            commit: "7d28b1f".to_owned(),
            since_ms: super::run_view::now_ms() - 12_500,
            log: log.map(str::to_owned),
        });
        eval
    };
    let unchecked = || RunEval {
        unchecked: true,
        ..judged(EvalResult::Failed, &log)
    };
    let going = RunState::Running;
    for (screen, wanted) in [
        (
            show(TaskRunState::Checking, now(None), going),
            "eval queued",
        ),
        (
            show(TaskRunState::Checking, now(Some("a.log")), going),
            " eval 12s",
        ),
        (
            show(
                TaskRunState::Finished,
                judged(EvalResult::Passed, &log),
                going,
            ),
            "finished ✓",
        ),
        (
            show(TaskRunState::Finished, unchecked(), going),
            "unchecked",
        ),
        (show(TaskRunState::Taken, unchecked(), going), "unchecked"),
        (
            show(
                TaskRunState::Working,
                judged(EvalResult::Failed, &log),
                going,
            ),
            "exit 101 after 38s · back with its agent",
        ),
        (
            show(
                TaskRunState::Working,
                judged(EvalResult::Failed, &log),
                going,
            ),
            "✗ cargo test -p agk-tui lane",
        ),
        (
            show(TaskRunState::Taken, unchecked(), RunState::Done),
            "EVALS · 0 passed · 1 unchecked",
        ),
    ] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }
}

#[test]
fn o_opens_the_picked_tasks_eval_and_steps_through_its_tries() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let (first, second) = (dir.path().join("1.log"), dir.path().join("2.log"));
    std::fs::write(&first, "test lane ... FAILED\n").expect("the log");
    std::fs::write(&second, "test lane ... ok\n").expect("the log");
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    press(&mut app.plans, KeyCode::Tab, dir.path());
    let mut status = run(dir.path(), RunState::Running, Vec::new());
    status.tasks = vec![
        task(1, TaskRunState::Finished),
        task(2, TaskRunState::Working),
    ];
    let mut eval = judged(EvalResult::Failed, &first);
    eval.tries.extend(judged(EvalResult::Passed, &second).tries);
    status.tasks[0].eval = Some(eval);
    app.receive(&json!({
        "jsonrpc": "2.0",
        "method": PLAN_RUN_STATUS_EVENT,
        "params": status,
    }));
    let mut key = |code: KeyCode| {
        let action = press(&mut app.plans, code, dir.path());
        (action, render_text(&mut app, 120, 30).0.join("\n"))
    };
    let (_, screen) = key(KeyCode::Char('o'));
    for wanted in [
        "try 2 of 2",
        "✓ cargo test",
        "on 7d28b1f",
        "test lane ... ok",
    ] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }
    let (_, screen) = key(KeyCode::Left);
    for wanted in ["try 1 of 2", "✗ cargo test", "exit 101 · 38s", "... FAILED"] {
        assert!(screen.contains(wanted), "{wanted:?} in\n{screen}");
    }
    assert_eq!(
        key(KeyCode::Char('c')).0,
        PlanKeyAction::Copy("test lane ... FAILED\n".to_owned())
    );
    let (_, screen) = key(KeyCode::Esc);
    assert!(screen.contains("finished ✓"), "{screen}");
    // ↓ picks task 1, then task 2, which has none.
    key(KeyCode::Down);
    key(KeyCode::Down);
    assert_eq!(
        key(KeyCode::Char('o')).0,
        PlanKeyAction::Flash("Task 2 has no eval".to_owned())
    );
}

#[test]
fn the_doc_shows_every_command_before_the_plan_starts() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let at = PLAIN_PLAN_MD.find("- [ ] 1 ").expect("a first task");
    let end = at + PLAIN_PLAN_MD[at..].find('\n').expect("its line") + 1;
    let mut plan = PLAIN_PLAN_MD.to_owned();
    plan.insert_str(end, "  Eval: just docs\n");
    write_plan_file(dir.path(), "docs-for-plan.md", &plan);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "docs-for-plan");
    let screen = render_text(&mut app, 120, 40).0.join("\n");
    assert!(screen.contains("eval just docs"), "{screen}");
}

#[test]
fn a_new_task_is_written_in_the_pane_and_its_draft_answered_there() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    let slug = "docs-for-plan";
    assert!(app.plans.show_run(dir.path(), slug));
    let press = |app: &mut crate::app::App<'_>, code| press(&mut app.plans, code, dir.path());
    // A plan that hasn't started has nothing to add to.
    let refused = press(&mut app, KeyCode::Char('a'));
    assert!(matches!(refused, PlanKeyAction::Flash(why) if why.contains("hasn't started")));

    let mut status = run(dir.path(), RunState::Running, Vec::new());
    app.plans.run_status(dir.path(), status.clone());
    let (rows, _) = render_text(&mut app, 200, 40);
    assert!(
        rows.iter().any(|row| row.contains("a add task")),
        "{rows:#?}"
    );
    press(&mut app, KeyCode::Char('a'));
    // Keys that do something else in the view are words here.
    for char in "zap x".chars() {
        assert_eq!(press(&mut app, KeyCode::Char(char)), PlanKeyAction::None);
    }
    assert!(app.plans.paste(" two\nlines "));
    let (rows, _) = render_text(&mut app, 200, 40);
    let text = rows.join("\n");
    assert!(text.contains("ADD A TASK"), "{text}");
    assert!(text.contains("› zap xtwo lines"), "{text}");
    assert!(text.contains("⏎ draft it"), "{text}");
    let PlanKeyAction::AddTask(line) = press(&mut app, KeyCode::Enter) else {
        panic!("the words go to Snout");
    };
    assert_eq!(line.words, "zap xtwo lines");
    // Refused, they come back.
    app.plans.add_sent = Some((9, *line));
    app.plans.add_answered(9, true);
    assert!(app.plans.shown_add().is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.plans.shown_add().is_none());

    let draft = TaskDraft {
        number: 2,
        title: "Fold the Merged tab".to_owned(),
        brief: vec!["Edit only merged.rs.".to_owned()],
        done_when: "Done when three show as one row.".to_owned(),
        evals: vec!["cargo test merged".to_owned()],
        model: "qwen/coder".to_owned(),
        effort: "low".to_owned(),
        group: String::new(),
        runs: "in a new group B, after A is taken".to_owned(),
        why: "It draws its own rows.".to_owned(),
    };
    status.cards = vec![RunCard {
        id: 4,
        task: None,
        title: "New task 2".to_owned(),
        detail: Some("the draft in words".to_owned()),
        choices: ["Add it", "Change it", "Drop it"]
            .map(str::to_owned)
            .to_vec(),
    }];
    status.adding = Some(AddingTask {
        words: "fold it".to_owned(),
        draft: Some(draft.clone()),
        card: Some(4),
    });
    app.plans.run_status(dir.path(), status);
    let (rows, _) = render_text(&mut app, 200, 40);
    let text = rows.join("\n");
    for wanted in [
        "NEW TASK",
        "2 Fold the Merged tab",
        "done when  three show as one row.",
        "eval       cargo test merged",
        "runs       in a new group B",
        "on         qwen/coder · low",
        "1 Add it   2 Change it   3 Drop it",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    assert!(!text.contains("NEEDS YOU") && !text.contains("the draft in words"));
    assert!(matches!(
        press(&mut app, KeyCode::Char('a')),
        PlanKeyAction::Flash(_)
    ));
    // "Change it" opens the line for the same draft.
    app.plans.change_task(slug, 4, 1);
    assert!(app.plans.shown_add().is_none());
    app.plans.change_task(slug, 4, 2);
    let line = app.plans.shown_add().expect("the line opens");
    assert_eq!(line.changes.as_ref(), Some(&draft));
}
