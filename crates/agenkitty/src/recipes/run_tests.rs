use agenkitty_core::recipes::parse;

use super::*;
use crate::plan::run::SandboxChecker;

#[tokio::test]
async fn a_failure_skips_its_scope_and_the_others_still_run() -> Result<()> {
    if !crate::tools::process::auto_runs_script("true") {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    std::fs::create_dir(root.join("site"))?;
    let recipes = parse(
        r#"
[[test.scope]]
name = "bad"
paths = ["**"]
run = ["printf '\\033[31m3 failed, 1 passed\\033[0m\\n'; exit 3", "touch never"]

[[test.scope]]
name = "site"
dir = "site"
run = ["pwd"]
"#,
    )?;
    let mut chosen = recipes.scope("bad").expect("a scope");
    chosen
        .scopes
        .extend(recipes.scope("site").expect("a scope").scopes);
    let report = run(
        &SandboxChecker,
        Place::here(&root),
        "all".to_owned(),
        &chosen,
    )
    .await?;
    assert!(!report.passed);
    let outcomes: Vec<_> = report.runs.iter().map(|run| run.outcome).collect();
    assert_eq!(
        outcomes,
        [
            TestOutcome::Failed,
            TestOutcome::Skipped,
            TestOutcome::Passed
        ]
    );
    assert_eq!(report.runs[0].ending, "exit 3");
    assert_eq!(report.runs[0].counts.as_deref(), Some("3 failed, 1 passed"));
    assert_eq!(report.runs[0].output, "3 failed, 1 passed\n");
    assert!(!root.join("never").exists());
    assert_eq!(
        report.runs[2].output.trim(),
        root.join("site").to_string_lossy()
    );
    Ok(())
}
