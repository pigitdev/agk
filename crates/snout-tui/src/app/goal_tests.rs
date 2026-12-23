//! `/goal` in the TUI: the command, Snout's answer, and each check in the
//! transcript and the status line.

use serde_json::json;
use snout_core::stream::{SESSION_GOAL_EVENT, SESSION_GOAL_META};

use super::commands::BuiltIn;
use super::plans::tests::{app_in, render_text};

fn status_line(rows: &[String]) -> &str {
    &rows[rows.len() - 2]
}

#[test]
fn goal_takes_a_condition() {
    assert_eq!(
        BuiltIn::parse("/goal cargo test passes"),
        Some((BuiltIn::Goal, "cargo test passes"))
    );
    assert!(BuiltIn::Goal.accepts_args());
    assert!(!BuiltIn::Goal.runs_while_waiting());
}

#[test]
fn each_check_shows_in_the_transcript_and_a_goal_met_is_done_with() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let mut app = app_in(dir.path());
    app.goal_request = Some(9);
    app.receive(&json!({
        "jsonrpc": "2.0", "id": 9,
        "result": {"configOptions": [], "_meta": {(SESSION_GOAL_META): "notes.txt exists"}}
    }));
    assert_eq!(
        app.client
            .as_ref()
            .and_then(|client| client.goal.as_deref()),
        Some("notes.txt exists")
    );
    let (rows, _) = render_text(&mut app, 100, 24);
    assert!(status_line(&rows).contains("◎ goal"), "{rows:#?}");

    app.receive(&json!({
        "jsonrpc": "2.0", "method": SESSION_GOAL_EVENT,
        "params": {"sessionId": "", "verdict": "not_yet", "reason": "No file yet"}
    }));
    let (rows, _) = render_text(&mut app, 100, 24);
    let screen = rows.join("\n");
    assert!(screen.contains("◎ Not there yet  No file yet"), "{screen}");
    assert!(status_line(&rows).contains("◎ goal"));

    app.receive(&json!({
        "jsonrpc": "2.0", "method": SESSION_GOAL_EVENT,
        "params": {"sessionId": "", "verdict": "met", "reason": "notes.txt is there"}
    }));
    let (rows, _) = render_text(&mut app, 100, 24);
    let screen = rows.join("\n");
    assert!(
        screen.contains("◎ Goal met  notes.txt is there"),
        "{screen}"
    );
    assert!(!status_line(&rows).contains("◎ goal"), "{screen}");
    assert_eq!(
        app.client.as_ref().and_then(|client| client.goal.clone()),
        None
    );

    // Another session's checks aren't this one's.
    app.receive(&json!({
        "jsonrpc": "2.0", "method": SESSION_GOAL_EVENT,
        "params": {"sessionId": "other", "verdict": "stuck", "reason": "Needs a key"}
    }));
    let (rows, _) = render_text(&mut app, 100, 24);
    assert!(!rows.join("\n").contains("Needs a key"));
}

#[test]
fn a_goal_snout_refuses_says_why_and_keeps_the_last_one() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let mut app = app_in(dir.path());
    if let Some(client) = app.client.as_mut() {
        client.goal = Some("tests pass".to_owned());
    }
    app.goal_request = Some(4);
    app.receive(&json!({
        "jsonrpc": "2.0", "id": 4,
        "error": {"code": -32010, "message": "Wait for the active turn before changing settings"}
    }));
    assert_eq!(
        app.client
            .as_ref()
            .and_then(|client| client.goal.as_deref()),
        Some("tests pass")
    );
    assert_eq!(app.goal_request, None);
    let (rows, _) = render_text(&mut app, 120, 24);
    assert!(
        rows.join("\n")
            .contains("Goal not set: Wait for the active turn"),
        "{rows:#?}"
    );
}

/// The run of the plan `big`, with `taken` of its two tasks taken.
fn big_run(
    workspace: &std::path::Path,
    state: &str,
    taken: usize,
    cards: bool,
) -> serde_json::Value {
    let tasks: Vec<_> = (1..=2)
        .map(|number| {
            json!({
                "number": number, "group": "A", "title": "Build it", "model": "qwen/coder",
                "effort": "low", "state": if number <= taken { "taken" } else { "working" },
                "attempt": 1, "timeline": []
            })
        })
        .collect();
    let cards = if cards {
        json!([{"id": 1, "task": 2, "title": "Asks to use fs.write", "choices": ["Allow", "Deny"]}])
    } else {
        json!([])
    };
    json!({
        "jsonrpc": "2.0", "method": snout_agent::plan::PLAN_RUN_STATUS_EVENT,
        "params": {
            "slug": "big", "title": "Every crate builds", "workspace": workspace.display().to_string(),
            "state": state, "step": 0, "steps": [], "tasks": tasks, "cards": cards
        }
    })
}

