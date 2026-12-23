use std::path::Path;

use agenkitty_core::recipes::{RECIPES_FILE, Recipes};
use agenkitty_core::{PolicyDecision, PolicyEvaluator, ToolProfile};
use agk_core::ToolCall;
use serde_json::{Value, json};

use super::RecipeTrust;
use super::load::{Loaded, load};

/// What a call of `test` or `ship` needs before it runs.
#[derive(Debug, PartialEq)]
pub(crate) enum Gate {
    Block(String),
    /// Run with these arguments.
    Run(Value),
    /// Ask first, showing `detail`. Allowing trusts the recipes in `text`.
    Ask {
        reason: String,
        detail: Value,
        args: Value,
        text: Option<String>,
    },
}

/// Names the recipes a call was let through with, so that a file changed
/// since doesn't run in their place.
pub(crate) fn recipes_hash(text: &str) -> String {
    agk_primitives::sha256_hex(text.as_bytes())
}

/// Decide a call of `test`. Recipes the person trusts run in the sandbox
/// without asking. So do any in Auto that the sandbox confines, as commands
/// do there. Others ask, showing every command they have.
pub(crate) fn gate(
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
    // Without recipes that read, nothing runs and the tool says why.
    let Ok(Some(Loaded { text, recipes })) = load(workspace) else {
        if let Some(args) = args.as_object_mut() {
            args.remove("recipes");
        }
        return Gate::Run(args);
    };
    if !args.is_object() {
        args = json!({});
    }
    args["recipes"] = json!(recipes_hash(&text));
    if decision == PolicyDecision::Allow {
        return Gate::Run(args);
    }
    let project_asks = policy
        .spec(&call.tool_id)
        .is_some_and(|spec| policy.explicit_mode(spec).is_some());
    let trusted = is_trusted(trust, workspace, &text);
    let auto = profile == Some(ToolProfile::Auto);
    if !project_asks && (trusted || auto && confined(test_commands(&recipes))) {
        return Gate::Run(args);
    }
    let reason = if trusted {
        "this project asks before it runs commands".to_owned()
    } else {
        format!("{RECIPES_FILE} is new here or changed outside Snout")
    };
    let commands: Vec<&str> = test_commands(&recipes).collect();
    Gate::Ask {
        reason,
        detail: json!({
            "scope": call.args["scope"].as_str().unwrap_or("changed files"),
            "commands": commands,
        }),
        args,
        text: Some(text),
    }
}

/// Whether the person lets the recipes in `text` run.
pub(crate) fn is_trusted(trust: Option<&RecipeTrust>, workspace: &Path, text: &str) -> bool {
    trust.is_some_and(|trust| trust.is_trusted(workspace, text).unwrap_or(false))
}

fn test_commands(recipes: &Recipes) -> impl Iterator<Item = &str> {
    recipes
        .test
        .default
        .iter()
        .chain(recipes.test.scopes.iter().flat_map(|scope| &scope.run))
        .map(String::as_str)
}

/// Whether Auto may run `commands` unasked: the sandbox confines them and
/// none changes git.
#[cfg(unix)]
pub(crate) fn confined<'a>(mut commands: impl Iterator<Item = &'a str>) -> bool {
    commands.all(crate::tools::process::auto_runs_script)
}

#[cfg(not(unix))]
pub(crate) fn confined<'a>(_commands: impl Iterator<Item = &'a str>) -> bool {
    false
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod tests;
