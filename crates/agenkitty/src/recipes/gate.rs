use std::path::Path;

use agenkitty_core::recipes::{RECIPES_FILE, Recipes};
use agenkitty_core::{PolicyDecision, PolicyEvaluator, ToolProfile};
use agk_core::ToolCall;
use serde_json::{Value, json};

use super::RecipeTrust;
use super::load::{Loaded, load};

/// What a call of `test` needs before it runs.
#[derive(Debug, PartialEq)]
pub(crate) enum Gate {
    Block(String),
    /// Run with these arguments.
    Run(Value),
    /// Ask first, showing `detail`. Allowing trusts `text` as it stands.
    Ask {
        reason: String,
        detail: Value,
        args: Value,
        text: String,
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
    let trusted = trust.is_some_and(|trust| trust.is_trusted(workspace, &text).unwrap_or(false));
    if !project_asks && (trusted || profile == Some(ToolProfile::Auto) && confined(&recipes)) {
        return Gate::Run(args);
    }
    let reason = if trusted {
        "this project asks before it runs commands".to_owned()
    } else {
        format!("{RECIPES_FILE} is new here or changed outside agk")
    };
    let commands: Vec<&str> = test_commands(&recipes).collect();
    Gate::Ask {
        reason,
        detail: json!({
            "scope": call.args["scope"].as_str().unwrap_or("changed files"),
            "commands": commands,
        }),
        args,
        text,
    }
}

fn test_commands(recipes: &Recipes) -> impl Iterator<Item = &str> {
    recipes
        .test
        .default
        .iter()
        .chain(recipes.test.scopes.iter().flat_map(|scope| &scope.run))
        .map(String::as_str)
}

#[cfg(unix)]
fn confined(recipes: &Recipes) -> bool {
    test_commands(recipes).all(crate::tools::process::auto_runs_script)
}

#[cfg(not(unix))]
fn confined(_recipes: &Recipes) -> bool {
    false
}

#[cfg(test)]
#[path = "gate_tests.rs"]
mod tests;
