//! The ACP side of planning (RFC-123): putting a session into planning and
//! taking it out, and kicking off the goal of its draft.

use agenkitty_core::plan::{PLANS_DIR, Plan, is_valid_slug};
use agk_core::stream::{SESSION_GOAL_META, SESSION_GOAL_OWNER_META};
use serde_json::{Value, json};

use crate::args::SessionOptions;
use crate::settings::ConfigChange;
use crate::supervisor::{AgentRunOptions, FrameworkRunner};
use crate::tools::session::redact_text;

use super::rpc::{error, success};

/// The session's planning state for its open result's `_meta`, when it is
/// planning.
pub(super) async fn planning_meta(runner: &FrameworkRunner, session: &str) -> Option<Value> {
    if !runner.session_planning(session).await.unwrap_or(false) {
        return None;
    }
    let draft = runner
        .session_workspace()
        .and_then(|workspace| crate::plan::session_draft(workspace, session))
        .map(|(slug, _)| slug);
    Some(json!({ "draft": draft }))
}

/// Put the session into planning, or take it out. The answer's
/// `configOptions` is the session's configuration from now on. `draft` names
/// a draft to plan on with, whichever session drafted it.
pub(super) async fn set_planning(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    run_options: &AgentRunOptions,
    session: &str,
    id: Value,
    params: &Value,
) -> Value {
    let Some(on) = params["on"].as_bool() else {
        return error(id, -32602, "Say whether planning is on");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Planning needs an open workspace");
    };
    if on && let Some(slug) = params["draft"].as_str() {
        let trust = options.plan_trust();
        if let Err(err) = crate::plan::adopt_draft(workspace, slug, session, trust.as_ref()) {
            return error(id, -32010, &redact_text(&format!("{err:#}")));
        }
    }
    let change = ConfigChange {
        planning: Some(on),
        ..ConfigChange::default()
    };
    match runner
        .configuration_options(run_options, Some(&change))
        .await
    {
        Ok(config) => {
            let draft = crate::plan::session_draft(workspace, session).map(|(slug, _)| slug);
            let mut result = json!({"planning": on, "draft": draft});
            if let Some(config) = config {
                result["configOptions"] = config;
            }
            success(id, result)
        }
        Err(err) => error(id, -32010, &redact_text(&format!("{err:#}"))),
    }
}

/// Kick off the goal of the session's draft: here when it has one task, on
/// a plan when it has more. Either way the session leaves planning.
pub(super) async fn start(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    run_options: &AgentRunOptions,
    session: &str,
    id: Value,
    params: &Value,
) -> Value {
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Starting a plan needs an open workspace");
    };
    let draft = match params["slug"].as_str() {
        Some(slug) if is_valid_slug(slug) => crate::plan::session_draft(workspace, session)
            .filter(|(newest, _)| newest == slug)
            .or_else(|| draft_named(workspace, session, slug)),
        Some(_) => return error(id, -32602, "A plan name is required"),
        None => crate::plan::session_draft(workspace, session),
    };
    let Some((slug, plan)) = draft else {
        return error(
            id,
            -32010,
            "There's no draft to start · /plan ‹words› drafts one",
        );
    };
    // One goal per session: a goal it holds goes to the plan only when it
    // was handed over (`goal.plan`).
    let hand_off = runner.goal_hand_off(session).await.ok().flatten();
    if hand_off.is_none()
        && runner
            .session_goal(session)
            .await
            .is_ok_and(|goal| goal.is_some())
    {
        return error(id, -32010, "The session holds a goal · /goal clear first");
    }
    if !plan.open_questions.is_empty() {
        return error(id, -32010, "Answer the plan's open questions first");
    }
    let goal = plan.goal.trim().to_owned();
    if goal.is_empty() {
        return error(id, -32010, "The plan has no goal yet");
    }
    match plan.task_count() {
        0 => error(id, -32010, "The plan has no tasks yet"),
        1 => start_here(runner, run_options, workspace, id, &slug, &plan, goal).await,
        _ => {
            if let Some(hand_off) = &hand_off
                && let Err(err) = crate::plan::ready_draft(workspace, &slug, &hand_off.base, None)
            {
                return error(id, -32010, &redact_text(&format!("{err:#}")));
            }
            start_plan(options, runner, run_options, session, id, &slug, &plan).await
        }
    }
}

