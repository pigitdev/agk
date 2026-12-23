//! The ACP side of plan runs: starting a plan or carrying it on, pausing
//! or stopping it, answering its cards, deleting a plan, telling clients
//! how runs go, and carrying on the runs that were going when Snout last
//! stopped.

use std::path::Path;

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::{
    PLAN_RUN_STATUS_EVENT, PLAN_UNTRUSTED_ERROR, PLANS_DIR, PlanRunStatus, RunState, RunStep,
    TaskDraft, is_valid_slug,
};
use agk_core::stream::{SESSION_GOAL_META, SESSION_GOAL_OWNER_META};
use serde_json::{Value, json};

use crate::args::SessionOptions;
use crate::plan::run::{RunRequest, idle_status};
use crate::supervisor::{AgentRunOptions, FrameworkRunner};
use crate::tools::session::redact_text;

use super::rpc::{error, success};

/// The notification that tells a client a run's whole state.
pub(super) fn status_frame(status: &PlanRunStatus) -> Value {
    json!({"jsonrpc":"2.0","method":PLAN_RUN_STATUS_EVENT,"params":status})
}

fn slug_of(params: &Value) -> Option<&str> {
    params["slug"].as_str().filter(|slug| is_valid_slug(slug))
}

/// Start a plan for the session `session`, or carry on one that is paused,
/// stopped or couldn't go on.
pub(super) async fn start(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    run_options: &AgentRunOptions,
    session: &str,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Running a plan needs an open workspace");
    };
    if !workspace
        .join(PLANS_DIR)
        .join(format!("{slug}.md"))
        .is_file()
    {
        return error(id, -32602, "There is no plan by that name");
    }
    if let Ok(Some(status)) = idle_status(workspace, slug)
        && status.state == RunState::Done
    {
        return error(id, -32010, "This plan is done");
    }
    // A plan from elsewhere runs once the person says they read it.
    if params["trust"] == true {
        if let Some(trust) = options.plan_trust()
            && let Err(err) = trust.trust(workspace, slug)
        {
            return error(id, -32010, &redact_text(&format!("{err:#}")));
        }
    } else if !trusted(options, workspace, slug) {
        return error(
            id,
            PLAN_UNTRUSTED_ERROR,
            "This plan came from elsewhere. Read it, then start it saying you trust it",
        );
    }
    // One goal per session (RFC-123): a plan carries it only when the
    // session holds none of its own.
    let goal = plan_goal(workspace, slug);
    match runner.session_goal_owner(session).await {
        Ok(Some(owner)) if owner != slug => {
            return error(
                id,
                -32010,
                &format!("The session's goal is on the plan {owner}; clear it first"),
            );
        }
        Ok(None)
            if goal.is_some()
                && runner
                    .session_goal(session)
                    .await
                    .is_ok_and(|held| held.is_some())
                && runner
                    .goal_hand_off(session)
                    .await
                    .is_ok_and(|hand_off| hand_off.is_none()) =>
        {
            return error(
                id,
                -32010,
                "The session holds a goal of its own; clear it before starting a plan",
            );
        }
        _ => {}
    }
    let profile = match runner.session_tool_profile(run_options).await {
        Ok(profile) => profile,
        Err(err) => return error(id, -32010, &redact_text(&format!("{err:#}"))),
    };
    let request = RunRequest {
        workspace: workspace.to_path_buf(),
        slug: slug.to_owned(),
        session: session.to_owned(),
        profile,
    };
    match options
        .plan_runs()
        .start(request, |watcher| options.plan_host(workspace, watcher))
    {
        Ok(()) => {
            let mut result = json!({"slug":slug,"state":"running"});
            // The answer says the plan carries the goal now.
            if let Some(goal) = goal {
                match runner.hand_goal_to_plan(session, &goal, slug).await {
                    Ok(()) => {
                        result["_meta"][SESSION_GOAL_META] = json!(redact_text(&goal));
                        result["_meta"][SESSION_GOAL_OWNER_META] = json!({"plan": slug});
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "could not hand the session's goal to its plan");
                    }
                }
            }
            success(id, result)
        }
        Err(err) => error(id, -32010, &redact_text(&format!("{err:#}"))),
    }
}

/// The goal a plan carries: its `## Goal`.
fn plan_goal(workspace: &Path, slug: &str) -> Option<String> {
    let text =
        std::fs::read_to_string(workspace.join(PLANS_DIR).join(format!("{slug}.md"))).ok()?;
    let plan = agenkitty_core::plan::parse(&text).ok()?;
    Some(plan.goal.trim().to_owned()).filter(|goal| !goal.is_empty())
}

