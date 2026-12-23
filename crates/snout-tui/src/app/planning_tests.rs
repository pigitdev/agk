//! Planning in the TUI (board 21): the draft as a card that each revision
//! replaces, the PLANNING lamp, and starting the draft.

use serde_json::{Value, json};
use snout_agent::plan::PLAN_WRITE_TOOL;
use snout_core::stream::{PLAN_WRITE_META, SESSION_GOAL_META, SESSION_GOAL_OWNER_META};

use super::planning::PlanningAsk;
use super::plans::tests::{app_in, render_text};
use super::{App, TranscriptClick};
use crate::transcript::PlanButton;

const PLAN: &str = "---\nplan: retry-jitter\nstate: planning\ncoordinator:\n  model: local/default\n  effort: low\nworkers:\n  models: [local/*]\n  effort: low\nat_once: 1\nanswers: all\n---\n\n# Retry jitter\n\n## Goal\nRetries spread out. Done when the retry test passes twice in a row.\n\n## Tasks\n\n### A · its tasks run at once\n- [ ] 1 Add jitter to the retry delay\n  Done when the retry test passes.\n\n## Open questions\n1. May jitter exceed the base delay?\n   1. No\n   2. Yes\n";

fn update(update: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "session/update",
           "params": {"sessionId": "", "update": update}})
}

/// `plan.write` with `plan`, as Snout sends it, from start to end.
fn write(app: &mut App<'_>, call: &str, plan: &str) {
    app.receive(&update(json!({
        "sessionUpdate": "tool_call", "toolCallId": call, "title": PLAN_WRITE_TOOL,
        "status": "in_progress", "rawInput": {"plan": plan, "script": "await group(\"A\", [])"}
    })));
    app.receive(&update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed",
        "_meta": {(PLAN_WRITE_META): {"slug": "retry-jitter", "title": "Retry jitter",
                  "tasks": 1, "groups": 1, "questions": 1, "revised": call != "w1"}}
    })));
}

#[test]
fn each_plan_write_is_a_revision_of_the_card_and_the_one_before_folds() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let mut app = app_in(dir.path());
    if let Some(client) = app.client.as_mut() {
        client.planning = true;
    }

    write(&mut app, "w1", PLAN);
    let (rows, _) = render_text(&mut app, 120, 40);
    let screen = rows.join("\n");
    assert!(screen.contains("◇ Plan  Retry jitter"), "{screen}");
    assert!(
        screen.contains("rev 1 · 1 task in 1 group · 1 question · nothing runs yet"),
        "{screen}"
    );
    assert!(screen.contains("◎  Retries spread out."), "{screen}");
    assert!(
        screen.contains("done when  the retry test passes twice in a row."),
        "{screen}"
    );
    assert!(screen.contains("A  its tasks run at once"), "{screen}");
    assert!(
        screen.contains("▌ 1 Add jitter to the retry delay   done when"),
        "the brief's end sits in its own column: {screen}"
    );
    assert!(
        screen.contains("done when  the retry test passes."),
        "{screen}"
    );
    assert!(
        screen.contains("?  May jitter exceed the base delay?   1 No   2 Yes"),
        "{screen}"
    );
    assert!(screen.contains("▸ Start"), "{screen}");
    assert!(screen.contains("Full plan ›"), "{screen}");
    assert!(
        !screen.contains(PLAN_WRITE_TOOL),
        "the call shows as the card: {screen}"
    );

    // The lamp says the session is planning, and the composer asks for a change.
    let status = &rows[rows.len() - 2];
    assert!(status.contains("PLANNING"), "{status}");
    assert!(status.contains("reads only"), "{status}");
    assert!(
        screen.contains("What should change in the plan?"),
        "{screen}"
    );

    // Its buttons answer clicks.
    let clicks: Vec<_> = app
        .transcript_hits
        .iter()
        .filter_map(|(_, click)| match click {
            TranscriptClick::Plan(button) => Some(button.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        clicks,
        [
            PlanButton::Start,
            PlanButton::Open("retry-jitter".to_owned())
        ]
    );

    // An answer revises it: the first revision folds, the change is lit.
    let answered = PLAN
        .replace(
            "## Open questions\n1. May jitter exceed the base delay?\n   1. No\n   2. Yes\n",
            "## Decisions\n- Jitter never exceeds the base delay\n",
        )
        .replace(
            "Done when the retry test passes.",
            "Done when the retry test passes with jitter.",
        );
    write(&mut app, "w2", &answered);
    let (rows, _) = render_text(&mut app, 120, 40);
    let screen = rows.join("\n");
    assert!(
        screen.contains("◇ rev 1  1 task in 1 group · 1 question"),
        "{screen}"
    );
    assert!(
        screen.contains("rev 2 · 1 task in 1 group · nothing runs yet"),
        "{screen}"
    );
    assert!(
        screen.contains("✓ decided  Jitter never exceeds the base delay"),
        "{screen}"
    );
    assert!(!screen.contains("?  May jitter"), "{screen}");
    let clicks = app
        .transcript_hits
        .iter()
        .filter(|(_, click)| matches!(click, TranscriptClick::Plan(_)))
        .count();
    assert_eq!(clicks, 2, "only the newest card has buttons");
}

#[test]
fn starting_a_one_task_draft_works_its_goal_here() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let mut app = app_in(dir.path());
    if let Some(client) = app.client.as_mut() {
        client.planning = true;
    }
    write(&mut app, "w1", PLAN);

    app.planning_request = Some((5, PlanningAsk::Start));
    app.receive(&json!({"jsonrpc": "2.0", "id": 5, "result": {
        "mode": "here", "slug": "retry-jitter", "title": "Retry jitter",
        "goal": "Retries spread out.", "brief": "Add jitter to the retry delay",
        "_meta": {(SESSION_GOAL_META): "Retries spread out.", (SESSION_GOAL_OWNER_META): "session"}
    }}));
    let client = app.client.as_ref().expect("a session");
    assert!(!client.planning);
    assert_eq!(client.goal.as_deref(), Some("Retries spread out."));
    assert_eq!(client.goal_plan, None);
    assert_eq!(
        app.followups
            .queued
            .front()
            .map(|draft| draft.text.as_str()),
        Some("Work until this holds: Retries spread out.\n\nAdd jitter to the retry delay")
    );
    let (rows, _) = render_text(&mut app, 120, 40);
    let screen = rows.join("\n");
    assert!(
        screen.contains("◇ Plan  Retry jitter · rev 1 · started"),
        "{screen}"
    );
    assert!(
        screen.contains("◎ Goal set  here · one task, so the session works it"),
        "{screen}"
    );
    assert!(!screen.contains("▸ Start"), "{screen}");
    let status = &rows[rows.len() - 2];
    assert!(!status.contains("PLANNING"), "{status}");
    assert!(status.contains("◎ goal"), "{status}");
}

