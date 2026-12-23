//! Record a run in the plan file's own text: its state, branch and base, the
//! marks on its task lines, and its progress notes.
//!
//! As with answering a question, the file belongs to the person too: every
//! line Snout doesn't change stays as they wrote it, comments included. Each
//! edit is parsed again before it is returned, so a file is never written in
//! a shape that wouldn't read back.

use super::answer::add_decision;
use super::model::{Plan, PlanFrontMatter, PlanTask, TaskStatus};
use super::parse;

fn lines_of(source: &str) -> Vec<String> {
    let mut lines: Vec<String> = source.split_inclusive('\n').map(str::to_owned).collect();
    if let Some(last) = lines.last_mut()
        && !last.ends_with('\n')
    {
        last.push('\n');
    }
    lines
}

fn reparse(edited: &str) -> Result<Plan, String> {
    parse(edited).map_err(|error| format!("The edited plan doesn't parse: {error}"))
}

/// The lines between the front matter's opening and closing `---`.
fn front_matter(lines: &[String]) -> Option<(usize, usize)> {
    if lines.first()?.trim_end() != "---" {
        return None;
    }
    let close = lines[1..]
        .iter()
        .position(|line| line.trim_end() == "---")?
        + 1;
    Some((1, close))
}

/// Set the top-level front matter field `key` to `value`, keeping a comment
/// after the old value. A field that isn't there is added at the end.
pub fn set_field_in_text(source: &str, key: &str, value: &str) -> Result<String, String> {
    let mut lines = lines_of(source);
    let (start, close) = front_matter(&lines).ok_or("The plan has no front matter")?;
    let prefix = format!("{key}:");
    let existing = (start..close).find(|at| lines[*at].starts_with(&prefix));
    match existing {
        Some(at) => {
            // The spacing before a comment stays as the person laid it out.
            let comment = lines[at]
                .find(" #")
                .map(|space| {
                    let value_end = lines[at][..space].trim_end().len();
                    lines[at][value_end..].trim_end().to_owned()
                })
                .unwrap_or_default();
            lines[at] = format!("{key}: {value}{comment}\n");
        }
        None => lines.insert(close, format!("{key}: {value}\n")),
    }
    let edited = lines.concat();
    reparse(&edited)?;
    Ok(edited)
}

/// Take the top-level front matter field `key`, one line long, out.
pub fn clear_field_in_text(source: &str, key: &str) -> Result<String, String> {
    let mut lines = lines_of(source);
    let (start, close) = front_matter(&lines).ok_or("The plan has no front matter")?;
    let prefix = format!("{key}:");
    if let Some(at) = (start..close).find(|at| lines[*at].starts_with(&prefix)) {
        lines.remove(at);
    }
    let edited = lines.concat();
    reparse(&edited)?;
    Ok(edited)
}

/// Add `decision`, a whole `- ` bullet on one line, under `## Decisions`.
pub fn add_decision_in_text(source: &str, decision: &str) -> Result<String, String> {
    let mut lines = lines_of(source);
    add_decision(&mut lines, &format!("{}\n", decision.trim_end()));
    let edited = lines.concat();
    let before = reparse(source)?.decisions.len();
    if reparse(&edited)?.decisions.len() != before + 1 {
        return Err("The decision couldn't be added safely".to_owned());
    }
    Ok(edited)
}

/// Put `front` in place of the whole front matter, as when its limits come
/// from settings. The rest of the file stays as it was written.
pub fn set_front_matter_in_text(source: &str, front: &PlanFrontMatter) -> Result<String, String> {
    let lines = lines_of(source);
    let (_, close) = front_matter(&lines).ok_or("The plan has no front matter")?;
    let edited = super::print::print_front_matter(front) + &lines[close + 1..].concat();
    reparse(&edited)?;
    Ok(edited)
}

