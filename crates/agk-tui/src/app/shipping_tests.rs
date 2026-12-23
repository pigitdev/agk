use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

use agenkitty_core::ship::{SHIP_REPORT_META, SHIP_STATUS_EVENT, SHIP_TOOL};

use super::*;
use crate::app::plans::tests::{app_in, render_text};
use crate::app::plans::{PlanKeyAction, ShipAct};

fn press(app: &mut App<'_>, code: KeyCode) -> PlanKeyAction {
    let workspace = app.options.workspace.clone();
    app.plans
        .key(KeyEvent::new(code, KeyModifiers::NONE), &workspace)
}

fn hear(app: &mut App<'_>, changes: Value) {
    let mut status = json!({
        "id": "s1", "workspace": app.options.workspace, "branch": "fix/retry", "base": "main",
        "title": "Give the delay a floor", "body": "Why.", "state": "watching",
        "pullRequest": {"number": 212, "url": "https://github.com/o/r/pull/212", "draft": true},
        "startedAt": 100,
    });
    for (key, value) in changes.as_object().into_iter().flatten() {
        status[key] = value.clone();
    }
    app.receive(&json!({"method": SHIP_STATUS_EVENT, "params": status}));
}

fn screen(app: &mut App<'_>, width: u16) -> String {
    render_text(app, width, 40).0.join("\n")
}

#[test]
fn a_push_opens_its_ship_beside_the_conversation() {
    let dir = tempfile::tempdir().expect("a folder");
    let mut app = app_in(dir.path());
    // One from before says nothing in the conversation and opens nothing.
    hear(
        &mut app,
        json!({"id": "old", "branch": "old", "state": "merged", "endedAt": 160}),
    );
    assert!(!app.plans.open);

    app.receive(&json!({"method": "session/update", "params": {"update": {
        "sessionUpdate": "tool_call", "toolCallId": "1", "title": SHIP_TOOL,
        "rawInput": {"action": "push"}, "status": "in_progress"}}}));
    app.receive(&json!({"method": "session/update", "params": {"update": {
        "sessionUpdate": "tool_call_update", "toolCallId": "1", "status": "completed",
        "_meta": {SHIP_REPORT_META: {"action": "push", "branch": "fix/retry", "passed": true,
            "pull_request": {"number": 212, "url": "https://github.com/o/r/pull/212",
                "draft": true}}}}}}));
    hear(
        &mut app,
        json!({"state": "reviewing", "doing": "reading the change"}),
    );
    assert!(app.plans.open && !app.plans.focused);
    let shown = screen(&mut app, 160);
    for text in [
        "✓ ⇡ ship  pushed fix/retry · draft #212 opened",
        "⇡ Shipping #212  Give the delay a floor",
        "⇡ Ship · #212",
        "fix/retry → main",
        "▪ reading the change",
        "⇡ #212 shipping",
    ] {
        assert!(shown.contains(text), "{text}\n{shown}");
    }
}

#[test]
fn a_ship_shows_its_steps_and_the_keys_that_act_on_it() {
    let dir = tempfile::tempdir().expect("a folder");
    let mut app = app_in(dir.path());
    hear(&mut app, json!({}));
    let findings = json!([
        {"place": "src/retry.rs:48", "problem": "The delay can be zero.", "state": "fixed",
         "answer": "Fixed in b7d01f3"},
        {"place": "tests/retry.rs:12", "problem": "It may be slow.", "state": "not_real",
         "answer": "It runs in 4 ms"},
    ]);
    hear(
        &mut app,
        json!({
            "reader": "anthropic/claude-sonnet-5-6", "findings": findings,
            "checks": [{"name": "test (linux)", "state": "failed", "note": "fixed in c19e0a4"}],
            "remarks": [{"id": "c", "who": "dana", "state": "open", "text": "Why 1 ms?"}],
            "commits": [{"id": "b7d01f3aa", "subject": "Give it a floor"}],
            "cards": [{"id": 4, "title": "dana asks", "detail": "Why 1 ms?",
                "choices": ["Clocks tick", "I'll answer it myself"]}],
        }),
    );
    let shown = screen(&mut app, 160);
    assert!(shown.contains("⇡ #212 needs you  dana asks · "), "{shown}");

    // `^/` goes to what waits.
    app.plans.toggle_focus(dir.path());
    let shown = screen(&mut app, 200);
    for text in [
        "REVIEW · 2 found · 1 real",
        "read by claude-sonnet-5-6",
        "✓ src/retry.rs:48",
        "✗ test (linux)",
        "fixed in c19e0a4",
        "? dana",
        "b7d01f3  Give it a floor",
        "1-9 answer",
    ] {
        assert!(shown.contains(text), "{text}\n{shown}");
    }
    assert_eq!(
        press(&mut app, KeyCode::Char('2')),
        PlanKeyAction::Ship("s1".to_owned(), ShipAct::Answer { card: 4, choice: 2 })
    );
    assert!(matches!(
        press(&mut app, KeyCode::Char('3')),
        PlanKeyAction::Flash(_)
    ));

    // A finding opens, and goes back with the person's words.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(screen(&mut app, 200).contains("It runs in 4 ms"));
    press(&mut app, KeyCode::Char('r'));
    for char in "it is".chars() {
        press(&mut app, KeyCode::Char(char));
    }
    assert!(app.plans.paste(" slow\nhere"));
    assert!(screen(&mut app, 200).contains("SEND IT BACK"));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        PlanKeyAction::Ship(
            "s1".to_owned(),
            ShipAct::Reply {
                finding: 1,
                words: "it isslow here".to_owned()
            }
        )
    );

    // Stopping asks for the key again; the diff is asked for as it opens.
    assert!(matches!(
        press(&mut app, KeyCode::Char('S')),
        PlanKeyAction::Flash(_)
    ));
    assert_eq!(
        press(&mut app, KeyCode::Char('S')),
        PlanKeyAction::Ship("s1".to_owned(), ShipAct::Stop)
    );
    assert_eq!(
        press(&mut app, KeyCode::Tab),
        PlanKeyAction::Ship("s1".to_owned(), ShipAct::Diff)
    );
    app.plans
        .ships
        .requests
        .push((9, "s1".to_owned(), ShipAct::Diff));
    app.receive(&json!({"id": 9, "result": {"diff": "+a floor\n"}}));
    assert!(screen(&mut app, 200).contains("+a floor"));

    for width in [60, 90, 120] {
        screen(&mut app, width);
    }
}

#[test]
fn a_merge_ends_the_ship_and_the_list_keeps_it() {
    let dir = tempfile::tempdir().expect("a folder");
    let mut app = app_in(dir.path());
    hear(&mut app, json!({}));
    hear(&mut app, json!({"ready": true}));
    hear(
        &mut app,
        json!({"id": "s2", "branch": "other", "title": "Another", "pullRequest": null}),
    );
    hear(
        &mut app,
        json!({"state": "merged", "mergedBy": "mira", "endedAt": 160}),
    );
    app.plans.open_ships();
    let shown = screen(&mut app, 160);
    for text in [
        "✓ #212 is ready to merge",
        "✓ #212 merged by mira  Give the delay a floor",
        "⇡ Ships",
        "⇡ other watching",
    ] {
        assert!(shown.contains(text), "{text}\n{shown}");
    }
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let shown = screen(&mut app, 160);
    assert!(shown.contains("Merged by mira · 1m 00s"), "{shown}");
    assert_eq!(
        press(&mut app, KeyCode::Char('b')),
        PlanKeyAction::Ship("s1".to_owned(), ShipAct::Back)
    );
}
