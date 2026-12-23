use serde_json::{Value, json};

use super::rpc::{error, success};
use crate::args::SessionOptions;
use crate::supervisor::FrameworkRunner;

/// The person saved the recipes in their own editor: what they saved runs
/// without asking, until it changes some other way.
pub(super) fn trust(
    options: &SessionOptions,
    runner: &FrameworkRunner,
    id: Value,
    params: &Value,
) -> Value {
    let (Some(workspace), Some(text)) = (runner.session_workspace(), params["text"].as_str())
    else {
        return error(id, -32602, "Recipes need an open workspace and their text");
    };
    let Some(trust) = options.recipe_trust() else {
        return success(id, json!({"trusted": false}));
    };
    match trust.trust(workspace, text) {
        Ok(()) => success(id, json!({"trusted": true})),
        Err(err) => {
            tracing::warn!(error = %err, "could not keep that the recipes are trusted");
            error(id, -32603, "Could not keep that these recipes are trusted")
        }
    }
}
