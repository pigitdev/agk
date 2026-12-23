use std::fmt::Write;

use super::model::{Plan, PlanFrontMatter};

/// Print a [`Plan`] in the canonical RFC-122 Markdown + YAML front-matter
/// format. Parsing the printed output always round-trips to the same [`Plan`].
pub fn print(plan: &Plan) -> String {
    let mut out = print_front_matter(&plan.front_matter);
    let _ = writeln!(out);
    let _ = writeln!(out, "# {}", plan.title);
    let _ = writeln!(out);
    let _ = writeln!(out, "## Goal");
    let _ = writeln!(out, "{}", plan.goal);
    let _ = writeln!(out);
    let _ = writeln!(out, "## Tasks");
    for group in &plan.groups {
        let _ = writeln!(out);
        let _ = writeln!(out, "### {} · {}", group.letter, group.starts_when);
        for task in &group.tasks {
            let _ = writeln!(
                out,
                "- [{}] {} {}",
                task.status.mark(),
                task.number,
                task.title
            );
            for brief_line in &task.brief {
                let _ = writeln!(out, "  {brief_line}");
            }
        }
    }
    if !plan.open_questions.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Open questions");
        for question in &plan.open_questions {
            let _ = writeln!(out, "{}. {}", question.number, question.question);
            for choice in &question.choices {
                let _ = writeln!(out, "   {}. {}", choice.number, choice.text);
            }
        }
    }
    if !plan.decisions.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Decisions");
        for decision in &plan.decisions {
            let _ = write!(out, "- ");
            if let Some(time) = &decision.time {
                let _ = write!(out, "{time} ");
            }
            if let Some(author) = &decision.author {
                let _ = write!(out, "{author}: ");
            }
            let _ = writeln!(out, "{}", decision.text);
        }
    }
    if !plan.progress.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Progress");
        for note in &plan.progress {
            let _ = write!(out, "- ");
            if let Some(time) = &note.time {
                let _ = write!(out, "{time} ");
            }
            let _ = writeln!(out, "{}{}", note.kind.as_str(), note.rest);
            for line in &note.body {
                let _ = writeln!(out, "  {line}");
            }
        }
    }
    out
}

/// Print a plan's front matter, between its `---` lines.
pub fn print_front_matter(fm: &PlanFrontMatter) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "---");
    let _ = writeln!(out, "plan: {}", fm.plan);
    let _ = writeln!(out, "state: {}", fm.state);
    let _ = writeln!(out, "coordinator:");
    let _ = writeln!(out, "  model: {}", fm.coordinator.model);
    let _ = writeln!(out, "  effort: {}", fm.coordinator.effort);
    let _ = writeln!(out, "workers:");
    let _ = writeln!(out, "  models: [{}]", fm.workers.models.join(", "));
    let _ = writeln!(out, "  effort: {}", fm.workers.effort);
    let _ = writeln!(out, "at_once: {}", fm.at_once);
    let _ = writeln!(out, "answers: {}", fm.answers);
    if let Some(budget) = fm.budget {
        // Shortest form that reads back as the same number: 0.001 stays 0.001.
        let _ = writeln!(out, "budget: {budget}");
    }
    if !fm.machines.is_empty() {
        let _ = writeln!(out, "machines: [{}]", fm.machines.join(", "));
    }
    if let Some(branch) = &fm.branch {
        let _ = writeln!(out, "branch: {branch}");
    }
    if let Some(base) = &fm.base {
        let _ = writeln!(out, "base: {base}");
    }
    if let Some(session) = &fm.session {
        let _ = writeln!(out, "session: {session}");
    }
    let _ = writeln!(out, "---");
    out
}
