use std::path::Path;

use agenkitty_core::recipes::PullRequest;
use agenkitty_core::{PolicyDecision, PolicyEvaluator, ToolProfile};
use agk_core::ToolCall;
use serde_json::{Value, json};

use super::push::Outgoing;
use crate::recipes::{Gate, RecipeTrust, confined, is_trusted, load, recipes_hash};
use crate::tools::session::redact_text;

/// Decide a call of `ship`. A commit stays on this machine: Auto makes it
/// once its checks may run. A push leaves it, so it always asks, whatever
/// the profile or the project's policy says, and shows what goes where.
pub(crate) async fn gate(
    policy: &PolicyEvaluator,
    profile: Option<ToolProfile>,
    workspace: &Path,
    trust: Option<&RecipeTrust>,
    call: &ToolCall,
) -> Gate {
    let decision = policy.evaluate_call(call);
    if let PolicyDecision::Deny { reason } = decision {
        return Gate::Block(reason);
    }
    let mut args = call.args.clone();
    if !args.is_object() {
        args = json!({});
    }
    // Only Snout says what was allowed.
    for ours in ["recipes", "seal"] {
        if let Some(args) = args.as_object_mut() {
            args.remove(ours);
        }
    }
    let loaded = match load(workspace) {
        Ok(loaded) => loaded,
        Err(error) => return Gate::Block(format!("{error:#}")),
    };
    let (text, before, pull_request) = match loaded {
        Some(loaded) => {
            let ship = loaded.recipes.ship;
            let pull_request = ship.as_ref().map(|ship| ship.pr).unwrap_or_default();
            let before = ship.map(|ship| ship.before).unwrap_or_default();
            (Some(loaded.text), before, pull_request)
        }
        None => (None, Vec::new(), PullRequest::default()),
    };
    if let Some(text) = &text {
        args["recipes"] = json!(recipes_hash(text));
    }
    if call.args["action"] == "push" {
        return push(workspace, args, text, &before, pull_request).await;
    }
    if decision == PolicyDecision::Allow {
        return Gate::Run(args);
    }
    let project_asks = policy
        .spec(&call.tool_id)
        .is_some_and(|spec| policy.explicit_mode(spec).is_some());
    let may_check = before.is_empty()
        || text
            .as_deref()
            .is_some_and(|text| is_trusted(trust, workspace, text))
        || confined(before.iter().map(String::as_str));
    if !project_asks && profile == Some(ToolProfile::Auto) && may_check {
        return Gate::Run(args);
    }
    let mut detail = shown(&call.args, &["title", "body", "branch", "files"]);
    detail["checks"] = json!(before);
    Gate::Ask {
        reason: "commit this work on this machine".to_owned(),
        detail,
        args,
        text,
    }
}

async fn push(
    workspace: &Path,
    mut args: Value,
    text: Option<String>,
    before: &[String],
    pull_request: PullRequest,
) -> Gate {
    let out = match Outgoing::read(workspace).await {
        Ok(out) => out,
        Err(error) => return Gate::Block(redact_text(&format!("{error:#}"))),
    };
    args["seal"] = json!(out.seal());
    let mut detail = shown(&args, &["title", "body"]);
    detail["branch"] = json!(out.branch);
    detail["to"] = json!(out.destination.shown());
    detail["commits"] = out
        .commits
        .iter()
        .map(|commit| format!("{} {}", commit.short(), commit.subject))
        .collect();
    detail["pull_request"] = json!(pull_request.word());
    detail["then"] = json!(if pull_request == PullRequest::None {
        "Snout reviews it and pushes fixes to this branch"
    } else {
        "Snout reviews it, pushes fixes to this branch and answers reviewers until it is merged or closed"
    });
    if !before.is_empty() {
        detail["checks"] = json!(before);
    }
    if !out.destination.programs.is_empty() {
        detail["git_settings_here"] = json!(
            out.destination
                .programs
                .iter()
                .map(|setting| redact_text(setting))
                .collect::<Vec<_>>()
        );
    }
    Gate::Ask {
        reason: match pull_request {
            PullRequest::Draft => "push, then a draft pull request",
            PullRequest::Ready => "push, then a pull request",
            PullRequest::None => "push the branch",
        }
        .to_owned(),
        detail,
        args,
        text,
    }
}

/// The named arguments that are there.
fn shown(args: &Value, names: &[&str]) -> Value {
    names
        .iter()
        .filter(|name| !args[**name].is_null())
        .map(|name| ((*name).to_owned(), args[*name].clone()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}
