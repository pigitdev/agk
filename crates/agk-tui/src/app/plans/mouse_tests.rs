use std::sync::{Arc, Mutex};

use agenkitty_core::plan::{PLANS_DIR, parse};
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::app::App;

use super::divider::width_for_share;
use super::state::PaneTab;
use super::tests::{PLAIN_PLAN_MD, STACKED_REVIEWS_MD, app_in, render_text, write_plan_file};

const MARKDOWN_PLAN_MD: &str = r#"---
plan: markdown-plan
state: planning
coordinator:
  model: anthropic/sonnet-4.5
  effort: low
workers:
  models: [qwen/*]
  effort: medium
at_once: 2
answers: all
---

# Markdown plan

## Goal
Keep **every** reply whole in `map_agent_event`.

- first point
- second point

## Tasks

### A · its tasks run at once
- [ ] 1 Remove the cap in `redact_text`

## Open questions
1. Which `Redactor` method keeps text whole?
   1. `text`
   2. `json`
2. Should the second question be clickable?
   1. Yes
   2. No
"#;

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

async fn click(app: &mut App<'_>, column: u16, row: u16) {
    let left = MouseButton::Left;
    app.event(mouse(MouseEventKind::Down(left), column, row))
        .await
        .expect("a press is handled");
    app.event(mouse(MouseEventKind::Up(left), column, row))
        .await
        .expect("a release is handled");
}

/// The screen position of the first `needle` at or after column `from`.
fn find(rows: &[String], needle: &str, from: usize) -> (u16, u16) {
    for (y, row) in rows.iter().enumerate() {
        let cells: Vec<char> = row.chars().collect();
        let needle: Vec<char> = needle.chars().collect();
        for x in from..cells.len().saturating_sub(needle.len() - 1) {
            if cells[x..x + needle.len()] == needle[..] {
                return (x as u16, y as u16);
            }
        }
    }
    panic!("{needle:?} is not on screen:\n{}", rows.join("\n"));
}

#[tokio::test]
async fn dragging_the_divider_resizes_the_pane_and_saves_its_share() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    let mut app = app_in(dir.path());
    let saved = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&saved);
    let save: &'static dyn Fn(f64) -> anyhow::Result<()> = Box::leak(Box::new(move |share| {
        record.lock().unwrap().push(share);
        Ok(())
    }));
    app.save_side_pane_share = Some(save);
    app.plans.open_plan(dir.path(), "stacked-reviews");

    render_text(&mut app, 120, 36);
    assert_eq!(app.divider_area, Rect::new(79, 0, 1, 36));
    assert_eq!(app.side_pane_area.width, 40);

    let left = MouseButton::Left;
    app.event(mouse(MouseEventKind::Down(left), 79, 10))
        .await
        .unwrap();
    app.event(mouse(MouseEventKind::Drag(left), 69, 12))
        .await
        .unwrap();
    // The pane follows the pointer before the button is released.
    let (_, buffer) = render_text(&mut app, 120, 36);
    assert_eq!(app.side_pane_area, Rect::new(70, 0, 50, 36));
    assert_eq!(buffer[(69, 0)].symbol(), "│");
    assert!(saved.lock().unwrap().is_empty());

    // Past the edges the pane stops at its narrowest and widest.
    app.event(mouse(MouseEventKind::Drag(left), 0, 12))
        .await
        .unwrap();
    render_text(&mut app, 120, 36);
    assert_eq!(app.side_pane_area.width, 120 - 1 - 64);
    app.event(mouse(MouseEventKind::Drag(left), 119, 12))
        .await
        .unwrap();
    render_text(&mut app, 120, 36);
    assert_eq!(app.side_pane_area.width, 36);

    app.event(mouse(MouseEventKind::Drag(left), 69, 12))
        .await
        .unwrap();
    app.event(mouse(MouseEventKind::Up(left), 69, 12))
        .await
        .unwrap();
    assert_eq!(*saved.lock().unwrap(), vec![50.0 / 120.0]);
    assert!(!app.plans.is_dragging());

    // The saved share scales with the screen.
    render_text(&mut app, 240, 36);
    assert_eq!(app.side_pane_area.width, 100);

    // A release the terminal never reported ends the drag on the next move.
    render_text(&mut app, 120, 36);
    app.event(mouse(MouseEventKind::Down(left), 69, 3))
        .await
        .unwrap();
    app.event(mouse(MouseEventKind::Drag(left), 74, 3))
        .await
        .unwrap();
    app.event(mouse(MouseEventKind::Moved, 40, 3))
        .await
        .unwrap();
    assert!(!app.plans.is_dragging());
    assert_eq!(saved.lock().unwrap().last(), Some(&(45.0 / 120.0)));

    // A press on the divider that doesn't move saves nothing.
    render_text(&mut app, 120, 36);
    assert_eq!(app.divider_area.x, 74);
    click(&mut app, 74, 3).await;
    assert_eq!(saved.lock().unwrap().len(), 2);
}

#[test]
fn a_saved_share_rounds_to_whole_columns() {
    assert_eq!(width_for_share(50.0 / 120.0, 120), 50);
    assert_eq!(width_for_share(1.0 / 3.0, 100), 33);
    assert_eq!(width_for_share(2.0, 100), 100);
}

#[tokio::test]
async fn clicks_open_rows_answer_questions_and_close_tabs() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    write_plan_file(dir.path(), "markdown-plan.md", MARKDOWN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_list(dir.path());
    app.plans.focused = false;

    // A click on a plan row opens it and moves focus to the pane.
    let (rows, _) = render_text(&mut app, 120, 36);
    let (x, y) = find(&rows, "Markdown plan", 80);
    click(&mut app, x, y).await;
    assert!(app.plans.focused);
    assert!(matches!(
        app.plans.active(),
        Some(PaneTab::Plan { slug, .. }) if slug == "markdown-plan"
    ));

    // A click on a choice of the second question answers that question.
    let (rows, _) = render_text(&mut app, 120, 36);
    let (question_x, question_y) = find(&rows, "? Should the second", 80);
    let (x, y) = find(
        &rows[usize::from(question_y)..],
        "1 Yes",
        usize::from(question_x),
    );
    click(&mut app, x + 2, question_y + y).await;
    let saved =
        std::fs::read_to_string(dir.path().join(PLANS_DIR).join("markdown-plan.md")).unwrap();
    let plan = parse(&saved).unwrap();
    assert_eq!(plan.open_questions.len(), 1);
    assert!(
        plan.decisions[0].text.contains("clickable? -> Yes"),
        "{saved}"
    );

    // A press that leaves its target before the release does nothing.
    let (rows, _) = render_text(&mut app, 120, 36);
    let (x, y) = find(&rows, "×", 80);
    let left = MouseButton::Left;
    app.event(mouse(MouseEventKind::Down(left), x, y))
        .await
        .unwrap();
    app.event(mouse(MouseEventKind::Drag(left), x, y + 5))
        .await
        .unwrap();
    app.event(mouse(MouseEventKind::Up(left), x, y + 5))
        .await
        .unwrap();
    assert!(matches!(app.plans.active(), Some(PaneTab::Plan { .. })));

    // × closes the plan tab, back to the list.
    click(&mut app, x, y).await;
    assert!(matches!(app.plans.active(), Some(PaneTab::List { .. })));

    // A footer key does what the key does: n starts a new plan.
    let (rows, _) = render_text(&mut app, 120, 36);
    let (x, y) = find(&rows, "n new", 80);
    click(&mut app, x, y).await;
    assert!(!app.plans.focused);
    assert_eq!(app.composer.text(), "/plan ");
}

#[tokio::test]
async fn a_click_in_the_conversation_moves_focus_back() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "stacked-reviews");
    app.transcript
        .update(&serde_json::json!({"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":"Hello from the conversation"}}));
    render_text(&mut app, 120, 36);
    assert!(app.plans.focused);
    let area = app.transcript_area;
    assert!(area.width > 0, "the conversation is drawn");
    click(&mut app, area.x + 2, area.y + 1).await;
    assert!(!app.plans.focused);
}

#[test]
fn the_plan_doc_shows_markdown_like_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "markdown-plan.md", MARKDOWN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "markdown-plan");
    // 180 columns give the pane 60, so nothing below wraps.
    let (rows, buffer) = render_text(&mut app, 180, 36);
    let screen = rows.join("\n");

    assert!(
        screen.contains("Keep every reply whole in map_agent_event."),
        "{screen}"
    );
    assert!(screen.contains("• first point"), "{screen}");
    assert!(
        screen.contains("1 Remove the cap in redact_text"),
        "{screen}"
    );
    assert!(
        screen.contains("? Which Redactor method keeps text whole?"),
        "{screen}"
    );
    assert!(!screen.contains('`'), "{screen}");
    assert!(!screen.contains("**"), "{screen}");

    // Code and bold are styled, not plain text.
    let (x, y) = find(&rows, "map_agent_event", 120);
    let (plain_x, _) = find(&rows, "reply", 120);
    assert_ne!(buffer[(x, y)].style(), buffer[(plain_x, y)].style());
    let (bold_x, _) = find(&rows, "every", 120);
    assert_ne!(buffer[(bold_x, y)].style(), buffer[(plain_x, y)].style());
}

#[tokio::test]
async fn a_drag_in_a_plan_copies_its_text_and_a_click_still_answers() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "markdown-plan.md", MARKDOWN_PLAN_MD);
    let mut app = app_in(dir.path());
    app.plans.open_list(dir.path());
    let (rows, _) = render_text(&mut app, 120, 36);
    let (x, y) = find(&rows, "Markdown plan", 80);
    click(&mut app, x, y).await;

    let (rows, _) = render_text(&mut app, 120, 36);
    let (x, y) = find(&rows, "Keep every", 80);
    // The goal wraps, so the drag ends on the next row.
    let (end, end_y) = find(&rows, "map_agent_event", 80);
    let left = MouseButton::Left;
    for kind in [
        MouseEventKind::Down(left),
        MouseEventKind::Drag(left),
        MouseEventKind::Up(left),
    ] {
        let (column, row) = if kind == MouseEventKind::Down(left) {
            (x, y)
        } else {
            (end + 14, end_y)
        };
        app.event(mouse(kind, column, row))
            .await
            .expect("the drag is handled");
    }
    render_text(&mut app, 120, 36);
    assert_eq!(
        app.plans.selector.text(),
        "Keep every reply whole in map_agent_event"
    );
    app.copy_drawn_selection();
    assert!(app.clipboard.is_copying());

    // A plain click on a choice still answers its question.
    let (rows, _) = render_text(&mut app, 120, 36);
    let (question_x, question_y) = find(&rows, "? Should the second", 80);
    let (x, y) = find(
        &rows[usize::from(question_y)..],
        "1 Yes",
        usize::from(question_x),
    );
    click(&mut app, x + 2, question_y + y).await;
    assert!(!app.plans.selector.is_active());
    let saved =
        std::fs::read_to_string(dir.path().join(PLANS_DIR).join("markdown-plan.md")).unwrap();
    assert!(saved.contains("clickable? -> Yes"), "{saved}");
}

/// A plan with more progress notes than the pane shows at once.
fn noted_plan(notes: usize) -> String {
    let mut plan = MARKDOWN_PLAN_MD.replace(
        "## Open questions\n1. Which `Redactor` method keeps text whole?\n   1. `text`\n   2. `json`\n2. Should the second question be clickable?\n   1. Yes\n   2. No\n",
        "## Progress\n- 09:00 Started on plan/markdown-plan — e19beb2\n",
    );
    for at in 1..notes {
        plan.push_str(&format!(
            "- 09:{at:02} Learned: task 1 runs again — qwen/glm · low\n  Try {at} failed. It runs again.\n"
        ));
    }
    plan
}

fn press(app: &mut App<'_>, code: crossterm::event::KeyCode, dir: &std::path::Path) {
    let key = crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
    app.plans.key(key, dir);
}

#[tokio::test]
async fn the_newest_note_stays_in_reach_and_follows_at_the_end() {
    use crossterm::event::KeyCode;
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "markdown-plan.md", &noted_plan(12));
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "markdown-plan");
    app.plans.focused = true;

    // At the top of the doc, the last row leads back to the newest note.
    let (rows, _) = render_text(&mut app, 180, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("↓ newest  End"), "{screen}");
    assert!(screen.contains("End newest"), "{screen}");

    // End jumps to the newest note, which is picked, and the doc follows.
    press(&mut app, KeyCode::End, dir.path());
    let (rows, _) = render_text(&mut app, 180, 30);
    let screen = rows.join("\n");
    assert!(
        screen.contains("09:11  learned  task ▪1 runs again"),
        "{screen}"
    );
    assert!(screen.contains("at the end"), "{screen}");
    assert!(screen.contains("⏎ open"), "{screen}");
    assert!(screen.contains("t task 1"), "{screen}");
    assert!(!screen.contains("↓ newest"), "{screen}");

    // A new note at the end scrolls in and takes the pick.
    let more = noted_plan(12) + "- 09:30 Taken: group A — 4e1a9c2\n";
    write_plan_file(dir.path(), "markdown-plan.md", &more);
    app.plans.refresh(dir.path());
    let (rows, _) = render_text(&mut app, 180, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("09:30  taken    group A"), "{screen}");
    let Some(PaneTab::Plan { notes, .. }) = app.plans.active() else {
        panic!("the plan is open");
    };
    assert_eq!(notes.selected, Some(12));

    // Scrolled up, a new note only changes the count on the button.
    for _ in 0..6 {
        press(&mut app, KeyCode::Up, dir.path());
    }
    let (_, _) = render_text(&mut app, 180, 30);
    let more = more + "- 09:31 Started task 2 in group A\n";
    write_plan_file(dir.path(), "markdown-plan.md", &more);
    app.plans.refresh(dir.path());
    let (rows, _) = render_text(&mut app, 180, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("↓ 1 new  End"), "{screen}");
    let Some(PaneTab::Plan { notes, .. }) = app.plans.active() else {
        panic!("the plan is open");
    };
    assert_eq!(
        notes.selected,
        Some(6),
        "the pick stays where the reader put it"
    );

    // ⏎ opens the picked note in place, and c copies it as the file has it.
    press(&mut app, KeyCode::Enter, dir.path());
    let (rows, _) = render_text(&mut app, 180, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("⏎ fold"), "{screen}");
    assert!(
        rows.iter()
            .any(|row| row.trim_end().ends_with("  Try 6 failed.")),
        "a sentence to a line: {screen}"
    );
    assert!(
        rows.iter()
            .any(|row| row.trim_end().ends_with("  It runs again.")),
        "{screen}"
    );
    let action = app.plans.key(
        crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
        dir.path(),
    );
    assert_eq!(
        action,
        super::state::PlanKeyAction::Copy(
            "- 09:06 Learned: task 1 runs again — qwen/glm · low\n  Try 6 failed. It runs again."
                .to_owned()
        )
    );
}