/// Mark task `number`'s line with `status`.
pub fn set_task_mark_in_text(
    source: &str,
    number: u32,
    status: TaskStatus,
) -> Result<String, String> {
    let mut lines = lines_of(source);
    let (heading, end) = section(&lines, "Tasks").ok_or("The plan has no tasks")?;
    let wanted = number.to_string();
    let at = (heading + 1..end)
        .find(|at| {
            let line = &lines[*at];
            line.starts_with("- [")
                && line
                    .get(6..)
                    .and_then(|rest| rest.split_whitespace().next())
                    == Some(wanted.as_str())
        })
        .ok_or_else(|| format!("The plan has no task {number}"))?;
    let mut line = lines[at].clone();
    line.replace_range(3..4, &status.mark().to_string());
    lines[at] = line;
    let edited = lines.concat();
    let plan = reparse(&edited)?;
    let marked = plan
        .groups
        .iter()
        .flat_map(|group| &group.tasks)
        .any(|task| task.number == number && task.status == status);
    if !marked {
        return Err(format!("Task {number} couldn't be marked safely"));
    }
    Ok(edited)
}

/// Add `task` as the last of group `letter`. A plan without that group gets
/// it after the others, and `starts` says when it runs.
pub fn add_task_in_text(
    source: &str,
    letter: char,
    starts: Option<&str>,
    task: &PlanTask,
) -> Result<String, String> {
    let before = reparse(source)?;
    let mut lines = lines_of(source);
    let (tasks, end) = section(&lines, "Tasks").ok_or("The plan has no tasks")?;
    let mut added = vec![format!(
        "- [{}] {} {}\n",
        task.status.mark(),
        task.number,
        task.title
    )];
    added.extend(task.brief.iter().map(|line| format!("  {line}\n")));
    let mut headings = (tasks + 1..end).filter(|at| lines[*at].starts_with("### "));
    let within = match before
        .groups
        .iter()
        .position(|group| group.letter == letter)
    {
        Some(group) => {
            headings
                .by_ref()
                .nth(group)
                .ok_or_else(|| format!("Group {letter} has no heading"))?;
            headings.next().unwrap_or(end)
        }
        None => {
            let starts = starts.ok_or_else(|| format!("The plan has no group {letter}"))?;
            added.insert(0, format!("\n### {letter} · {starts}\n"));
            end
        }
    };
    let last = (tasks..within)
        .rev()
        .find(|at| !lines[*at].trim().is_empty())
        .unwrap_or(tasks);
    lines.splice(last + 1..last + 1, added);
    let edited = lines.concat();
    let after = reparse(&edited)?;
    let count = |plan: &Plan| -> usize { plan.groups.iter().map(|group| group.tasks.len()).sum() };
    let there = after
        .groups
        .iter()
        .any(|group| group.letter == letter && group.tasks.last() == Some(task));
    if !there || count(&after) != count(&before) + 1 {
        return Err(format!("Task {} couldn't be added safely", task.number));
    }
    Ok(edited)
}

/// Add `note`, a whole progress line such as `- 09:18 Started group A.`, at
/// the end of `## Progress`, which is made when there is none.
pub fn add_progress_in_text(source: &str, note: &str) -> Result<String, String> {
    let mut lines = lines_of(source);
    let line = format!("{}\n", note.trim_end());
    match section(&lines, "Progress") {
        Some((heading, end)) => {
            let last = (heading + 1..end)
                .rev()
                .find(|at| !lines[*at].trim().is_empty())
                .unwrap_or(heading);
            lines.insert(last + 1, line);
        }
        None => {
            if lines.last().is_some_and(|last| !last.trim().is_empty()) {
                lines.push("\n".to_owned());
            }
            lines.push("## Progress\n".to_owned());
            lines.push(line);
        }
    }
    let edited = lines.concat();
    let before = reparse(source)?.progress.len();
    if reparse(&edited)?.progress.len() != before + 1 {
        return Err("The progress note couldn't be added safely".to_owned());
    }
    Ok(edited)
}

