use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use snout_agent::plan::{Plan, PlanEffort, parse};

use super::{Step, glob_matches, plan_steps};

const PLAN: &str = "---
plan: three-groups
state: planning
coordinator:
  model: local/default
  effort: medium
workers:
  models: [local/*, glm-5.?]
  effort: high
at_once: 2
answers: not-critical
machines: [build-box]
---

# Three groups

## Goal
Show a stack as one row.

## Tasks

### A · its tasks run at once
- [ ] 1 Find chains
- [ ] 2 Read the row model

### B · starts when A is taken
- [ ] 3 Fold a stack

### C · starts when B is taken
- [ ] 4 Update the docs
";

const SCRIPT: &str = r#"
await group("A", [
  task(1, "local/default", "low"), // reading
  task(2, "glm-5.4", "low", { on: "here" }),
])
await check("cargo test -p snout-tui")
await group("B", [task(3, "local/default", "high")])
await group("C", [task(4, "local/default", "medium")])
"#;

fn plan() -> Plan {
    parse(PLAN).expect("the test plan parses")
}

fn steps(script: &str) -> anyhow::Result<Vec<Step>> {
    plan_steps(&plan(), script, Arc::new(AtomicBool::new(false)))
}

fn refused(script: &str) -> String {
    format!("{:#}", steps(script).expect_err("the script is refused"))
}

#[test]
fn a_script_reads_into_its_groups_and_checks_in_order() {
    let steps = steps(SCRIPT).expect("the script reads");
    assert_eq!(steps.len(), 4);
    let Step::Group { name, tasks } = &steps[0] else {
        panic!("the first step is a group: {steps:?}");
    };
    assert_eq!(name, "A");
    assert_eq!(tasks[1].number, 2);
    assert_eq!(tasks[1].model, "glm-5.4");
    assert_eq!(tasks[1].effort, PlanEffort::Low);
    assert_eq!(
        steps[1],
        Step::Check {
            command: "cargo test -p snout-tui".to_owned(),
            on: None,
        }
    );
    assert!(matches!(&steps[3], Step::Group { name, .. } if name == "C"));
}

#[test]
fn every_task_runs_once_in_the_group_of_its_heading() {
    let without_four = SCRIPT.replace(
        r#"await group("C", [task(4, "local/default", "medium")])"#,
        "",
    );
    assert!(refused(&without_four).contains("never runs task 4"));

    let twice = SCRIPT.replace(
        r#"task(4, "local/default", "medium")"#,
        r#"task(3, "local/default", "low")"#,
    );
    assert!(
        refused(&twice).contains("Task 3 is under group B"),
        "{}",
        refused(&twice)
    );

    let moved = SCRIPT.replace(
        r#"[task(3, "local/default", "high")]"#,
        r#"[task(4, "local/default", "high")]"#,
    );
    assert!(refused(&moved).contains("Task 4 is under group C"));

    let unknown = SCRIPT.replace(r#"task(4, "local/default""#, r#"task(9, "local/default""#);
    assert!(refused(&unknown).contains("task 9, which the plan doesn't have"));

    let again = format!("{SCRIPT}\nawait group(\"C\", [task(4, \"local/default\", \"low\")])");
    assert!(refused(&again).contains("group C more than once"));
}

#[test]
fn models_efforts_and_machines_stay_inside_the_plan() {
    let model = SCRIPT.replace("glm-5.4", "sonnet-4.5");
    assert!(refused(&model).contains("sonnet-4.5, which isn't one of the plan's worker models"));

    let effort = SCRIPT.replace(r#""high")]"#, r#""max")]"#);
    assert!(refused(&effort).contains("max effort, higher than the plan allows (high)"));

    let unknown_effort = SCRIPT.replace(r#""high")]"#, r#""huge")]"#);
    assert!(refused(&unknown_effort).contains("\"huge\", which isn't an effort"));

    let listed = SCRIPT.replace(r#"{ on: "here" }"#, r#"{ on: "build-box" }"#);
    let steps = steps(&listed).expect("a listed machine");
    assert!(steps.iter().any(|step| matches!(
        step,
        Step::Group { tasks, .. }
            if tasks.iter().any(|task| task.on.as_deref() == Some("build-box"))
    )));

    let unlisted = SCRIPT.replace(
        "cargo test -p snout-tui\")",
        "cargo test\", { on: \"gpu\" })",
    );
    assert!(refused(&unlisted).contains("gpu isn't one of the plan's machines"));
}

#[test]
fn a_script_has_no_clock_randomness_or_way_out() {
    for (script, wanted) in [
        ("Date.now()", "Date is not defined"),
        ("Math.random()", "not a function"),
        (
            "await group(\"A\", [task(\"1\", \"local/default\", \"low\")])",
            "Step 1",
        ),
        ("throw new Error(\"nope\")", "nope"),
        ("await new Promise(() => {})", "never finishes"),
    ] {
        let message = refused(script);
        assert!(message.contains(wanted), "{script}: {message}");
    }
}

#[test]
fn a_stuck_script_stops_when_asked() {
    let stop = Arc::new(AtomicBool::new(true));
    let error = plan_steps(&plan(), "while (true) {}", stop).expect_err("the loop is stopped");
    assert!(format!("{error:#}").contains("failed"), "{error:#}");
}

#[test]
fn model_patterns_match_like_shell_globs() {
    assert!(glob_matches("local/*", "local/default"));
    assert!(glob_matches("*", "anything/at-all"));
    assert!(glob_matches("glm-5.?", "glm-5.4"));
    assert!(glob_matches("a*b*c", "aXXbYYc"));
    assert!(!glob_matches("glm-5.?", "glm-5.40"));
    assert!(!glob_matches("local/*", "remote/default"));
    assert!(!glob_matches("a*b", "acd"));
}
