use serde_json::json;
use snout::prelude::{Agenkit, ModelRef};
use snout::server::MockProvider;
use snout_agent::ToolProfile;
use snout_agent::plan::{PlanState, parse};
use snout_core::ThinkingLevel;

use super::{DraftRequest, draft_plan, extract_plan_and_script};
use crate::settings::SessionSettings;
use crate::supervisor::FrameworkRunner;

pub(super) const VALID_RESPONSE: &str = r#"Here is the drafted plan.

```markdown
---
plan: stacked-reviews
state: planning
coordinator:
  model: local/default
  effort: medium
workers:
  models: [local/*]
  effort: high
at_once: 2
answers: not-critical
budget: 5.00
---

# Stacked reviews

## Goal
Show a stack of pull requests as one row in Reviews, folded under its base.

## Tasks

### A · its tasks run at once
- [ ] 1 Find chains by base and head
  Read src/model.rs and explain how pull request chains are linked. No edits.

### B · starts when A is taken
- [ ] 2 Fold a stack under its row
  Update src/row.rs to fold chained pull requests under their base row.

## Open questions
1. Does a stack of one pull request get a row of its own?
   1. Yes
   2. No, it stays a plain row
```

```js
await group("A", [
  task(1, "local/default", "low"), // reading only
])
await group("B", [
  task(2, "local/default", "medium"), // exact edit
])
await check("cargo test")
```
"#;

#[test]
fn extracts_fenced_plan_and_script() {
    let (md, js) = extract_plan_and_script(VALID_RESPONSE).expect("extracts both blocks");
    let plan = parse(&md).expect("extracted plan parses");
    assert_eq!(plan.title, "Stacked reviews");
    assert!(js.contains("await group(\"A\""));
    assert!(js.contains("await check(\"cargo test\")"));
}

#[test]
fn rejects_response_missing_script() {
    let only_md = "```markdown\n---\nplan: demo\n---\n```";
    assert!(extract_plan_and_script(only_md).is_err());
}

#[tokio::test]
async fn drafting_uses_agent_loop_with_read_only_tools_and_writes_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("README.md"), "# Sample repo\n").unwrap();
    let sessions = dir.path().join("sessions");

    let builder = Agenkit::builder()
        .provider(
            MockProvider::new("local")
                .on_prompt_tool("Stacked reviews", "fs.read", json!({"path": "README.md"}))
                .default_text(VALID_RESPONSE),
        )
        .default_model(ModelRef::new("local/default"));
    let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
        builder,
        dir.path(),
        &sessions,
    )
    .unwrap()
    .with_session_settings(SessionSettings {
        recipe_trust: None,
        machines: None,
        registry: Default::default(),
        workspace: dir.path().to_path_buf(),
        models: vec!["local/default".into()],
        default_effort: None,
        thought_summaries: false,
        default_profile: ToolProfile::Configured,
        overrides: Default::default(),
    });

    let drafted = draft_plan(
        runner.clone(),
        DraftRequest {
            workspace: dir.path().to_path_buf(),
            session_id: None,
            model: "local/default".to_owned(),
            effort: ThinkingLevel::Off,
            available_models: vec!["local/default".to_owned()],
            prompt: "Stacked reviews in the UI".to_owned(),
        },
    )
    .await
    .expect("plan drafts cleanly");

    assert_eq!(drafted.slug, "stacked-reviews");
    assert_eq!(drafted.plan.front_matter.state, PlanState::Planning);
    assert!(drafted.markdown_path.exists());
    assert!(drafted.script_path.exists());
    let on_disk_md = std::fs::read_to_string(&drafted.markdown_path).unwrap();
    let reparsed = parse(&on_disk_md).expect("saved plan file parses");
    assert_eq!(reparsed, drafted.plan);
    let on_disk_js = std::fs::read_to_string(&drafted.script_path).unwrap();
    assert!(on_disk_js.contains("await group(\"A\""));

    // Drafting again with the same slug produces a distinct slug without overwriting.
    let second = draft_plan(
        runner,
        DraftRequest {
            workspace: dir.path().to_path_buf(),
            session_id: None,
            model: "local/default".to_owned(),
            effort: ThinkingLevel::Off,
            available_models: vec!["local/default".to_owned()],
            prompt: "Stacked reviews again".to_owned(),
        },
    )
    .await
    .expect("second plan drafts with disambiguated slug");
    assert_eq!(second.slug, "stacked-reviews-2");
    assert!(second.markdown_path.exists());
    assert!(second.script_path.exists());
}

#[tokio::test]
async fn drafting_refuses_to_write_secret_material() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    let leaked_response = VALID_RESPONSE.replace(
        "Read src/model.rs and explain how pull request chains are linked. No edits.",
        "Set api_key = sk-live-1234567890abcdef.",
    );
    let builder = Agenkit::builder()
        .provider(MockProvider::new("local").default_text(leaked_response))
        .default_model(ModelRef::new("local/default"));
    let runner = FrameworkRunner::from_builder_with_repo_tools_and_session_root(
        builder,
        dir.path(),
        &sessions,
    )
    .unwrap()
    .with_session_settings(SessionSettings {
        recipe_trust: None,
        machines: None,
        registry: Default::default(),
        workspace: dir.path().to_path_buf(),
        models: vec!["local/default".into()],
        default_effort: None,
        thought_summaries: false,
        default_profile: ToolProfile::Configured,
        overrides: Default::default(),
    });

    // Either the session redactor scrubs the secret-bearing assistant message
    // before it reaches the parser or draft_plan's own secret guard rejects it;
    // in either case drafting fails and no plan file is written.
    let result = draft_plan(
        runner,
        DraftRequest {
            workspace: dir.path().to_path_buf(),
            session_id: None,
            model: "local/default".to_owned(),
            effort: ThinkingLevel::Off,
            available_models: vec!["local/default".to_owned()],
            prompt: "Leak a secret".to_owned(),
        },
    )
    .await;
    assert!(result.is_err(), "secret-bearing plan must be rejected");
    assert!(
        !dir.path()
            .join(".agenkitty/plans/stacked-reviews.md")
            .exists()
    );
    assert!(
        !dir.path()
            .join(".agenkitty/plans/stacked-reviews.js")
            .exists()
    );
}

