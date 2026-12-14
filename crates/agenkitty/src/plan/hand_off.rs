//! A goal that outgrows its session (RFC-123 flow 2): the session offers
//! `goal.plan` while it holds a goal of its own, drafts the plan in the same
//! prompt once the goal is handed over, and the draft starts on its own when
//! it asks the person nothing and the `[plan]` defaults cover every limit.

use std::path::Path;

use agenkitty_core::PolicyEvaluator;
use agenkitty_core::config::{NoBudget, PlanBudget, PlanConfigSection};
use agenkitty_core::plan::{
    GOAL_PLAN_TOOL, PLANS_DIR, Plan, parse, set_field_in_text, set_front_matter_in_text,
};
use agenkitty_core::policy::ToolMode;
use anyhow::{Context as _, Result, anyhow};

/// The session's tools, with `goal.plan` when the policy lets it run.
pub(crate) fn goal_tools(session_tools: &[String], policy: &PolicyEvaluator) -> Vec<String> {
    let mut ids = session_tools.to_vec();
    if !ids.iter().any(|id| id == GOAL_PLAN_TOOL)
        && policy
            .spec(GOAL_PLAN_TOOL)
            .is_some_and(|spec| policy.effective_mode(spec) != ToolMode::Deny)
    {
        ids.push(GOAL_PLAN_TOOL.to_owned());
    }
    ids
}

/// The first planning turn after the goal is handed over: what the session
/// learned is the drafting input.
pub(crate) fn drafting_prompt(goal: &str, reason: &str) -> String {
    format!(
        "The goal needs a plan: {reason}\n\nDraft the plan for it with plan.write, from what \
         this conversation found. Its `## Goal` is the session's goal, word for word:\n\n{}",
        goal.trim()
    )
}

/// `plan` with every limit from the `[plan]` defaults, when they set them
/// all. Without one of them, the plan waits for Start.
fn with_defaults(plan: &Plan, defaults: &PlanConfigSection) -> Option<Plan> {
    let PlanConfigSection {
        coordinator: Some(coordinator),
        workers: Some(workers),
        at_once: Some(at_once),
        answers: Some(answers),
        budget: Some(budget),
        machines: Some(machines),
    } = defaults
    else {
        return None;
    };
    let mut plan = plan.clone();
    let front = &mut plan.front_matter;
    front.coordinator = coordinator.clone();
    front.workers = workers.clone();
    front.at_once = *at_once;
    front.answers = *answers;
    front.budget = match budget {
        PlanBudget::Amount(amount) => Some(*amount),
        PlanBudget::Word(NoBudget::None) => None,
    };
    front.machines = machines.clone();
    Some(plan)
}

/// Ready the draft `slug` to take the session's goal: it branches from
/// `base`, the session's work. With `defaults`, its limits come from the
/// `[plan]` settings, and it is ready only when they set every one.
/// Returns whether it is ready.
pub(crate) fn ready_draft(
    workspace: &Path,
    slug: &str,
    base: &str,
    defaults: Option<&PlanConfigSection>,
) -> Result<bool> {
    let path = workspace.join(PLANS_DIR).join(format!("{slug}.md"));
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("Could not read the plan {slug}"))?;
    let mut text = text;
    if let Some(defaults) = defaults {
        let plan =
            parse(&text).map_err(|error| anyhow!("The plan {slug} doesn't read: {error}"))?;
        let Some(plan) = with_defaults(&plan, defaults) else {
            return Ok(false);
        };
        text =
            set_front_matter_in_text(&text, &plan.front_matter).map_err(|error| anyhow!(error))?;
    }
    let text = set_field_in_text(&text, "base", base).map_err(|error| anyhow!(error))?;
    super::planning::replace(&path, &text)?;
    Ok(true)
}