#[tokio::test]
async fn a_goal_on_a_plan_shows_how_the_plan_goes_and_leaves_with_it() {
    use snout_core::stream::SESSION_GOAL_OWNER_META;

    let dir = tempfile::tempdir().expect("a temporary folder");
    let mut app = app_in(dir.path());
    let goal_of = |app: &super::App<'_>| {
        app.client
            .as_ref()
            .map(|client| (client.goal.clone(), client.goal_plan.clone()))
    };

    // Starting the plan hands it the goal.
    app.plans.run_requests.push((5, "big".to_owned()));
    app.receive(&json!({
        "jsonrpc": "2.0", "id": 5,
        "result": {"slug": "big", "state": "running", "_meta": {
            (SESSION_GOAL_META): "Every crate builds",
            (SESSION_GOAL_OWNER_META): {"plan": "big"}
        }}
    }));
    assert_eq!(
        goal_of(&app),
        Some((
            Some("Every crate builds".to_owned()),
            Some("big".to_owned())
        ))
    );
    let (rows, _) = render_text(&mut app, 120, 24);
    assert!(status_line(&rows).contains("◎ goal · plan"), "{rows:#?}");

    // The status line follows the run.
    app.receive(&big_run(dir.path(), "running", 1, false));
    let (rows, _) = render_text(&mut app, 120, 24);
    assert!(
        status_line(&rows).contains("◎ goal · plan · 1 of 2"),
        "{rows:#?}"
    );
    app.receive(&big_run(dir.path(), "running", 1, true));
    let (rows, _) = render_text(&mut app, 120, 24);
    assert!(
        status_line(&rows).contains("◎ goal · plan needs you"),
        "{rows:#?}"
    );
    // The plan carries the goal, so the goal is what waits on the person.
    let screen = rows.join("\n");
    assert!(
        screen.contains("◎ Goal needs you  ◇ Every crate builds · "),
        "{screen}"
    );
    assert!(screen.contains("to answer"), "{screen}");
    assert!(!screen.contains("Plan needs you"), "{screen}");
    app.receive(&big_run(dir.path(), "paused", 1, false));
    let (rows, _) = render_text(&mut app, 120, 24);
    assert!(
        status_line(&rows).contains("◎ goal · plan · paused"),
        "{rows:#?}"
    );

    // Another goal waits until this one is cleared; nothing goes to Snout.
    app.goal_command("tests pass").await.unwrap();
    assert_eq!(app.goal_request, None);
    let (rows, _) = render_text(&mut app, 120, 24);
    assert!(
        rows.join("\n").contains(super::goal::GOAL_ON_A_PLAN),
        "{rows:#?}"
    );

    // /goal clear stops the plan, and the transcript says so.
    app.goal_request = Some(6);
    app.receive(&json!({"jsonrpc": "2.0", "id": 6, "result": {"configOptions": [], "_meta": {}}}));
    assert_eq!(goal_of(&app), Some((None, None)));
    let (rows, _) = render_text(&mut app, 120, 24);
    let screen = rows.join("\n");
    assert!(
        screen.contains("◎ Goal cleared  ◇ Every crate builds stopped"),
        "{screen}"
    );
    assert!(!status_line(&rows).contains("◎ goal"), "{screen}");

    // A plan that is done met its goal; one stopped elsewhere cleared it.
    for (verdict, line) in [
        ("met", "◎ Goal met  ◇ Every crate builds"),
        ("cleared", "◎ Goal cleared  ◇ Every crate builds stopped"),
    ] {
        if let Some(client) = app.client.as_mut() {
            client.goal = Some("Every crate builds".to_owned());
            client.goal_plan = Some("big".to_owned());
        }
        app.receive(&json!({
            "jsonrpc": "2.0", "method": SESSION_GOAL_EVENT,
            "params": {"sessionId": "", "verdict": verdict, "reason": "",
                       "plan": "big", "title": "Every crate builds"}
        }));
        assert_eq!(goal_of(&app), Some((None, None)));
        let (rows, _) = render_text(&mut app, 120, 40);
        assert!(rows.join("\n").contains(line), "{rows:#?}");
    }

    // Deleting the plan takes the goal with it.
    if let Some(client) = app.client.as_mut() {
        client.goal = Some("Every crate builds".to_owned());
        client.goal_plan = Some("big".to_owned());
    }
    app.plans.delete_requests.push((7, "big".to_owned()));
    app.receive(&json!({"jsonrpc": "2.0", "id": 7, "result": {"slug": "big", "kept": []}}));
    assert_eq!(goal_of(&app), Some((None, None)));
}
