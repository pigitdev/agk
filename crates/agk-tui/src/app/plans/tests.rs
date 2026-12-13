use std::path::Path;

use agenkitty_core::plan::{PLAN_DRAFT_STATUS_EVENT, PLANS_DIR, parse};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use serde_json::json;

use crate::accounts::{Account, AccountAccess};
use crate::acp::Client;
use crate::app::{App, ModelPreferences, Options, RequestKind, view};
use crate::machines::LocalMachine;
use crate::terminal::links::Links;
use crate::theme::Theme;

use super::drafting::DraftKey;
use super::layout::{MIN_MAIN_WIDTH, MIN_SIDE_WIDTH, MIN_SPLIT_WIDTH, PaneLayout};
use super::state::{PaneTab, PlanKeyAction, PlanPane};
use super::store::{PlanListStatus, scan_plans};

pub(super) const STACKED_REVIEWS_MD: &str = r#"---
plan: stacked-reviews
state: planning
coordinator:
  model: anthropic/sonnet-4.5
  effort: medium
workers:
  models: [anthropic/*, qwen/*]
  effort: high
at_once: 3
answers: not-critical
budget: 5.00
---

# Stacked reviews

## Goal
Reviews shows a stack of pull requests as one row, folded under its base.

## Tasks

### A · its tasks run at once
- [ ] 1 Find chains by base and head
- [ ] 2 Read the Reviews row model

### B · starts when A is taken
- [ ] 3 Fold a stack under its row
- [ ] 4 Keep the commit lane
- [ ] 5 Cover folded stacks with tests

### C · starts when B is taken
- [ ] 6 Photograph both themes

## Open questions
1. Does a stack of one pull request get a row of its own?
   1. Yes
   2. No, it stays a plain row
"#;

pub(super) const PLAIN_PLAN_MD: &str = r#"---
plan: docs-for-plan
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

# Docs for /plan

## Goal
Document /plan in the user guide.

## Tasks

### A · its tasks run at once
- [ ] 1 Write the /plan section
"#;

const DONE_PLAN_MD: &str = r#"---
plan: model-limits
state: done
coordinator:
  model: anthropic/sonnet-4.5
  effort: low
workers:
  models: [qwen/*]
  effort: low
at_once: 1
answers: none
---

# Model limits

## Goal
Track model limits.

## Tasks

### A · its tasks run at once
- [x] 1 Add model limits
"#;

pub(super) fn write_plan_file(workspace: &Path, filename: &str, content: &str) {
    let dir = workspace.join(PLANS_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(filename), content).unwrap();
}

pub(crate) fn app_in(workspace: &Path) -> App<'static> {
    let mut app = App::new(
        Options {
            workspace: workspace.to_path_buf(),
            thread: None,
            accounts: vec![Account {
                name: "Mock".to_owned(),
                kind: "mock".to_owned(),
                provider: "Mock".to_owned(),
                access: AccountAccess::NoKeyRequired,
                key_variable: None,
                models: vec!["local/default".to_owned()],
                base_url: None,
                endpoint: None,
                listed: true,
                key_help: None,
                saved: false,
            }],
            initial_account: 0,
            check_key: None,
            providers: Vec::new(),
            local_machine: LocalMachine::default(),
            machines: Vec::new(),
            ssh_hosts: Vec::new(),
            check_machine: None,
            machines_problem: None,
            refresh_local_machine: None,
        },
        &|_, _| unreachable!(),
        &|_| Ok(()),
        None,
        ModelPreferences::default(),
    );
    app.theme = Theme::Instrument;
    app.client = Some(Client::detached("anthropic/sonnet-4.5"));
    app
}

pub(crate) fn render_text(
    app: &mut App<'_>,
    width: u16,
    height: u16,
) -> (Vec<String>, ratatui::buffer::Buffer) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut links = Links::default();
    terminal
        .draw(|frame| view::draw(frame, app, &mut links))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let rows = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    (rows, buffer)
}

#[test]
fn side_pane_width_rules_cover_narrow_split_and_zoomed_widths() {
    // Below 101 columns: no split; focused side fills screen.
    assert_eq!(MIN_SPLIT_WIDTH, 101);
    for width in [60, 76, 99, 100] {
        let screen = Rect::new(0, 0, width, 30);
        assert_eq!(
            PaneLayout::compute(screen, true, true, false, None),
            PaneLayout::SideOnly(screen)
        );
        assert_eq!(
            PaneLayout::compute(screen, true, false, false, None),
            PaneLayout::MainOnly(screen)
        );
    }

    // At 101 columns: main == 64, divider == 1, side == 36.
    let PaneLayout::Split {
        main,
        divider,
        side,
    } = PaneLayout::compute(Rect::new(0, 0, 101, 30), true, true, false, None)
    else {
        panic!("101 cols must split");
    };
    assert_eq!((main.width, divider.width, side.width), (64, 1, 36));
    assert!(side.width >= MIN_SIDE_WIDTH);
    assert!(main.width >= MIN_MAIN_WIDTH);

    // At 120 and 150 columns: side is 1/3 of total width.
    for total in [120u16, 150, 180] {
        let PaneLayout::Split {
            main,
            divider,
            side,
        } = PaneLayout::compute(Rect::new(0, 0, total, 36), true, true, false, None)
        else {
            panic!("{total} cols must split");
        };
        assert_eq!(side.width, total / 3);
        assert_eq!(divider.width, 1);
        assert_eq!(main.width + divider.width + side.width, total);
        assert!(main.width >= MIN_MAIN_WIDTH);
        assert!(side.width >= MIN_SIDE_WIDTH);
    }

    // Zoomed always fills the screen.
    let wide = Rect::new(0, 0, 120, 36);
    assert_eq!(
        PaneLayout::compute(wide, true, true, true, None),
        PaneLayout::SideOnly(wide)
    );
}

#[test]
fn test_backend_renders_split_divider_doc_view_and_narrow_mode() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "stacked-reviews");

    // Wide 120x36: 79 main | 1 divider | 40 side.
    let (rows, buffer) = render_text(&mut app, 120, 36);
    assert_eq!(app.side_pane_area, Rect::new(80, 0, 40, 36));
    for y in 0..36 {
        assert_eq!(buffer[(79, y)].symbol(), "│", "divider at row {y}");
    }
    let full = rows.join("\n");
    assert!(full.contains("◇ Stacked reviews"), "{full}");
    assert!(full.contains("Planning · nothing runs"), "{full}");
    assert!(full.contains("Doc Run Script"), "{full}");
    assert!(full.contains("sonnet-4.5 · medium"), "{full}");
    assert!(full.contains("TASKS · 6 IN 3 GROUPS"), "{full}");
    assert!(
        full.contains("▌ ▪ 1 Find chains by base and head"),
        "{full}"
    );
    assert!(full.contains("OPEN QUESTION"), "{full}");
    assert!(
        full.contains("? Does a stack of one pull request"),
        "{full}"
    );
    assert!(full.contains("^/ main"), "{full}");

    // Narrow 76x30 (< 100 cols): no split, side pane takes full width, footer names conversation state.
    let (narrow_rows, _) = render_text(&mut app, 76, 30);
    assert_eq!(app.side_pane_area, Rect::new(0, 0, 76, 30));
    let last = narrow_rows.last().unwrap();
    assert!(last.contains("^/ conversation (idle)"), "{last}");
    assert!(!narrow_rows[0].contains("│"));

    // Zoom at 120x36: full width, chevron flips to ‹, footer says z back beside.
    app.plans.toggle_zoom();
    let (zoom_rows, _) = render_text(&mut app, 120, 36);
    assert_eq!(app.side_pane_area, Rect::new(0, 0, 120, 36));
    assert!(zoom_rows[0].contains("‹"), "{}", zoom_rows[0]);
    assert!(
        zoom_rows.last().unwrap().contains("z back beside"),
        "{}",
        zoom_rows.last().unwrap()
    );
}

#[tokio::test]
async fn ctrl_slash_switches_focus_and_preserves_main_draft() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    let mut app = app_in(dir.path());
    app.composer.replace("Keep my draft");
    app.plans.open_plan(dir.path(), "stacked-reviews");
    assert!(app.plans.focused);

    // Keys while side pane is focused do not alter main composer draft.
    app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))
        .await
        .unwrap();
    assert_eq!(app.composer.text(), "Keep my draft");

    // ^/ moves focus back to main; typing appends to main draft.
    let ctrl_slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::CONTROL);
    app.key(ctrl_slash).await.unwrap();
    assert!(!app.plans.focused);
    app.key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE))
        .await
        .unwrap();
    app.composer.finish_paste();
    assert_eq!(app.composer.text(), "Keep my draft!");

    // ^/ moves focus back to the side pane.
    app.key(ctrl_slash).await.unwrap();
    assert!(app.plans.focused);

    // Older terminals send ^/ as Ctrl+7, which switches panes while one is open.
    let ctrl_seven = KeyEvent::new(KeyCode::Char('7'), KeyModifiers::CONTROL);
    app.key(ctrl_seven).await.unwrap();
    assert!(!app.plans.focused);
    app.key(ctrl_seven).await.unwrap();
    assert!(app.plans.focused);
}

#[tokio::test]
async fn ctrl_seven_undoes_while_no_plan_pane_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    for ch in "hi".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE))
            .await
            .unwrap();
    }
    app.composer.finish_paste();
    assert_eq!(app.composer.text(), "hi");
    app.key(KeyEvent::new(KeyCode::Char('7'), KeyModifiers::CONTROL))
        .await
        .unwrap();
    assert!(!app.plans.open);
    assert_ne!(app.composer.text(), "hi");
}

#[tokio::test]
async fn a_new_plan_keeps_the_typed_message_and_undo_brings_a_command_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());

    app.composer.replace("Show stacked reviews as one row");
    app.plans.open_list(dir.path());
    app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(!app.plans.focused);
    assert_eq!(app.composer.text(), "/plan Show stacked reviews as one row");

    app.composer.replace("/model");
    app.plans.open_list(dir.path());
    app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
        .await
        .unwrap();
    assert_eq!(app.composer.text(), "/plan ");
    app.key(KeyEvent::new(KeyCode::Char('_'), KeyModifiers::CONTROL))
        .await
        .unwrap();
    assert_eq!(app.composer.text(), "/model");
}

#[tokio::test]
async fn a_long_plan_list_scrolls_to_the_selected_row_and_new_plan_is_a_row() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..30 {
        write_plan_file(
            dir.path(),
            &format!("plan-{index:02}.md"),
            &PLAIN_PLAN_MD
                .replace("plan: docs-for-plan", &format!("plan: plan-{index:02}"))
                .replace("# Docs for /plan", &format!("# Plan number {index:02}")),
        );
    }
    let mut app = app_in(dir.path());
    app.plans.open_list(dir.path());
    for _ in 0..40 {
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await
            .unwrap();
    }
    let Some(PaneTab::List { selected }) = app.plans.active() else {
        panic!("the list is open");
    };
    assert_eq!(*selected, 30);
    let last = app.plans.entries[29].title.clone();
    let (rows, _) = render_text(&mut app, 120, 20);
    let screen = rows.join("\n");
    assert!(screen.contains(&last), "{screen}");

    // Back at the top, Enter on "+ New plan" starts a plan in the composer.
    for _ in 0..40 {
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
            .await
            .unwrap();
    }
    let (rows, _) = render_text(&mut app, 120, 20);
    assert!(rows.join("\n").contains("+ New plan"));
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
    assert_eq!(app.composer.text(), "/plan ");
}

#[tokio::test]
async fn plan_list_sorts_needs_you_first_and_opens_selected_plan() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    write_plan_file(dir.path(), "model-limits.md", DONE_PLAN_MD);
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    write_plan_file(
        dir.path(),
        "broken.md",
        "---\nplan: broken\nstate: nope\n---\n",
    );

    let scanned = scan_plans(dir.path());
    assert_eq!(scanned.len(), 4);
    assert_eq!(scanned[0].slug, "stacked-reviews");
    assert_eq!(scanned[0].status, PlanListStatus::NeedsYou);
    assert_eq!(scanned[1].slug, "broken");
    assert_eq!(scanned[1].status, PlanListStatus::Failed);

    let mut app = app_in(dir.path());
    // `/plan` alone opens the list.
    app.composer.replace("/plan");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(app.plans.open && app.plans.focused);
    assert!(matches!(app.plans.active(), Some(PaneTab::List { .. })));

    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("◇ Plans"), "{screen}");
    assert!(screen.contains("+ New plan"), "{screen}");
    assert!(screen.contains("Stacked reviews"), "{screen}");
    assert!(screen.contains("needs you"), "{screen}");
    assert!(screen.contains("broken"), "{screen}");
    assert!(screen.contains("failed"), "{screen}");
    // Status line counts plans needing attention (stacked-reviews + broken = 2).
    assert!(screen.contains("▪ 2 plans need you"), "{screen}");

    // Enter opens Stacked reviews in Doc view.
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(matches!(
        app.plans.active(),
        Some(PaneTab::Plan { slug, .. }) if slug == "stacked-reviews"
    ));

    // Pressing `2` answers the open question and saves the decision to disk.
    app.key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE))
        .await
        .unwrap();
    let updated_raw =
        std::fs::read_to_string(dir.path().join(PLANS_DIR).join("stacked-reviews.md")).unwrap();
    let updated = parse(&updated_raw).unwrap();
    assert!(updated.open_questions.is_empty());
    assert_eq!(updated.decisions.len(), 1);
    assert!(
        updated.decisions[0]
            .text
            .contains("No, it stays a plain row")
    );

    // Closing the plan tab falls back to the List tab, and pressing `n` prefills `/plan `.
    app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(matches!(app.plans.active(), Some(PaneTab::List { .. })));
    app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(!app.plans.focused);
    assert_eq!(app.composer.text(), "/plan ");
}

#[test]
fn broken_plan_shows_parse_error_with_line_number_and_edit_action() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(
        dir.path(),
        "broken.md",
        "---\nplan: broken\nstate: nope\n---\n",
    );
    let mut app = app_in(dir.path());
    app.plans.open_plan(dir.path(), "broken");

    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("PARSE ERROR"), "{screen}");
    assert!(screen.contains("Line 3:"), "{screen}");

    let action = app.plans.key(
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
        dir.path(),
    );
    assert_eq!(
        action,
        PlanKeyAction::EditPlan(dir.path().join(PLANS_DIR).join("broken.md"))
    );
}

#[test]
fn drafting_view_transitions_to_doc_view_and_adds_transcript_notice() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.client.as_mut().unwrap().session = "session-1".to_owned();
    app.transcript
        .submit("/plan Show a stack of pull requests as one row");
    app.plans
        .start_drafting("Show a stack of pull requests as one row".to_owned(), 42);

    let (drafting_rows, _) = render_text(&mut app, 120, 36);
    let drafting_screen = drafting_rows.join("\n");
    assert!(
        drafting_screen.contains("◇ Drafting plan"),
        "{drafting_screen}"
    );
    assert!(
        drafting_screen.contains("Drafting · nothing runs"),
        "{drafting_screen}"
    );
    assert!(
        drafting_screen.contains("Show a stack of pull requests as one row"),
        "{drafting_screen}"
    );

    // agk names the draft at once, and later tells how it went.
    app.receive(&json!({"id": 42, "result": {"draftId": "draft-1", "state": "drafting"}}));
    assert!(app.plans.is_drafting());
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    app.receive(&drafted("draft-1", "session-1"));

    assert!(!app.plans.is_drafting());
    // The draft never takes the keys: the conversation kept them throughout.
    assert!(!app.plans.focused);
    app.plans.focused = true;
    let (done_rows, _) = render_text(&mut app, 120, 36);
    let done_screen = done_rows.join("\n");
    assert!(
        done_screen.contains("◇ Plan drafted  Stacked reviews"),
        "{done_screen}"
    );
    assert!(
        done_screen.contains("6 tasks in 3 groups · 1 open question"),
        "{done_screen}"
    );
    assert!(done_screen.contains("◇ Stacked reviews"), "{done_screen}");
    assert!(
        done_screen.contains("TASKS · 6 IN 3 GROUPS"),
        "{done_screen}"
    );
}

#[tokio::test]
async fn a_finished_draft_leaves_the_keys_with_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.composer.replace("my next message");
    app.plans.start_drafting("Stacked reviews".to_owned(), 7);
    assert!(!app.plans.focused);
    app.receive(&json!({"id": 7, "result": {"draftId": "draft-1"}}));
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    app.receive(&drafted("draft-1", "session-1"));
    assert!(!app.plans.focused);

    // A digit goes to the message, not to the plan's open question.
    app.key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE))
        .await
        .unwrap();
    app.composer.finish_paste();
    assert_eq!(app.composer.text(), "my next message2");
    let raw =
        std::fs::read_to_string(dir.path().join(PLANS_DIR).join("stacked-reviews.md")).unwrap();
    assert_eq!(parse(&raw).unwrap().open_questions.len(), 1);
}

#[test]
fn a_new_connection_frees_an_unanswered_request_but_a_named_draft_runs_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.plans.start_drafting("Stacked reviews".to_owned(), 3);
    app.plans.start_drafting("Release notes".to_owned(), 4);
    app.receive(&json!({"id": 4, "result": {"draftId": "draft-2"}}));
    app.plans.connection_changed();

    let errors: Vec<_> = app
        .plans
        .tabs
        .iter()
        .filter_map(|tab| match tab {
            PaneTab::Drafting { error, .. } => Some(error.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 2);
    assert!(errors[0].as_deref().unwrap().contains("Run /plan again"));
    // agk named the second draft, so it runs whatever the connection does.
    assert_eq!(errors[1], None);
    assert!(app.plans.is_drafting());

    // The new connection's request 3 is not the first draft's answer.
    app.receive(&json!({"id": 3, "result": {"draftId": "elsewhere"}}));
    assert!(!app.plans.awaits_draft(3));
    assert!(app.plans.tabs.iter().all(|tab| !matches!(
        tab,
        PaneTab::Drafting { key: DraftKey::Draft(id), .. } if id == "elsewhere"
    )));
}

#[tokio::test]
async fn a_failed_draft_offers_a_retry_and_running_again_clears_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.client.as_mut().unwrap().session = "session-1".to_owned();
    app.receive(&status("draft-1", "session-1", "failed"));
    let Some(PaneTab::Drafting { error, key, .. }) = app.plans.active() else {
        panic!("a failed draft of the session on screen gets a tab");
    };
    assert_eq!(error.as_deref(), Some("The model stopped"));
    assert_eq!(key, &DraftKey::Draft("draft-1".to_owned()));
    assert!(app.plans.open);

    app.plans.focused = true;
    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("r retry"), "{screen}");
    assert!(screen.contains("x let go"), "{screen}");

    let workspace = dir.path().to_path_buf();
    assert_eq!(
        app.plans.key(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
            &workspace
        ),
        PlanKeyAction::RetryDraft("draft-1".to_owned())
    );
    app.receive(&status("draft-1", "session-1", "drafting"));
    assert!(app.plans.is_drafting());
}

#[test]
fn another_sessions_draft_shows_only_if_this_screen_follows_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.client.as_mut().unwrap().session = "session-2".to_owned();
    app.receive(&status("draft-1", "session-1", "drafting"));
    assert!(app.plans.tabs.is_empty());

    // Its plan is written all the same, and listed.
    write_plan_file(dir.path(), "stacked-reviews.md", STACKED_REVIEWS_MD);
    app.receive(&drafted("draft-1", "session-1"));
    assert!(app.plans.tabs.is_empty());
    assert_eq!(app.plans.counts().total, 1);
    let (rows, _) = render_text(&mut app, 120, 30);
    assert!(!rows.join("\n").contains("◇ Plan drafted"));
}

#[test]
fn a_replayed_draft_shows_its_prompt_and_plan_in_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let mut started = status("draft-1", "session-1", "started");
    started["params"]["replayed"] = json!(true);
    let mut done = drafted("draft-1", "session-1");
    done["params"]["replayed"] = json!(true);
    app.receive(&started);
    app.receive(&done);

    // A replay opens no tab: the draft is over.
    assert!(app.plans.tabs.is_empty());
    let (rows, _) = render_text(&mut app, 120, 30);
    let screen = rows.join("\n");
    assert!(screen.contains("/plan Stacked reviews"), "{screen}");
    assert!(
        screen.contains("◇ Plan drafted  Stacked reviews"),
        "{screen}"
    );
}

fn status(draft: &str, session: &str, state: &str) -> serde_json::Value {
    let mut params = json!({
        "draftId": draft, "sessionId": session, "prompt": "Stacked reviews",
        "startedAtMs": 1, "state": state,
    });
    if state == "failed" {
        params["error"] = json!("The model stopped");
    }
    json!({"jsonrpc": "2.0", "method": PLAN_DRAFT_STATUS_EVENT, "params": params})
}

fn drafted(draft: &str, session: &str) -> serde_json::Value {
    let mut frame = status(draft, session, "drafted");
    frame["params"]["result"] = json!({
        "slug": "stacked-reviews",
        "title": "Stacked reviews",
        "path": ".agenkitty/plans/stacked-reviews.md",
        "scriptPath": ".agenkitty/plans/stacked-reviews.js",
        "taskCount": 6,
        "groupCount": 3,
        "openQuestionCount": 1
    });
    frame
}

#[test]
fn status_line_keeps_plan_count_when_side_pane_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    write_plan_file(dir.path(), "docs-for-plan.md", PLAIN_PLAN_MD);
    let mut app = app_in(dir.path());
    assert!(!app.plans.open);

    let (rows, _) = render_text(&mut app, 120, 24);
    let status = &rows[rows.len() - 2];
    assert!(status.contains("◇ 1 plan"), "{status}");

    // Opening and closing a tab leaves no open pane, but keeps the count.
    let mut pane = PlanPane::default();
    pane.open_plan(dir.path(), "docs-for-plan");
    pane.close_active_tab();
    assert!(!pane.open);
    assert_eq!(pane.counts().total, 1);
}

#[tokio::test]
async fn plan_with_words_waits_for_the_reply_and_the_list_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.request = Some((9, RequestKind::Prompt));

    app.composer.replace("/plan Stacked reviews");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(!app.plans.is_drafting());
    assert_eq!(app.composer.text(), "/plan Stacked reviews");
    let flash = app.flash.as_ref().map(|flash| flash.text.clone());
    assert!(
        flash
            .as_deref()
            .is_some_and(|text| text.contains("when the current turn finishes")),
        "{flash:?}"
    );

    app.composer.replace("/plan");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();
    assert!(app.plans.open && matches!(app.plans.active(), Some(PaneTab::List { .. })));
}