/// The draft `slug`, when it is one of this session's.
fn draft_named(workspace: &std::path::Path, session: &str, slug: &str) -> Option<(String, Plan)> {
    let text =
        std::fs::read_to_string(workspace.join(PLANS_DIR).join(format!("{slug}.md"))).ok()?;
    let plan = agenkitty_core::plan::parse(&text).ok()?;
    (plan.front_matter.state == agenkitty_core::plan::PlanState::Planning
        && plan.front_matter.session.as_deref() == Some(session))
    .then(|| (slug.to_owned(), plan))
}

/// A plan of one task needs no agents and no script: the session takes the
/// goal, and the task's brief starts its turn. The draft has served its
/// purpose and goes.
async fn start_here(
    runner: &FrameworkRunner,
    run_options: &AgentRunOptions,
    workspace: &std::path::Path,
    id: Value,
    slug: &str,
    plan: &Plan,
    goal: String,
) -> Value {
    let Some(task) = plan.groups.iter().flat_map(|group| &group.tasks).next() else {
        return error(id, -32010, "The plan has no tasks yet");
    };
    let change = ConfigChange {
        goal: Some(Some(goal.clone())),
        planning: Some(false),
        ..ConfigChange::default()
    };
    let config = match runner
        .configuration_options(run_options, Some(&change))
        .await
    {
        Ok(config) => config,
        Err(err) => return error(id, -32010, &redact_text(&format!("{err:#}"))),
    };
    let dir = workspace.join(PLANS_DIR);
    for file in [format!("{slug}.md"), format!("{slug}.js")] {
        if let Err(err) = std::fs::remove_file(dir.join(file))
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(error = %err, "could not remove a draft started here");
        }
    }
    let mut brief = task.title.clone();
    if !task.brief.is_empty() {
        brief.push_str("\n\n");
        brief.push_str(&task.brief.join("\n"));
    }
    let mut result = json!({
        "mode": "here",
        "slug": slug,
        "title": redact_text(&plan.title),
        "goal": redact_text(&goal),
        "brief": redact_text(&brief),
        "_meta": {
            (SESSION_GOAL_META): redact_text(&goal),
            (SESSION_GOAL_OWNER_META): "session",
        },
    });
    if let Some(config) = config {
        result["configOptions"] = config;
    }
    success(id, result)
}

/// A plan of two or more tasks runs as a plan that carries the goal. The
/// session drafted it, so it runs without asking to be trusted.
async fn start_plan(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    run_options: &AgentRunOptions,
    session: &str,
    id: Value,
    slug: &str,
    plan: &Plan,
) -> Value {
    let workspace = runner.session_workspace().map(std::path::Path::to_path_buf);
    if let (Some(trust), Some(workspace)) = (options.plan_trust(), workspace.as_deref())
        && let Err(err) = trust.trust(workspace, slug)
    {
        return error(id, -32010, &redact_text(&format!("{err:#}")));
    }
    let answer = super::plan_runs::start(
        options,
        runner,
        run_options,
        session,
        id.clone(),
        &json!({"slug": slug, "trust": options.plan_trust().is_none()}),
    )
    .await;
    if answer.get("error").is_some() {
        return answer;
    }
    let change = ConfigChange {
        planning: Some(false),
        ..ConfigChange::default()
    };
    let config = match runner
        .configuration_options(run_options, Some(&change))
        .await
    {
        Ok(config) => config,
        Err(err) => {
            tracing::warn!(error = %err, "could not leave planning once the plan started");
            None
        }
    };
    let mut result = answer["result"].clone();
    result["mode"] = json!("plan");
    result["title"] = json!(redact_text(&plan.title));
    result["tasks"] = json!(plan.task_count());
    result["groups"] = json!(plan.group_count());
    if let Some(config) = config {
        result["configOptions"] = config;
    }
    success(id, result)
}