pub(super) fn runner_with(dir: &std::path::Path, provider: MockProvider) -> FrameworkRunner {
    let builder = Agenkit::builder()
        .provider(provider)
        .default_model(ModelRef::new("local/default"));
    FrameworkRunner::from_builder_with_repo_tools_and_session_root(
        builder,
        dir,
        dir.join("sessions"),
    )
    .unwrap()
    .with_session_settings(SessionSettings {
        recipe_trust: None,
        machines: None,
        registry: Default::default(),
        workspace: dir.to_path_buf(),
        models: vec!["local/default".into()],
        default_effort: None,
        thought_summaries: false,
        default_profile: ToolProfile::Configured,
        overrides: Default::default(),
    })
}

pub(super) fn request_in(dir: &std::path::Path) -> DraftRequest {
    DraftRequest {
        workspace: dir.to_path_buf(),
        session_id: None,
        model: "local/default".to_owned(),
        effort: ThinkingLevel::Off,
        available_models: vec!["local/default".to_owned()],
        prompt: "Stacked reviews".to_owned(),
    }
}

#[tokio::test]
async fn a_name_taken_by_a_lone_script_is_not_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let plans = dir.path().join(".agenkitty/plans");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(plans.join("stacked-reviews.js"), "// mine\n").unwrap();

    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text(VALID_RESPONSE),
    );
    let drafted = draft_plan(runner, request_in(dir.path())).await.unwrap();
    assert_eq!(drafted.slug, "stacked-reviews-2");
    assert_eq!(
        std::fs::read_to_string(plans.join("stacked-reviews.js")).unwrap(),
        "// mine\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_plans_folder_linked_outside_the_workspace_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join(".agenkitty")).unwrap();

    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text(VALID_RESPONSE),
    );
    let error = draft_plan(runner, request_in(dir.path()))
        .await
        .expect_err("a linked plans folder is refused");
    assert!(format!("{error:#}").contains("symbolic link"), "{error:#}");
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_long_drafted_plan_is_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let context =
        "The stack view keeps every pull request in the order it was opened. ".repeat(200);
    let long_reply = VALID_RESPONSE.replace(
        "Show a stack of pull requests as one row in Reviews, folded under its base.",
        &format!("Show a stack of pull requests as one row in Reviews, folded under its base.\n\n{context}"),
    );
    assert!(
        long_reply.len() > 3 * 4096,
        "the reply is longer than any old cut"
    );

    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text(long_reply),
    );
    let drafted = draft_plan(runner, request_in(dir.path()))
        .await
        .expect("a long plan drafts in one reply");
    let saved = std::fs::read_to_string(&drafted.markdown_path).unwrap();
    assert!(saved.contains(context.trim_end()));
    assert!(saved.contains("2. No, it stays a plain row"));
    let script = std::fs::read_to_string(&drafted.script_path).unwrap();
    assert!(script.contains("await check(\"cargo test\")"));
}

#[tokio::test]
async fn a_draft_that_fails_the_same_way_again_stops() {
    let dir = tempfile::tempdir().unwrap();
    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text("Here is a plan, but without any fences."),
    );
    let error = draft_plan(runner, request_in(dir.path()))
        .await
        .expect_err("an unchanged answer stops drafting");
    assert!(
        format!("{error:#}").contains("kept failing the same way"),
        "{error:#}"
    );
    assert!(!dir.path().join(".agenkitty/plans").exists());
}

#[tokio::test]
async fn a_draft_with_a_model_the_account_lacks_goes_back_with_the_models_it_has() {
    let dir = tempfile::tempdir().unwrap();
    // The first answer names a worker model the account doesn't offer; the
    // repair names one it does.
    let guessed = VALID_RESPONSE.replace(
        "task(2, \"local/default\", \"medium\")",
        "task(2, \"local/default-flash\", \"medium\")",
    );
    let runner = runner_with(
        dir.path(),
        MockProvider::new("local")
            .on_prompt_text("local/default-flash, which isn't one", VALID_RESPONSE)
            .default_text(guessed),
    );
    let drafted = draft_plan(runner, request_in(dir.path()))
        .await
        .expect("the repaired plan is written");
    assert!(
        !drafted.script.contains("default-flash"),
        "{}",
        drafted.script
    );

    // A planner that keeps guessing stops, saying which models there are.
    let dir = tempfile::tempdir().unwrap();
    let runner = runner_with(
        dir.path(),
        MockProvider::new("local").default_text(VALID_RESPONSE.replace(
            "  model: local/default\n  effort: medium",
            "  model: local/big\n  effort: medium",
        )),
    );
    let error = draft_plan(runner, request_in(dir.path()))
        .await
        .expect_err("a coordinator the account lacks is refused");
    let message = format!("{error:#}");
    assert!(
        message.contains("The coordinator uses local/big") && message.contains("local/default"),
        "{message}"
    );
}