/// Pause a running plan, or carry on one that isn't running.
pub(super) async fn pause(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    run_options: &AgentRunOptions,
    session: &str,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Running a plan needs an open workspace");
    };
    match options.plan_runs().control(workspace, slug) {
        Some(control) if !control.is_idle() => {
            control.pause();
            success(id, json!({"slug":slug,"state":"pausing"}))
        }
        _ => start(options, runner, run_options, session, id, params).await,
    }
}

/// Stop a running plan now: its agents stop where they are, and it can
/// carry on later.
pub(super) fn stop(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Running a plan needs an open workspace");
    };
    match options.plan_runs().control(workspace, slug) {
        Some(control) => {
            control.stop();
            success(id, json!({"slug":slug,"state":"stopping"}))
        }
        None => error(id, -32010, "That plan isn't running"),
    }
}

/// Have the coordinator draft one more task for a plan that has started, in
/// the person's words. The run's status tells the draft, and a card settles
/// it.
pub(super) async fn add_task(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    run_options: &AgentRunOptions,
    session: &str,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let Some(words) = params["words"].as_str() else {
        return error(id, -32602, "Say what the task is to do");
    };
    let changes = match &params["changes"] {
        Value::Null => None,
        changes => match serde_json::from_value::<TaskDraft>(changes.clone()) {
            Ok(changes) => Some(changes),
            Err(_) => return error(id, -32602, "The draft to change doesn't read"),
        },
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Adding a task needs an open workspace");
    };
    match idle_status(workspace, slug) {
        Ok(None) => {
            return error(
                id,
                -32010,
                "The plan hasn't started; revise its draft instead",
            );
        }
        Ok(Some(status)) if status.state == RunState::Done => {
            return error(
                id,
                -32010,
                "This plan is done; new work starts with /goal or /plan",
            );
        }
        Ok(Some(_)) => {}
        Err(err) => return error(id, -32010, &redact_text(&format!("{err:#}"))),
    }
    // Its coordinator works from the plan, so a plan from elsewhere is read
    // and trusted first.
    if !trusted(options, workspace, slug) {
        return error(
            id,
            PLAN_UNTRUSTED_ERROR,
            "This plan changed elsewhere. Read it and carry it on saying you trust it first",
        );
    }
    let profile = match runner.session_tool_profile(run_options).await {
        Ok(profile) => profile,
        Err(err) => return error(id, -32010, &redact_text(&format!("{err:#}"))),
    };
    let request = RunRequest {
        workspace: workspace.to_path_buf(),
        slug: slug.to_owned(),
        session: session.to_owned(),
        profile,
    };
    match options
        .plan_runs()
        .add_task(request, words.to_owned(), changes, |watcher| {
            options.plan_host(workspace, watcher)
        })
        .await
    {
        Ok(()) => success(id, json!({"slug":slug})),
        Err(err) => error(id, -32010, &redact_text(&format!("{err:#}"))),
    }
}

/// Send a moved task of a running plan back to its machine.
pub(super) async fn send_back(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let Some(task) = params["task"]
        .as_u64()
        .and_then(|task| u32::try_from(task).ok())
    else {
        return error(id, -32602, "A task is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Running a plan needs an open workspace");
    };
    let Some(control) = options.plan_runs().control(workspace, slug) else {
        return error(id, -32010, "That plan isn't running");
    };
    match control.send_back(task).await {
        Ok(()) => success(id, json!({"slug":slug,"task":task})),
        Err(err) => error(id, -32010, &redact_text(&format!("{err:#}"))),
    }
}

/// Delete a plan that isn't running: its files, its worktrees, and the
/// branches with no work of their own. Answers with the branches kept.
pub(super) async fn delete(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    session: &str,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Deleting a plan needs an open workspace");
    };
    match options
        .plan_runs()
        .delete(
            workspace,
            slug,
            options.plan_machines(),
            options.plan_worktrees(),
        )
        .await
    {
        Ok(deleted) => {
            // The goal it carried leaves the session with it.
            if let Err(err) = runner.release_plan_goal(session, slug).await {
                tracing::warn!(error = %err, "could not clear a deleted plan's goal");
            }
            if let Some(trust) = options.plan_trust()
                && let Err(err) = trust.forget(workspace, slug)
            {
                tracing::warn!(error = %err, "could not forget a deleted plan's trust");
            }
            success(id, json!({"slug":slug,"kept":deleted.kept}))
        }
        Err(err) => error(id, -32010, &redact_text(&format!("{err:#}"))),
    }
}

