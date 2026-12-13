//! `/goal` in the TUI: the command, agk's answer, and each check in the
//! transcript and the status line.

use agk_core::stream::{SESSION_GOAL_EVENT, SESSION_GOAL_META};
use serde_json::json;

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
fn a_goal_agk_refuses_says_why_and_keeps_the_last_one() {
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
