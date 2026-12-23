use agenkitty_core::ToolMode;
use agenkitty_core::config::PolicyConfigSection;
use agenkitty_core::recipes::TEST_TOOL;

use super::*;
use crate::recipes::{is_recipes_path, recipes_after};

const FILE: &str = "[test]\ndefault = [\"just test\"]\n";

fn repository(text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a folder");
    std::fs::create_dir(dir.path().join(".agenkitty")).expect("Snout's folder");
    std::fs::write(dir.path().join(RECIPES_FILE), text).expect("the recipes");
    dir
}

fn policy(command_mode: Option<ToolMode>) -> PolicyEvaluator {
    PolicyEvaluator::new(
        PolicyConfigSection {
            command_mode,
            ..Default::default()
        },
        crate::tools::builtin_tool_specs(),
    )
}

#[test]
fn recipes_the_person_trusts_run_until_they_change() {
    let dir = repository(FILE);
    let state = tempfile::tempdir().expect("a state folder");
    let trust = RecipeTrust::new(state.path().join("recipe-trust.json"));
    // A made-up hash from the model is replaced.
    let call = ToolCall::new("1", TEST_TOOL, json!({"scope": "all", "recipes": "mine"}));
    let manual = Some(ToolProfile::Configured);
    let decide = || gate(&policy(None), manual, dir.path(), Some(&trust), &call);
    let run = Gate::Run(json!({"scope": "all", "recipes": recipes_hash(FILE)}));

    let Gate::Ask {
        detail, args, text, ..
    } = decide()
    else {
        panic!("new recipes ask");
    };
    assert_eq!(detail, json!({"scope": "all", "commands": ["just test"]}));
    assert_eq!(Gate::Run(args), run);
    trust
        .trust(dir.path(), &text.expect("the recipes"))
        .expect("they are trusted");
    assert_eq!(decide(), run);

    // A project that asks before commands still does.
    let asks = policy(Some(ToolMode::Ask));
    assert!(matches!(
        gate(&asks, manual, dir.path(), Some(&trust), &call),
        Gate::Ask { .. }
    ));
    let denies = policy(Some(ToolMode::Deny));
    assert!(matches!(
        gate(&denies, manual, dir.path(), Some(&trust), &call),
        Gate::Block(_)
    ));

    std::fs::write(dir.path().join(RECIPES_FILE), "[test]\ndefault = [\"x\"]\n")
        .expect("they change");
    assert!(matches!(decide(), Gate::Ask { .. }));
}

#[cfg(target_os = "linux")]
#[test]
fn auto_runs_confined_recipes_and_asks_about_ones_that_change_git() {
    if !crate::tools::process::auto_runs_script("true") {
        return;
    }
    let auto = Some(ToolProfile::Auto);
    let call = ToolCall::new("1", TEST_TOOL, json!({}));
    let dir = repository(FILE);
    assert!(matches!(
        gate(&policy(None), auto, dir.path(), None, &call),
        Gate::Run(_)
    ));
    let dir = repository("[test]\ndefault = [\"make && git push\"]\n");
    assert!(matches!(
        gate(&policy(None), auto, dir.path(), None, &call),
        Gate::Ask { .. }
    ));
}

#[test]
fn every_way_of_editing_the_recipes_is_seen() {
    let dir = repository(FILE);
    let root = dir.path();
    for path in [
        ".agenkitty/recipes.toml",
        "./.agenkitty/recipes.toml",
        "src/../.agenkitty/recipes.toml",
        ".Agenkitty/Recipes.toml",
    ] {
        assert!(is_recipes_path(root, path), "{path}");
    }
    let whole = root.join(RECIPES_FILE);
    assert!(is_recipes_path(root, whole.to_str().expect("a path")));
    assert!(!is_recipes_path(root, "recipes.toml"));

    let after = |tool: &str, args| recipes_after(root, &ToolCall::new("1", tool, args));
    let some = |text: &str| Some(Some(text.to_owned()));
    assert_eq!(
        after(
            "fs.write",
            json!({"path": ".agenkitty/recipes.toml", "content": "x"})
        ),
        some("x")
    );
    assert_eq!(
        after(
            "fs.append",
            json!({"path": ".agenkitty/recipes.toml", "content": "x"})
        ),
        some(&format!("{FILE}x"))
    );
    let patch = "*** Begin Patch\n*** Update File: .agenkitty/recipes.toml\n@@\n-default = [\"just test\"]\n+default = [\"just check\"]\n*** End Patch\n";
    assert_eq!(
        after("patch.apply", json!({"patch": patch})),
        some("[test]\ndefault = [\"just check\"]\n")
    );
    assert_eq!(
        after(
            "fs.move",
            json!({"source": "a", "destination": ".agenkitty/recipes.toml"})
        ),
        Some(None)
    );
    assert_eq!(
        after("fs.write", json!({"path": "a", "content": "x"})),
        None
    );
    assert_eq!(after("fs.read", json!({"path": RECIPES_FILE})), None);
}