#[test]
fn starting_a_larger_draft_hands_its_goal_to_the_plan() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let mut app = app_in(dir.path());
    if let Some(client) = app.client.as_mut() {
        client.planning = true;
    }
    write(&mut app, "w1", PLAN);
    app.planning_request = Some((6, PlanningAsk::Start));
    app.receive(&json!({"jsonrpc": "2.0", "id": 6, "result": {
        "mode": "plan", "slug": "retry-jitter", "state": "running", "title": "Retry jitter",
        "tasks": 5, "groups": 3,
        "_meta": {(SESSION_GOAL_META): "Retries spread out.",
                  (SESSION_GOAL_OWNER_META): {"plan": "retry-jitter"}}
    }}));
    let client = app.client.as_ref().expect("a session");
    assert_eq!(client.goal_plan.as_deref(), Some("retry-jitter"));
    assert!(
        app.followups.queued.is_empty(),
        "the plan works it, not the session"
    );
    let (rows, _) = render_text(&mut app, 120, 40);
    let screen = rows.join("\n");
    assert!(
        screen.contains("◎ Goal set  on the plan · 5 tasks in 3 groups"),
        "{screen}"
    );
    let status = &rows[rows.len() - 2];
    assert!(status.contains("◎ goal · plan"), "{status}");
}

#[test]
fn planning_that_snout_refuses_says_why_and_the_lamp_goes_out() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let mut app = app_in(dir.path());
    if let Some(client) = app.client.as_mut() {
        client.planning = true;
    }
    app.planning_request = Some((7, PlanningAsk::On));
    app.receive(&json!({"jsonrpc": "2.0", "id": 7,
                        "error": {"code": -32010, "message": "Wait for the active turn first"}}));
    assert!(!app.client.as_ref().expect("a session").planning);
    let (rows, _) = render_text(&mut app, 120, 24);
    assert!(
        rows.join("\n").contains("Wait for the active turn first"),
        "{rows:#?}"
    );
}

#[test]
fn a_goal_that_outgrows_the_session_says_why_and_its_plan_starts_on_its_own() {
    use snout_agent::plan::{GOAL_PLAN_TOOL, PLAN_STARTED_EVENT};
    use snout_core::stream::{GOAL_PLAN_META, SESSION_GOAL_EVENT};

    let dir = tempfile::tempdir().expect("a temporary folder");
    let mut app = app_in(dir.path());
    let session = app.client.as_ref().expect("a session").session.clone();
    if let Some(client) = app.client.as_mut() {
        client.goal = Some("Retries spread out.".to_owned());
    }
    app.receive(&update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "g1", "title": GOAL_PLAN_TOOL,
        "status": "in_progress", "rawInput": {"reason": "Two parts build at once"}
    })));
    app.receive(&update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "g1", "status": "completed",
        "_meta": {(GOAL_PLAN_META): {"reason": "Two parts build at once", "snapshot": true}}
    })));
    // The skipped check of the goal that left is no news.
    app.receive(
        &json!({"jsonrpc": "2.0", "method": SESSION_GOAL_EVENT, "params": {
            "sessionId": session, "verdict": "unchecked", "reason": "The goal needs a plan"
        }}),
    );
    assert!(app.client.as_ref().expect("a session").planning);
    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(
        screen
            .contains("◇ Becomes a plan  Two parts build at once · from a snapshot of the changes"),
        "{screen}"
    );
    assert!(!screen.contains("Goal not checked"), "{screen}");
    assert!(!screen.contains(GOAL_PLAN_TOOL), "{screen}");
    assert!(rows[rows.len() - 2].contains("PLANNING"), "{rows:#?}");

    // The draft fit the settings, so its plan started without Start.
    write(&mut app, "w1", PLAN);
    app.receive(
        &json!({"jsonrpc": "2.0", "method": PLAN_STARTED_EVENT, "params": {
            "sessionId": session, "mode": "plan", "slug": "retry-jitter", "state": "running",
            "title": "Retry jitter", "tasks": 5, "groups": 3,
            "_meta": {(SESSION_GOAL_META): "Retries spread out.",
                      (SESSION_GOAL_OWNER_META): {"plan": "retry-jitter"}}
        }}),
    );
    let client = app.client.as_ref().expect("a session");
    assert!(!client.planning);
    assert_eq!(client.goal_plan.as_deref(), Some("retry-jitter"));
    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(
        screen.contains("◇ Plan  Retry jitter · rev 1 · started"),
        "{screen}"
    );
    assert!(
        screen.contains("◎ Goal set  on the plan · 5 tasks in 3 groups"),
        "{screen}"
    );
}
