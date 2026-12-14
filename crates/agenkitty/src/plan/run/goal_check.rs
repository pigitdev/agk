//! The plan's goal check (RFC-123): once its last group is taken, the
//! coordinator reads the plan's branch and says whether the plan's goal
//! holds there. A plan is done only when it does.

use std::path::Path;

use agenkitty_core::plan::Plan;
use anyhow::{Context as _, Result, bail};

use super::git;
use super::recover::{Asking, Coordinator, json_in};

const RULES: &str = "\
You are the coordinator of a plan whose tasks are all done. You check \
whether the plan's goal holds on the plan's branch, which is the folder you \
are in. You can read files but not change them, and you don't run commands. \
Nothing counts as done because a task or a note says so: read the work.";

const FORMAT: &str = "\
Answer with a JSON object and nothing else:\n\
{\"verdict\": \"met\" | \"not_yet\" | \"stuck\", \"why\": \"one or two sentences\", \
\"missing\": \"for not_yet: what is missing or broken, one item per line\"}";

/// What the plan's goal check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GoalVerdict {
    /// The goal holds on the plan's branch.
    Met(String),
    /// Something the goal asks for is missing: what, for the replan.
    NotYet { why: String, missing: String },
    /// Only the person can get it there.
    Stuck(String),
}

/// What the check reads besides the branch.
pub(super) struct GoalCheck<'a> {
    pub plan: &'a Plan,
    /// The plan's worktree.
    pub tree: &'a Path,
    /// Where in it the person's folder is.
    pub root: &'a Path,
    /// The commit the plan started from.
    pub base: &'a str,
    /// The checks that passed on the branch.
    pub checks: Vec<String>,
}

/// Ask the coordinator whether the plan's goal is met.
pub(super) async fn check_goal(
    coordinator: &Coordinator,
    check: &GoalCheck<'_>,
) -> Result<GoalVerdict> {
    let prompt = prompt(check).await;
    let mut asking = Asking::new(coordinator, check.root, prompt, FORMAT).with_rules(RULES);
    loop {
        let text = asking.answer().await?;
        match read_verdict(&text) {
            Ok(verdict) => return Ok(verdict),
            Err(error) => asking.wrong(error)?,
        }
    }
}

async fn prompt(check: &GoalCheck<'_>) -> String {
    let plan = check.plan;
    let mut prompt = format!(
        "Plan: {}\n\nGoal:\n{}\n\nEvery group of the plan is taken. Check the goal against \
         the plan's branch: read the files the work changed.\n",
        plan.title,
        plan.goal.trim()
    );
    let range = format!("{}..HEAD", check.base);
    if let Ok(log) = git::git(check.tree, &["log", "--oneline", "--no-decorate", &range]).await
        && !log.trim().is_empty()
    {
        prompt.push_str(&format!(
            "\nCommits since the plan started from {}:\n{}\n",
            git::short(check.base),
            log.trim()
        ));
    }
    if let Ok(stat) = git::git(check.tree, &["diff", "--stat", check.base, "HEAD"]).await
        && !stat.trim().is_empty()
    {
        prompt.push_str(&format!("\nWhat changed:\n{}\n", stat.trim_end()));
    }
    if !check.checks.is_empty() {
        prompt.push_str("\nChecks that passed on the branch:\n");
        for command in &check.checks {
            prompt.push_str(&format!("- {command}\n"));
        }
    }
    if !plan.progress.is_empty() {
        prompt.push_str("\nThe plan's progress notes, oldest first:\n");
        for note in &plan.progress {
            prompt.push_str(&format!("- {}{}\n", note.kind.as_str(), note.rest));
            for line in &note.body {
                prompt.push_str(&format!("  {line}\n"));
            }
        }
    }
    prompt.push_str(&format!(
        "\nDecide one of these:\n\
         - met: the goal holds on the branch.\n\
         - not_yet: something the goal asks for is missing or broken. Say what, so the \
         coordinator can add the tasks that get it there.\n\
         - stuck: only the person can get it there, such as access, a tool, or a decision \
         the plan doesn't make.\n\n{FORMAT}"
    ));
    prompt
}

fn read_verdict(text: &str) -> Result<GoalVerdict> {
    let value = json_in(text).context("There's no JSON object in your answer")?;
    let why = value["why"]
        .as_str()
        .map(str::trim)
        .filter(|why| !why.is_empty())
        .context("\"why\" is missing")?
        .to_owned();
    match value["verdict"].as_str().map(str::trim) {
        Some("met") => Ok(GoalVerdict::Met(why)),
        Some("not_yet") => {
            let missing = value["missing"]
                .as_str()
                .map(str::trim)
                .filter(|missing| !missing.is_empty())
                .context("\"missing\" is missing: say what the goal still needs")?
                .to_owned();
            Ok(GoalVerdict::NotYet { why, missing })
        }
        Some("stuck") => Ok(GoalVerdict::Stuck(why)),
        Some(other) => bail!("\"{other}\" isn't a verdict: use met, not_yet or stuck"),
        None => bail!("\"verdict\" is missing"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_verdict_reads_from_the_coordinator_s_answer() {
        assert_eq!(
            read_verdict("```json\n{\"verdict\": \"met\", \"why\": \"It holds.\"}\n```")
                .expect("reads"),
            GoalVerdict::Met("It holds.".to_owned())
        );
        assert_eq!(
            read_verdict(
                "{\"verdict\": \"not_yet\", \"why\": \"Half done.\", \"missing\": \"stop on exit\"}"
            )
            .expect("reads"),
            GoalVerdict::NotYet {
                why: "Half done.".to_owned(),
                missing: "stop on exit".to_owned()
            }
        );
        assert!(read_verdict("{\"verdict\": \"not_yet\", \"why\": \"Half.\"}").is_err());
        assert!(read_verdict("{\"verdict\": \"maybe\", \"why\": \"Hm.\"}").is_err());
        assert!(read_verdict("no json").is_err());
    }
}