/// Where a `## name` section runs: its heading line and the line after its
/// last, which is the next `## ` heading or the end.
fn section(lines: &[String], name: &str) -> Option<(usize, usize)> {
    let start = lines.iter().position(|line| {
        line.strip_prefix("## ")
            .is_some_and(|heading| heading.trim() == name)
    })?;
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.starts_with("## "))
        .map_or(lines.len(), |offset| start + 1 + offset);
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::PlanState;

    const PLAN: &str = "---
plan: stacked-reviews
state: planning            # planning | running | paused | done | stopped
coordinator:
  model: local/default
  effort: medium
workers:
  models: [local/*]
  effort: high
at_once: 2
answers: not-critical
---

# Stacked reviews

## Goal
Show a stack as one row.

## Tasks

### A · its tasks run at once
- [ ] 1 Find chains
  Read the model. No edits.
- [ ] 2 Read the row model

### B · starts when A is taken
- [ ] 3 Fold a stack
";

    #[test]
    fn a_task_joins_its_group_or_gets_one_after_the_others() {
        let task = PlanTask {
            number: 4,
            status: TaskStatus::Pending,
            title: "Read the notes".to_owned(),
            brief: vec![
                "Edit only `notes.rs`.".to_owned(),
                "Done when it reads.".to_owned(),
                "Eval: cargo test notes".to_owned(),
            ],
        };
        let text = "- [ ] 4 Read the notes\n  Edit only `notes.rs`.\n  Done when it reads.\n  Eval: cargo test notes\n";
        let source = format!("{PLAN}\n## Decisions\n- One\n");
        let joined = add_task_in_text(&source, 'A', None, &task).unwrap();
        assert!(joined.contains(&format!("- [ ] 2 Read the row model\n{text}\n### B")));
        let own = add_task_in_text(&source, 'C', Some("starts when B is taken"), &task).unwrap();
        assert!(own.contains(&format!(
            "- [ ] 3 Fold a stack\n\n### C · starts when B is taken\n{text}\n## Decisions"
        )));
        assert!(add_task_in_text(&source, 'C', None, &task).is_err());
        // A number the plan has already can't come twice.
        let taken = PlanTask { number: 2, ..task };
        assert!(add_task_in_text(&source, 'B', None, &taken).is_err());
    }

    #[test]
    fn a_field_changes_in_place_and_keeps_its_comment() {
        let running = set_field_in_text(PLAN, "state", "running").unwrap();
        assert!(running.contains(
            "state: running            # planning | running | paused | done | stopped\n"
        ));
        let plan = parse(&running).unwrap();
        assert_eq!(plan.front_matter.state, PlanState::Running);

        let branched = set_field_in_text(&running, "branch", "plan/stacked-reviews").unwrap();
        let plan = parse(&branched).unwrap();
        assert_eq!(
            plan.front_matter.branch.as_deref(),
            Some("plan/stacked-reviews")
        );
        assert!(branched.contains("answers: not-critical\nbranch: plan/stacked-reviews\n---"));
    }

    #[test]
    fn a_task_mark_changes_only_its_line() {
        let taken = set_task_mark_in_text(PLAN, 1, TaskStatus::Taken).unwrap();
        assert!(taken.contains("- [x] 1 Find chains\n  Read the model. No edits.\n"));
        assert!(taken.contains("- [ ] 2 Read the row model"));
        let dropped = set_task_mark_in_text(&taken, 3, TaskStatus::Dropped).unwrap();
        assert!(dropped.contains("- [-] 3 Fold a stack"));
        assert!(set_task_mark_in_text(PLAN, 9, TaskStatus::Taken).is_err());
    }

    #[test]
    fn progress_notes_go_at_the_end_of_their_section() {
        let first = add_progress_in_text(PLAN, "- 09:18 Started group A.").unwrap();
        assert!(first.ends_with("- [ ] 3 Fold a stack\n\n## Progress\n- 09:18 Started group A.\n"));
        let second = add_progress_in_text(&first, "- 09:27 Taken: group A, a41c9e2.").unwrap();
        assert!(second.ends_with("- 09:18 Started group A.\n- 09:27 Taken: group A, a41c9e2.\n"));
        assert_eq!(parse(&second).unwrap().progress.len(), 2);
    }
}