/// Answer a running plan's card. Choices count from 1, as the person
/// presses them.
pub(super) async fn answer(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let (Some(card), Some(choice)) = (params["card"].as_u64(), params["choice"].as_u64()) else {
        return error(id, -32602, "A card and a choice are required");
    };
    let Some(choice) = usize::try_from(choice)
        .ok()
        .and_then(|choice| choice.checked_sub(1))
    else {
        return error(id, -32602, "Choices count from 1");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Running a plan needs an open workspace");
    };
    let Some(control) = options.plan_runs().control(workspace, slug) else {
        return error(id, -32010, "That plan isn't running");
    };
    match control.answer(card, choice).await {
        Ok(()) => success(id, json!({"slug":slug})),
        Err(err) => error(id, -32010, &redact_text(&format!("{err:#}"))),
    }
}

/// Whether the plan runs as it stands without asking the person again.
/// With nowhere to keep trust, every plan asks.
fn trusted(options: &SessionOptions, workspace: &Path, slug: &str) -> bool {
    options
        .plan_trust()
        .is_some_and(|trust| trust.is_trusted(workspace, slug).unwrap_or(false))
}

/// Whether the plan `slug` runs as it stands, for a client to say so
/// before the person tries to start it.
pub(super) fn trust(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Plans need an open workspace");
    };
    success(
        id,
        json!({"slug": slug, "trusted": trusted(options, workspace, slug)}),
    )
}

/// The transcript of one of a plan's agents, as the frames loading its
/// thread would replay. Only a thread the run itself reports is read.
pub(super) async fn transcript(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    id: Value,
    params: &Value,
) -> Value {
    let Some(slug) = slug_of(params) else {
        return error(id, -32602, "A plan name is required");
    };
    let Some(thread) = params["thread"].as_str() else {
        return error(id, -32602, "An agent's thread is required");
    };
    let Some(workspace) = runner.session_workspace() else {
        return error(id, -32602, "Running a plan needs an open workspace");
    };
    let status = match options.plan_runs().status(workspace, slug) {
        Some(status) => Some(status),
        None => match idle_status(workspace, slug) {
            Ok(status) => status,
            Err(err) => return error(id, -32010, &redact_text(&format!("{err:#}"))),
        },
    };
    let Some(status) = status else {
        return error(id, -32010, "That plan hasn't run");
    };
    if !runs_thread(&status, thread) {
        return error(id, -32602, "That isn't one of the plan's agents");
    }
    let (history, events) = match runner.agent_replay(thread).await {
        Ok(replay) => replay,
        Err(err) => return error(id, -32010, &redact_text(&format!("{err:#}"))),
    };
    let mut frames = Vec::new();
    if let Err(err) =
        super::replay::write_replay(&mut frames, thread, &history, &events, false, false).await
    {
        return error(id, -32603, &redact_text(&format!("{err:#}")));
    }
    let frames: Vec<Value> = String::from_utf8_lossy(&frames)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    success(
        id,
        json!({"slug": slug, "thread": thread, "frames": frames}),
    )
}

/// Whether `thread` is one of the run's workers or check fixers.
fn runs_thread(status: &PlanRunStatus, thread: &str) -> bool {
    status
        .tasks
        .iter()
        .any(|task| task.thread.as_deref() == Some(thread))
        || status.steps.iter().any(
            |step| matches!(step, RunStep::Check { fixer: Some(fixer), .. } if fixer == thread),
        )
}

/// Carry on the workspace's runs that were going when Snout last stopped,
/// now that a session in it is open, and return the state of every other
/// run of the workspace for the client: one that starts is heard from like
/// any running plan.
pub(super) fn resume(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    session: &str,
) -> Vec<Value> {
    let Some(workspace) = runner.session_workspace() else {
        return Vec::new();
    };
    let mut frames = Vec::new();
    for slug in logged_plans(workspace) {
        let runs = options.plan_runs();
        if runs.is_running(workspace, &slug) {
            if let Some(status) = runs.status(workspace, &slug) {
                frames.push(status_frame(&status));
            }
            continue;
        }
        let Ok(Some(status)) = idle_status(workspace, &slug) else {
            continue;
        };
        if status.state == RunState::Running && trusted(options, workspace, &slug) {
            // The run keeps the session and profile it started with.
            let request = RunRequest {
                workspace: workspace.to_path_buf(),
                slug: slug.clone(),
                session: session.to_owned(),
                profile: ToolProfile::default(),
            };
            if runs
                .start(request, |watcher| options.plan_host(workspace, watcher))
                .is_ok()
            {
                continue;
            }
        }
        frames.push(status_frame(&status));
    }
    frames
}

/// Plans of the workspace that have a run log.
fn logged_plans(workspace: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(workspace.join(PLANS_DIR)) else {
        return Vec::new();
    };
    let mut slugs: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let slug = name.to_str()?.strip_suffix(".log.jsonl")?;
            is_valid_slug(slug).then(|| slug.to_owned())
        })
        .collect();
    slugs.sort();
    slugs
}
