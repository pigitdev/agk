use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use agenkitty_core::recipes::RECIPES_FILE;

use super::*;
use crate::app::plans::tests::{app_in, render_text};

const FILE: &str = "[test]\ndefault = [\"just test\"]\n\n[[test.scope]]                  # one crate\nname = \"tui\"\npaths = [\"crates/agk-tui/**\"]\nrun = [\"cargo nextest run -p agk-tui\"]\n\n[[test.scope]]\nname = \"site\"\ndir = \"vendor/site\"\nrun = [\"npm ci\", \"npm test\"]\n\n[ship]\nbefore = [\"just check\"]\n";

fn repository(text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a folder");
    std::fs::create_dir(dir.path().join(".agenkitty")).expect("Snout's folder");
    std::fs::write(dir.path().join(RECIPES_FILE), text).expect("the recipes");
    dir
}

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn recipes_open_beside_the_conversation_with_a_line_in_it() {
    let dir = repository(FILE);
    let mut app = app_in(dir.path());
    app.show_recipes();
    let (rows, _) = render_text(&mut app, 140, 30);
    let screen = rows.join("\n");
    assert!(
        screen.contains(
            "≡ recipes.toml shown in the aside · 2 test scopes · 1 in its own folder · ship"
        ),
        "{screen}"
    );
    assert!(screen.contains("≡ recipes.toml  ×"), "{screen}");
    assert!(screen.contains(".agenkitty/ · in the repo"), "{screen}");
    assert!(screen.contains("name = \"site\""), "{screen}");
    assert!(screen.contains("e edit in $EDITOR"), "{screen}");

    // A mistake shows as one line once the file is read again.
    std::fs::write(dir.path().join(RECIPES_FILE), "[test]\nnope = 1\n").expect("a mistake");
    app.plans.refresh_recipes(dir.path());
    let (rows, _) = render_text(&mut app, 200, 30);
    assert!(
        rows.iter().any(|row| row.contains("recipes.toml line 2: ")),
        "{rows:#?}"
    );
}

#[test]
fn a_long_file_says_what_is_below_and_scrolls_to_its_end() {
    let dir = repository(FILE);
    let mut app = app_in(dir.path());
    app.show_recipes();
    let (rows, _) = render_text(&mut app, 140, 14);
    assert!(
        rows.iter()
            .any(|row| row.contains("↓ 7 more lines · 1 more scope")),
        "{rows:#?}"
    );
    app.plans.key(press(KeyCode::End), dir.path());
    let (rows, _) = render_text(&mut app, 140, 14);
    assert!(
        rows.iter().any(|row| row.contains("before = [")),
        "{rows:#?}"
    );
}

#[test]
fn the_test_list_filters_picks_and_runs() {
    let recipes = agenkitty_core::recipes::parse(FILE).expect("it reads");
    let mut panel = TestPanel::new(&recipes);
    let ran = |outcome: Outcome| match outcome {
        Outcome::Run(scope) => scope,
        _ => panic!("it runs"),
    };
    assert_eq!(ran(panel.key(press(KeyCode::Enter))), "changed");
    for char in "npm".chars() {
        panel.key(press(KeyCode::Char(char)));
    }
    assert_eq!(ran(panel.key(press(KeyCode::Enter))), "site");

    let mut panel = TestPanel::new(&recipes);
    panel.key(press(KeyCode::Down));
    panel.key(press(KeyCode::Char(' ')));
    panel.key(press(KeyCode::Down));
    panel.key(press(KeyCode::Char(' ')));
    assert_eq!(ran(panel.key(press(KeyCode::Enter))), "tui, site");
}

#[tokio::test]
async fn test_alone_lists_what_can_run_and_missing_recipes_offer_to_write_them() {
    let dir = repository(FILE);
    let mut app = app_in(dir.path());
    app.test_command("").await.expect("it lists");
    let (rows, _) = render_text(&mut app, 100, 30);
    let screen = rows.join("\n");
    for text in ["changed files", "npm ci · npm test", "everything"] {
        assert!(screen.contains(text), "{screen}");
    }

    let empty = tempfile::tempdir().expect("a folder");
    let mut app = app_in(empty.path());
    app.show_recipes();
    let (rows, _) = render_text(&mut app, 140, 30);
    assert!(
        rows.iter()
            .any(|row| row.contains("ask Snout to write them")),
        "{rows:#?}"
    );
}
