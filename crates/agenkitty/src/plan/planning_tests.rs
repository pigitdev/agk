//! Planning drafts: written, revised by the same session, never written
//! over another's, and found again.

use agenkitty_core::config::PolicyConfigSection;
use agenkitty_core::plan::{PLAN_WRITE_TOOL, PLANS_DIR, PlanState, parse};
use agenkitty_core::{PolicyEvaluator, ToolProfile};

use super::{check_draft, planning_tools, session_draft, write_draft};

pub(crate) const DRAFT: &str = "---\nplan: retry-jitter\nstate: running\ncoordinator:\n  model: local/default\n  effort: low\nworkers:\n  models: [local/*]\n  effort: low\nat_once: 1\nanswers: all\n---\n\n# Retry jitter\n\n## Goal\nRetries spread out.\n\n## Tasks\n\n### A · first\n- [ ] 1 Add jitter to the retry delay\n  Done when the retry test passes.\n";
pub(crate) const DRAFT_SCRIPT: &str = "await group(\"A\", [task(1, \"local/default\", \"low\")])";

#[tokio::test]
async fn a_draft_is_written_and_revised_by_its_session_and_no_one_elses() {
    let dir = tempfile::tempdir().unwrap();
    let plans = dir.path().join(PLANS_DIR);

    let plan = check_draft(DRAFT, DRAFT_SCRIPT).await.unwrap();
    let first = write_draft(dir.path(), "session-1", plan, DRAFT_SCRIPT).unwrap();
    assert_eq!(first.slug, "retry-jitter");
    assert!(!first.revised);
    assert_eq!((first.tasks, first.groups, first.questions), (1, 1, 0));
    let saved = parse(&std::fs::read_to_string(plans.join("retry-jitter.md")).unwrap()).unwrap();
    assert_eq!(
        saved.front_matter.state,
        PlanState::Planning,
        "nothing runs"
    );
    assert_eq!(saved.front_matter.session.as_deref(), Some("session-1"));
    assert!(
        std::fs::read_to_string(plans.join("retry-jitter.js"))
            .unwrap()
            .ends_with(")\n")
    );

    // The same session revises its draft in place.
    let revised = DRAFT.replace("Retries spread out.", "Retries spread out over a window.");
    let plan = check_draft(&revised, DRAFT_SCRIPT).await.unwrap();
    let second = write_draft(dir.path(), "session-1", plan, DRAFT_SCRIPT).unwrap();
    assert_eq!(second.slug, "retry-jitter");
    assert!(second.revised);
    let saved = std::fs::read_to_string(plans.join("retry-jitter.md")).unwrap();
    assert!(saved.contains("over a window"), "{saved}");

    // Another session's plan by that name is never written over.
    let plan = check_draft(DRAFT, DRAFT_SCRIPT).await.unwrap();
    let other = write_draft(dir.path(), "session-2", plan, DRAFT_SCRIPT).unwrap();
    assert_eq!(other.slug, "retry-jitter-2");
    assert!(
        std::fs::read_to_string(plans.join("retry-jitter.md"))
            .unwrap()
            .contains("over a window")
    );

    // Each session finds its own draft.
    assert_eq!(
        session_draft(dir.path(), "session-1")
            .map(|(slug, _)| slug)
            .as_deref(),
        Some("retry-jitter")
    );
    assert_eq!(
        session_draft(dir.path(), "session-2")
            .map(|(slug, _)| slug)
            .as_deref(),
        Some("retry-jitter-2")
    );
    assert!(session_draft(dir.path(), "session-3").is_none());
}

#[tokio::test]
async fn a_draft_that_doesnt_read_or_run_says_why_before_anything_is_written() {
    let broken = DRAFT.replace("## Goal", "## Gaol");
    let error = check_draft(&broken, DRAFT_SCRIPT).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("The plan doesn't read"),
        "{error:#}"
    );

    let error = check_draft(DRAFT, "  ").await.unwrap_err();
    assert!(
        format!("{error:#}").contains("The script is empty"),
        "{error:#}"
    );

    let error = check_draft(
        DRAFT,
        "await group(\"A\", [task(9, \"local/default\", \"low\")])",
    )
    .await
    .unwrap_err();
    assert!(!format!("{error:#}").is_empty());
}

#[test]
fn a_planning_turn_reads_and_writes_only_the_draft() {
    let policy = PolicyEvaluator::new(
        PolicyConfigSection::default(),
        crate::tools::builtin_tool_specs(),
    );
    let session = vec![
        "fs.read".to_owned(),
        "fs.write".to_owned(),
        "process.run".to_owned(),
    ];
    let tools = planning_tools(&session, &policy);
    assert!(tools.contains(&"fs.read".to_owned()), "{tools:?}");
    assert!(tools.contains(&"fs.search".to_owned()), "{tools:?}");
    assert!(tools.contains(&PLAN_WRITE_TOOL.to_owned()), "{tools:?}");
    assert!(!tools.contains(&"fs.write".to_owned()), "{tools:?}");
    assert!(!tools.contains(&"process.run".to_owned()), "{tools:?}");
    // A profile that reads only doesn't offer plan.write by itself.
    let read_only = crate::settings::profile_tools(
        &[PLAN_WRITE_TOOL.to_owned()],
        ToolProfile::ReadOnly,
        &policy,
    );
    assert!(read_only.is_empty(), "{read_only:?}");
}
