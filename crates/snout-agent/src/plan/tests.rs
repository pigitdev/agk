use super::*;

const RFC_EXAMPLE: &str = r#"---
plan: stacked-reviews
state: planning            # planning | running | paused | done | stopped
coordinator:
  model: anthropic/sonnet-4.5
  effort: medium
workers:
  models: [anthropic/*, qwen/*]
  effort: high              # the most any task may use
at_once: 3                  # agents running at the same time
answers: not-critical       # all | not-critical | none
budget: 5.00                # optional; no budget when absent
machines: [here, build-box] # optional; `here` alone when absent
branch: plan/stacked-reviews
base: 41b0c2e
---

# Stacked reviews

## Goal
Reviews shows a stack of pull requests as one row, folded under its base.
Keep the commit lane.

## Tasks

### A · its tasks run at once
- [ ] 1 Find chains by base and head
  Read crates/reviews/src/model.rs and say how a chain is found. No edits.
- [x] 2 Read the Reviews row model

### B · starts when A is taken
- [ ] 3 Fold a stack under its row
- [-] 4 Keep the commit lane
- [ ] 5 Cover folded stacks with tests

### C · starts when B is taken
- [ ] 6 Photograph both themes

## Open questions
1. Does a stack of one pull request get a row of its own?
   1. Yes
   2. No, it stays a plain row

## Decisions
- 09:14 You: a stack of one stays a plain row.

## Progress
- 09:18 Started group A.
- 09:27 Taken: group A, a41c9e2.
- 09:31 Moved task 5 here: build-box is busy (load 15 of 16) and its rule is "when idle".
"#;

const SKILL_INLINE_EXAMPLE: &str = r#"---
plan: stacked-reviews
state: planning
coordinator: { model: anthropic/sonnet-4.5, effort: medium }
workers: { models: [anthropic/*, qwen/*], effort: high }
at_once: 3
answers: not-critical
budget: 5.00
machines: [here, build-box]
---

# Stacked reviews

## Goal
Fold pull request stacks under their base row.

## Tasks

### A · its tasks run at once
- [ ] 1 Find chains by base and head
  Read crates/reviews/src/model.rs and say how a chain is found. No edits.

## Open questions
1. Does a stack of one pull request get a row of its own?
   1. Yes
   2. No, it stays a plain row

## Decisions

## Progress
"#;

#[test]
fn rfc_example_parses_and_round_trips() {
    let parsed = parse(RFC_EXAMPLE).expect("RFC example must parse");
    assert_eq!(parsed.front_matter.plan, "stacked-reviews");
    assert_eq!(parsed.front_matter.state, PlanState::Planning);
    assert_eq!(
        parsed.front_matter.coordinator.model,
        "anthropic/sonnet-4.5"
    );
    assert_eq!(parsed.front_matter.coordinator.effort, PlanEffort::Medium);
    assert_eq!(
        parsed.front_matter.workers.models,
        vec!["anthropic/*", "qwen/*"]
    );
    assert_eq!(parsed.front_matter.workers.effort, PlanEffort::High);
    assert_eq!(parsed.front_matter.at_once, 3);
    assert_eq!(parsed.front_matter.answers, AnswersPolicy::NotCritical);
    assert_eq!(parsed.front_matter.budget, Some(5.0));
    assert_eq!(parsed.front_matter.machines, vec!["here", "build-box"]);
    assert_eq!(
        parsed.front_matter.branch.as_deref(),
        Some("plan/stacked-reviews")
    );
    assert_eq!(parsed.front_matter.base.as_deref(), Some("41b0c2e"));
    assert_eq!(parsed.title, "Stacked reviews");
    assert_eq!(parsed.task_count(), 6);
    assert_eq!(parsed.group_count(), 3);
    assert_eq!(parsed.groups[0].tasks[0].status, TaskStatus::Pending);
    assert_eq!(parsed.groups[0].tasks[1].status, TaskStatus::Taken);
    assert_eq!(parsed.groups[1].tasks[1].status, TaskStatus::Dropped);
    assert_eq!(parsed.open_questions.len(), 1);
    assert_eq!(parsed.decisions.len(), 1);
    assert_eq!(parsed.progress.len(), 3);
    assert_eq!(parsed.progress[0].kind, ProgressKind::Started);
    assert_eq!(parsed.progress[1].kind, ProgressKind::Taken);
    assert_eq!(parsed.progress[2].kind, ProgressKind::Moved);

    let printed = print(&parsed);
    let reparsed = parse(&printed).expect("printed plan must reparse");
    assert_eq!(parsed, reparsed);
    assert_eq!(printed, print(&reparsed));
}

#[test]
fn inline_yaml_front_matter_parses_and_round_trips() {
    let parsed = parse(SKILL_INLINE_EXAMPLE).expect("SKILL.md inline example must parse");
    assert_eq!(
        parsed.front_matter.coordinator.model,
        "anthropic/sonnet-4.5"
    );
    assert_eq!(parsed.front_matter.workers.effort, PlanEffort::High);
    assert!(parsed.front_matter.branch.is_none());
    assert!(parsed.front_matter.base.is_none());
    assert!(parsed.decisions.is_empty());
    assert!(parsed.progress.is_empty());
    let reparsed = parse(&print(&parsed)).expect("printed inline plan must reparse");
    assert_eq!(parsed, reparsed);
}

#[test]
fn answering_open_question_records_decision_and_round_trips() {
    let mut plan = parse(SKILL_INLINE_EXAMPLE).expect("plan parses");
    let answer = plan
        .answer_open_question(0, 2, Some("09:14"), "You")
        .expect("choice 2 exists");
    assert!(answer.contains("No, it stays a plain row"));
    assert!(plan.open_questions.is_empty());
    assert_eq!(plan.decisions.len(), 1);
    assert_eq!(plan.decisions[0].time.as_deref(), Some("09:14"));
    assert_eq!(plan.decisions[0].author.as_deref(), Some("You"));
    let reparsed = parse(&print(&plan)).expect("answered plan reparses");
    assert_eq!(plan, reparsed);
}

#[test]
fn slugify_and_validation() {
    assert_eq!(slugify("Stacked reviews"), "stacked-reviews");
    assert_eq!(
        slugify("  Fix #42: Retry / jitter!  "),
        "fix-42-retry-jitter"
    );
    assert_eq!(slugify("!!!"), "plan");
    assert!(is_valid_slug("stacked-reviews"));
    assert!(is_valid_slug("plan_2"));
    assert!(!is_valid_slug(""));
    assert!(!is_valid_slug("Stacked"));
    assert!(!is_valid_slug("../escape"));
    assert!(!is_valid_slug("-leading"));
}

#[test]
fn rejects_missing_or_unterminated_front_matter_with_line_number() {
    let err = parse("").unwrap_err();
    assert_eq!(err.line, 1);

    let err = parse("# Title only\n").unwrap_err();
    assert_eq!(err.line, 1);

    let err = parse("---\nplan: test\n").unwrap_err();
    assert_eq!(err.line, 1);
}

#[test]
fn rejects_broken_front_matter_rules_with_exact_line_numbers() {
    let cases = [
        (
            "unknown key",
            "---\nplan: demo\nstate: planning\nextra: nope\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: none\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            4,
        ),
        (
            "duplicate key",
            "---\nplan: demo\nplan: demo2\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: none\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            3,
        ),
        (
            "invalid slug",
            "---\nplan: ../bad\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: none\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            2,
        ),
        (
            "invalid state",
            "---\nplan: demo\nstate: exploded\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: none\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            3,
        ),
        (
            "invalid effort",
            "---\nplan: demo\nstate: planning\ncoordinator: { model: m, effort: turbo }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: none\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            4,
        ),
        (
            "empty worker models",
            "---\nplan: demo\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [], effort: low }\nat_once: 1\nanswers: none\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            5,
        ),
        (
            "zero at_once",
            "---\nplan: demo\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 0\nanswers: none\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            6,
        ),
        (
            "invalid answers policy",
            "---\nplan: demo\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: sometimes\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            7,
        ),
        (
            "negative budget",
            "---\nplan: demo\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: none\nbudget: -2.0\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            8,
        ),
        (
            "missing required field",
            "---\nplan: demo\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            7,
        ),
    ];

    for (name, doc, expected_line) in cases {
        let err = parse(doc).expect_err(name);
        assert_eq!(err.line, expected_line, "{name}: {err}");
    }
}

#[test]
fn rejects_broken_body_rules_with_exact_line_numbers() {
    let header = "---\nplan: demo\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: none\n---\n";
    // header has 8 lines; body starts on line 9.
    let cases = [
        ("missing title", "## Goal\nG\n", 9),
        ("unknown section", "# Demo\n## Notes\nhi\n", 10),
        ("duplicate section", "# Demo\n## Goal\nG\n## Goal\nG2\n", 12),
        (
            "empty goal",
            "# Demo\n## Goal\n\n## Tasks\n### A · now\n- [ ] 1 One\n",
            10,
        ),
        (
            "task before group",
            "# Demo\n## Goal\nG\n## Tasks\n- [ ] 1 Orphan\n",
            13,
        ),
        (
            "lowercase group letter",
            "# Demo\n## Goal\nG\n## Tasks\n### a · now\n- [ ] 1 One\n",
            13,
        ),
        (
            "group missing description",
            "# Demo\n## Goal\nG\n## Tasks\n### A\n- [ ] 1 One\n",
            13,
        ),
        (
            "duplicate group letter",
            "# Demo\n## Goal\nG\n## Tasks\n### A · first\n- [ ] 1 One\n### A · again\n- [ ] 2 Two\n",
            15,
        ),
        (
            "empty group",
            "# Demo\n## Goal\nG\n## Tasks\n### A · empty\n### B · next\n- [ ] 1 One\n",
            13,
        ),
        (
            "invalid task mark",
            "# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [~] 1 Bad mark\n",
            14,
        ),
        (
            "duplicate task number",
            "# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n- [ ] 1 Duplicate\n",
            15,
        ),
        (
            "indented brief without task",
            "# Demo\n## Goal\nG\n## Tasks\n### A · now\n  Stray brief\n- [ ] 1 One\n",
            14,
        ),
        (
            "open question with only one choice",
            "# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n## Open questions\n1. Only one?\n   1. Yes\n",
            16,
        ),
        (
            "choice before question",
            "# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n## Open questions\n   1. Stray choice\n",
            16,
        ),
        (
            "invalid decision line",
            "# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n## Decisions\nNot a bullet\n",
            16,
        ),
        (
            "invalid progress verb",
            "# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n## Progress\n- 09:18 Exploded group A.\n",
            16,
        ),
    ];

    for (name, body, expected_line) in cases {
        let doc = format!("{header}{body}");
        let err = parse(&doc).expect_err(name);
        assert_eq!(err.line, expected_line, "{name}: {err}");
    }
}

const FRONT: &str = "---\nplan: demo\nstate: planning\ncoordinator: { model: m, effort: low }\nworkers: { models: [m], effort: low }\nat_once: 1\nanswers: none\n---\n";

#[test]
fn ordinary_task_titles_are_not_mistaken_for_owners() {
    for title in [
        "Fix @mention popup",
        "Edit openai/chat.rs",
        "Read local/config.rs",
        "Fix model: field parsing",
    ] {
        let source = format!("{FRONT}# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 {title}\n");
        let plan = parse(&source).unwrap_or_else(|error| panic!("{title}: {error}"));
        assert_eq!(plan.groups[0].tasks[0].title, title);
    }
}

#[test]
fn a_small_budget_prints_in_full_and_reads_back() {
    for budget in ["0.001", "0.125", "5"] {
        let source = format!(
            "{}budget: {budget}\n---\n# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n",
            FRONT.trim_end_matches("---\n")
        );
        let plan = parse(&source).unwrap();
        let printed = print(&plan);
        assert!(
            printed.contains(&format!("budget: {budget}\n")),
            "{printed}"
        );
        assert_eq!(parse(&printed).unwrap(), plan);
    }
}

#[test]
fn answering_edits_the_file_text_and_keeps_what_the_person_wrote() {
    let source = format!(
        "{FRONT}\n# Demo\n\n## Goal\nShip it.\n\n## Tasks\n\n### A · now\n- [ ] 1 One\n  keep this brief\n\n## Open questions\n1. Which colour?\n   1. Amber\n   2. Teal\n\n2. Which size?\n   1. Small\n   2. Large\n\n## Decisions\n- 09:14 You: earlier answer\n\n## Progress\n- 09:20 Started A\n"
    );
    let answered = answer_question_in_text(&source, 0, 2, "10:05", "You").unwrap();
    assert!(answered.contains("  keep this brief\n"), "{answered}");
    assert!(!answered.contains("1. Which colour?"), "{answered}");
    assert!(answered.contains("1. Which size?\n"), "{answered}");
    assert!(
        answered.contains("- 09:14 You: earlier answer\n- 10:05 You: Which colour? -> Teal\n"),
        "{answered}"
    );
    let plan = parse(&answered).unwrap();
    assert_eq!(plan.open_questions.len(), 1);
    assert_eq!(plan.decisions[1].time.as_deref(), Some("10:05"));

    // The last answer takes the section away and adds Decisions if missing.
    let source = format!(
        "{FRONT}# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n## Open questions\n1. Go?\n   1. Yes\n   2. No\n"
    );
    let answered = answer_question_in_text(&source, 0, 1, "11:00", "You").unwrap();
    assert!(!answered.contains("## Open questions"), "{answered}");
    assert!(
        answered.ends_with("## Decisions\n- 11:00 You: Go? -> Yes\n"),
        "{answered}"
    );
    assert!(parse(&answered).unwrap().open_questions.is_empty());

    // A choice that doesn't exist changes nothing.
    assert!(answer_question_in_text(&source, 0, 9, "11:00", "You").is_err());
}

#[test]
fn a_task_is_done_when_its_brief_says() {
    let task = PlanTask {
        number: 1,
        status: TaskStatus::Pending,
        title: "Find chains".to_owned(),
        brief: vec![
            "Add `chains()` to model.rs. Done when `cargo test -p reviews chains`".to_owned(),
            "passes.".to_owned(),
        ],
    };
    assert_eq!(
        task.done_when().as_deref(),
        Some("Done when `cargo test -p reviews chains` passes.")
    );
    let bare = PlanTask {
        brief: vec!["Add it.".to_owned()],
        ..task
    };
    assert_eq!(bare.done_when(), None);
}

#[test]
fn a_tasks_evals_are_its_brief_s_eval_lines_and_no_part_of_its_goal() {
    let text = "# Demo\n## Goal\nG\n## Tasks\n### A · now\n- [ ] 1 One\n  Keep the lane. Done when it\n  \
                holds in both themes.\n  Eval: cargo test -p snout-tui lane\n  Eval: `just \"check it\"`\n";
    let plan = parse(&format!("{FRONT}\n{text}")).expect("the plan");
    let task = &plan.groups[0].tasks[0];
    assert_eq!(
        task.evals(),
        ["cargo test -p snout-tui lane", "just \"check it\""]
    );
    assert_eq!(
        task.done_when().as_deref(),
        Some("Done when it holds in both themes.")
    );
    assert_eq!(parse(&print(&plan)).expect("it reads back"), plan);

    let empty = text.replace("Eval: cargo test -p snout-tui lane", "Eval:");
    let error = parse(&format!("{FRONT}\n{empty}")).expect_err("no command");
    let line = format!("{FRONT}\n{empty}")
        .lines()
        .position(|line| line.trim() == "Eval:")
        .expect("the line")
        + 1;
    assert_eq!(error.line, line);
}

#[test]
fn a_raised_effort_stays_within_the_plan() {
    assert_eq!(PlanEffort::Low.raised(PlanEffort::High), PlanEffort::Medium);
    assert_eq!(PlanEffort::High.raised(PlanEffort::High), PlanEffort::High);
    assert_eq!(PlanEffort::Max.raised(PlanEffort::Max), PlanEffort::Max);
    // A task already past the plan's limit keeps its own.
    assert_eq!(PlanEffort::High.raised(PlanEffort::Low), PlanEffort::High);
}

#[test]
fn a_progress_note_keeps_its_reasons_on_the_lines_under_it() {
    let text = RFC_EXAMPLE.to_owned()
        + "- 10:42 Learned: task 2 runs again — local/other · high\n  The file was locked.\n  It copies now.\n- 10:50 Taken: group A — 4e1a9c2\n";
    let plan = parse(&text).expect("the plan parses");
    let notes = &plan.progress[plan.progress.len() - 2..];
    assert_eq!(notes[0].kind, ProgressKind::Learned);
    assert_eq!(notes[0].headline(), "task 2 runs again");
    assert_eq!(notes[0].meta(), Some("local/other · high"));
    assert_eq!(notes[0].body, ["The file was locked.", "It copies now."]);
    assert_eq!(notes[0].reasons(), "The file was locked.\nIt copies now.");
    assert_eq!(notes[1].headline(), "group A");
    assert_eq!(notes[1].meta(), Some("4e1a9c2"));
    assert!(notes[1].body.is_empty());
    // Printed, it reads back the same.
    assert_eq!(
        parse(&print(&plan)).expect("it reads back").progress,
        plan.progress
    );
}

#[test]
fn a_note_written_on_one_line_splits_at_its_first_colon() {
    let text = RFC_EXAMPLE.to_owned()
        + "- 10:42 Learned: task 2 failed, so the plan's tasks changed: Copy it.\n";
    let plan = parse(&text).expect("the plan parses");
    let note = plan.progress.last().expect("a note");
    assert_eq!(
        note.headline(),
        "task 2 failed, so the plan's tasks changed"
    );
    assert_eq!(note.reasons(), "Copy it.");
    assert_eq!(note.meta(), None);
}
