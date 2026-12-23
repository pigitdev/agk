use super::*;

const FILE: &str = r#"
[test]
default = ["just test"]

[[test.scope]]
name = "tui"
paths = ["crates/snout-tui/**"]
run = ["cargo nextest run -p snout-tui"]

[[test.scope]]
name = "site"
dir = "vendor/site"
run = ["npm ci", "npm test"]

[ship]
before = ["just check"]
push = "ask"
pr = "draft"
"#;

fn names(chosen: crate::recipes::Chosen) -> Vec<String> {
    chosen.scopes.into_iter().map(|scope| scope.name).collect()
}

#[test]
fn changed_files_pick_their_scopes_and_the_rest_the_default() {
    let recipes = parse(FILE).expect("it reads");
    assert_eq!(
        names(recipes.covering(["crates/snout-tui/src/app.rs"])),
        ["tui"]
    );
    assert_eq!(
        names(recipes.covering(["vendor/site/a/b.js", "crates/snout-tui/x"])),
        ["tui", "site"]
    );
    assert_eq!(
        names(recipes.covering(["README.md", "crates/snout-tui/x"])),
        ["tui", "default"]
    );
    // A name that only starts the same isn't in the folder.
    assert_eq!(names(recipes.covering(["vendor/site2/a.js"])), ["default"]);
    assert!(names(recipes.covering([])).is_empty());
}

#[test]
fn a_path_or_a_name_picks_scopes_too() {
    let recipes = parse(FILE).expect("it reads");
    assert_eq!(names(recipes.covering_path("crates/snout-tui")), ["tui"]);
    assert_eq!(names(recipes.covering_path("./crates/")), ["tui"]);
    assert_eq!(names(recipes.covering_path("vendor")), ["site"]);
    assert_eq!(names(recipes.covering_path("docs")), ["default"]);
    assert_eq!(names(recipes.scope("site").expect("a scope")), ["site"]);
    assert!(recipes.scope("nope").is_none());
}

#[test]
fn a_mistake_says_its_line() {
    let line = |text: &str| parse(text).expect_err("it is wrong").to_string();
    assert!(line("[test]\ndefault = \"just test\"\n").starts_with("recipes.toml line 2: "));
    assert!(line("[test]\n\nscopes = []\n").starts_with("recipes.toml line 3: "));
    assert_eq!(
        line(
            "[[test.scope]]\nname = \"a\"\ndir = \"a\"\nrun = [\"x\"]\n\n[[test.scope]]\nname = \"a\"\ndir = \"b\"\nrun = [\"x\"]\n"
        ),
        "recipes.toml line 6: two scopes are named \"a\""
    );
    for scope in [
        "name = \"a\"\nrun = [\"x\"]",
        "name = \"a\"\ndir = \"../x\"\nrun = [\"x\"]",
        "name = \"a\"\ndir = \"/x\"\nrun = [\"x\"]",
        "name = \"a\"\ndir = \"x\"\nrun = []",
        "name = \"all\"\ndir = \"x\"\nrun = [\"x\"]",
        "name = \"a\"\npaths = [\"a{\"]\nrun = [\"x\"]",
    ] {
        assert!(
            line(&format!("[[test.scope]]\n{scope}\n")).starts_with("recipes.toml line 1: "),
            "{scope}"
        );
    }
    assert_eq!(
        line("[ship]\npush = \"always\"\n"),
        "recipes.toml line 2: push = \"always\" can't be: a push always asks"
    );
}
