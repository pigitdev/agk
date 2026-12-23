use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use agenkitty_core::plan::{PlanEffort, parse};

use super::*;
use crate::plan::run::log::{Progress, RunEvent};

const PLAN: &str = "---
plan: three
state: running
coordinator:
  model: local/default
  effort: low
workers:
  models: [local/*]
  effort: medium
at_once: 2
answers: not-critical
---

# Three files

## Goal
Write one file per task.

## Tasks

### A · its tasks run at once
- [x] 1 Write one
  Done when one.txt is there.
- [x] 2 Write two
  Done when two.txt is there.

### B · starts when A is taken
- [ ] 3 Write three
  Done when three.txt is there.

## Progress
- 09:00 Started on plan/three from abc1234.
";

const SCRIPT: &str =
    "await group(\"A\", [task(1, \"local/default\", \"low\"), task(2, \"local/default\", \"low\")])
await group(\"B\", [task(3, \"local/default\", \"low\")])
";

fn limits(offered: &[&str]) -> Limits {
    let plan = parse(PLAN).expect("the plan parses");
    let offered: Vec<String> = offered.iter().map(|model| (*model).to_owned()).collect();
    Limits::new(&plan, &offered, &BTreeSet::new())
}

#[test]
fn a_retry_names_a_model_the_task_can_use_within_the_effort_limit() {
    let limits = limits(&["local/default", "local/fast", "other/big"]);
    let answer = "I read the worktree.\n```json\n{\"action\": \"retry\", \"why\": \"The file was \
                  locked; write a copy instead.\", \"model\": \"local/fast\", \"effort\": \
                  \"medium\", \"brief\": [\"Write three.txt as a copy.\", \"Done when three.txt \
                  is there.\"]}\n```";
    assert_eq!(
        read_recovery(answer, &limits).expect("it reads"),
        Recovery::Retry {
            brief: vec![
                "Write three.txt as a copy.".to_owned(),
                "Done when three.txt is there.".to_owned()
            ],
            model: "local/fast".to_owned(),
            effort: PlanEffort::Medium,
            why: "The file was locked; write a copy instead.".to_owned(),
        }
    );
    // A model the plan allows but the account doesn't offer, or one outside
    // the plan, is refused with the models it can use.
    for model in ["local/gone", "other/big"] {
        let answer = format!(
            "{{\"action\":\"retry\",\"why\":\"w\",\"model\":\"{model}\",\"effort\":\"low\",\
             \"brief\":[\"Done when it works.\"]}}"
        );
        let error = read_recovery(&answer, &limits).expect_err("the model is refused");
        assert!(
            format!("{error:#}").contains("local/default, local/fast"),
            "{error:#}"
        );
    }
    let higher = "{\"action\":\"retry\",\"why\":\"w\",\"model\":\"local/fast\",\
                  \"effort\":\"high\",\"brief\":[\"Done when it works.\"]}";
    assert!(read_recovery(higher, &limits).is_err());
    let no_goal = "{\"action\":\"retry\",\"why\":\"w\",\"model\":\"local/fast\",\
                   \"effort\":\"low\",\"brief\":[\"Write it.\"]}";
    assert!(read_recovery(no_goal, &limits).is_err());
}

#[test]
fn the_coordinator_can_call_for_a_replan_or_the_person() {
    let limits = limits(&[]);
    assert_eq!(
        read_recovery(
            "{\"action\":\"replan\",\"why\":\"Task 3 needs task 4 first.\"}",
            &limits
        )
        .expect("it reads"),
        Recovery::Replan("Task 3 needs task 4 first.".to_owned())
    );
    assert_eq!(
        read_recovery(
            "```json\n{\"action\":\"ask\",\"why\":\"It needs a token.\"}\n```",
            &limits
        )
        .expect("it reads"),
        Recovery::Ask("It needs a token.".to_owned())
    );
    assert!(read_recovery("I would retry it.", &limits).is_err());
    assert!(read_recovery("{\"action\":\"guess\",\"why\":\"w\"}", &limits).is_err());
    assert!(read_recovery("{\"action\":\"replan\"}", &limits).is_err());
    // Without a list from the harness, the plan's own patterns decide.
    assert!(limits.allows("local/anything"));
    assert!(!limits.allows("other/model"));
}

fn progress() -> Progress {
    Progress::from_events(vec![
        (
            1,
            RunEvent::TaskFinished {
                task: 1,
                commit: Some("a".to_owned()),
                report: None,
                unchecked: false,
            },
        ),
        (
            2,
            RunEvent::TaskFinished {
                task: 2,
                commit: None,
                report: None,
                unchecked: false,
            },
        ),
        (
            3,
            RunEvent::GroupTaken {
                group: "A".to_owned(),
                commit: Some("b".to_owned()),
                tasks: vec![1, 2],
            },
        ),
        (
            4,
            RunEvent::TaskFailed {
                task: 3,
                error: "three.txt is locked".to_owned(),
                blocked: false,
                unstarted: false,
                model: None,
                lost: None,
                eval: false,
            },
        ),
    ])
}

fn replan_request() -> Replan {
    Replan {
        plan: parse(PLAN).expect("the plan parses"),
        markdown: PLAN.to_owned(),
        script: SCRIPT.to_owned(),
        number: Some(3),
        errors: vec!["three.txt is locked".to_owned()],
        recovered: None,
        cause: ReplanCause::Failed,
        root: std::env::temp_dir(),
    }
}

/// The coordinator's answer, with these groups after the taken one.
fn answer(group_a: &str, rest: &str, script: &str) -> String {
    format!(
        "Why: three.txt is locked, so a new task unlocks it first.\n```markdown\n---\nplan: \
         three\nstate: planning\ncoordinator:\n  model: other/model\n  effort: max\nworkers:\n  \
         models: [any/*]\n  effort: max\nat_once: 9\nanswers: all\n---\n\n# Renamed\n\n## \
         Goal\nSomething else.\n\n## Tasks\n\n{group_a}\n{rest}```\n```js\n{script}\n```"
    )
}

const GROUP_A: &str = "### A · its tasks run at once\n- [ ] 1 Write one\n  Done when one.txt \
                       is there.\n- [ ] 2 Write two\n  Done when two.txt is there.\n";

#[tokio::test]
async fn a_replan_changes_only_the_tasks_left_and_keeps_the_rest_of_the_plan() {
    let rest = "### B · starts when A is taken\n- [ ] 4 Unlock three.txt\n  Done when it can \
                be written.\n\n### C · starts when B is taken\n- [ ] 3 Write three\n  Done \
                when three.txt is there.\n";
    let script = "await group(\"A\", [task(1, \"local/default\", \"low\"), task(2, \
                  \"local/default\", \"low\")])\nawait group(\"B\", [task(4, \"local/default\", \
                  \"low\")])\nawait group(\"C\", [task(3, \"local/default\", \"medium\")])";
    let replanned = read_replan(
        &answer(GROUP_A, rest, script),
        &replan_request(),
        &progress(),
        &limits(&["local/default"]),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .expect("the new plan reads");
    assert_eq!(
        replanned.why,
        "three.txt is locked, so a new task unlocks it first."
    );
    let plan = parse(&replanned.markdown).expect("it parses");
    // The front matter, goal, title and progress are the plan's own.
    assert_eq!(plan.title, "Three files");
    assert_eq!(plan.front_matter.workers.models, ["local/*"]);
    assert_eq!(plan.front_matter.at_once, 2);
    assert_eq!(plan.progress.len(), 1);
    // Taken tasks keep their marks; the new and moved ones wait.
    let status = |number: u32| {
        plan.groups
            .iter()
            .flat_map(|group| &group.tasks)
            .find(|task| task.number == number)
            .map(|task| task.status)
    };
    assert_eq!(status(1), Some(TaskStatus::Taken));
    assert_eq!(status(4), Some(TaskStatus::Pending));
    assert_eq!(plan.groups.len(), 3);
}

#[tokio::test]
async fn a_replan_that_moves_taken_work_or_reuses_a_number_is_refused() {
    let check = async |group_a: &str, rest: &str, script: &str| {
        let error = read_replan(
            &answer(group_a, rest, script),
            &replan_request(),
            &progress(),
            &limits(&["local/default"]),
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .expect_err("the new plan is refused");
        format!("{error:#}")
    };
    // Task 2 out of the taken group.
    let error = check(
        "### A · its tasks run at once\n- [ ] 1 Write one\n  Done when one.txt is there.\n",
        "### B · starts when A is taken\n- [ ] 2 Write two\n  Done when two.txt is there.\n- \
         [ ] 3 Write three\n  Done when three.txt is there.\n",
        "await group(\"A\", [task(1, \"local/default\", \"low\")])\nawait group(\"B\", \
         [task(2, \"local/default\", \"low\"), task(3, \"local/default\", \"low\")])",
    )
    .await;
    assert!(error.contains("Group A is taken"), "{error}");
    // A new task with a number below one the plan has used.
    let error = check(
        GROUP_A,
        "### B · starts when A is taken\n- [ ] 3 Write three\n  Done when three.txt is \
         there.\n- [ ] 0 Unlock\n  Done when unlocked.\n",
        "await group(\"A\", [task(1, \"local/default\", \"low\"), task(2, \"local/default\", \
         \"low\")])\nawait group(\"B\", [task(3, \"local/default\", \"low\"), task(0, \
         \"local/default\", \"low\")])",
    )
    .await;
    assert!(
        error.contains("needs a number above 3") || error.contains("task"),
        "{error}"
    );
    // A model the account doesn't offer.
    let error = check(
        GROUP_A,
        "### B · starts when A is taken\n- [ ] 3 Write three\n  Done when three.txt is \
         there.\n",
        "await group(\"A\", [task(1, \"local/default\", \"low\"), task(2, \"local/default\", \
         \"low\")])\nawait group(\"B\", [task(3, \"local/gone\", \"low\")])",
    )
    .await;
    assert!(error.contains("local/gone"), "{error}");
}

#[test]
fn a_model_that_couldnt_start_is_no_longer_one_a_task_can_use() {
    let plan = parse(PLAN).expect("the plan parses");
    let offered = vec!["local/default".to_owned(), "local/other".to_owned()];
    let unavailable = BTreeSet::from(["local/default".to_owned()]);
    let limits = Limits::new(&plan, &offered, &unavailable);
    assert!(!limits.allows("local/default"));
    assert!(limits.allows("local/other"));
    assert_eq!(limits.substitute().as_deref(), Some("local/other"));
    // When the account doesn't say what it offers, a model the plan names
    // outright stands in, unless it couldn't start either.
    let limits = Limits::new(&plan, &[], &unavailable);
    assert!(!limits.allows("local/default"));
    assert!(limits.allows("local/anything"));
    assert!(
        limits.models().contains("but not local/default"),
        "{}",
        limits.models()
    );
}

#[test]
fn a_replan_after_a_drop_or_an_unmet_goal_says_so() {
    let mut request = replan_request();
    request.number = Some(2);
    request.errors.clear();
    request.cause = ReplanCause::Dropped(vec![2]);
    let progress = progress();
    let limits = limits(&["local/default"]);
    let prompt = replan_prompt(&request, &progress, &limits);
    assert!(
        prompt.starts_with("Task 2 was dropped, so its work isn't on the plan's branch."),
        "{prompt}"
    );
    request.cause = ReplanCause::GoalNotMet("five.txt".to_owned());
    let prompt = replan_prompt(&request, &progress, &limits);
    assert!(
        prompt.contains(
            "the plan's goal isn't met yet. What the goal check found missing:\nfive.txt"
        ),
        "{prompt}"
    );
}
