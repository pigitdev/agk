//! `test`: runs the repository's own test commands, as its recipes give
//! them (RFC-130).

use std::path::PathBuf;
use std::sync::Arc;

use agenkitty_core::recipes::{RECIPES_FILE, TEST_TOOL};
use agenkitty_run::Checker;
use agk::server::{AiTool, AiToolContext, BoxFuture};
use agk_core::{AgenkitError, AgenkitResult, ToolDescriptor};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::tools::session::redact_text;

/// How the file reads, for an agent that has to write one.
const SHAPE: &str = r#"[test]
default = ["just test"]

[[test.scope]]
name = "tui"
paths = ["crates/tui/**"]
run = ["cargo test -p tui"]

[[test.scope]]
name = "site"
dir = "vendor/site"
run = ["npm ci", "npm test"]

[ship]
before = ["just check"]
pr = "draft""#;

#[derive(Clone)]
pub struct TestTool {
    workspace: PathBuf,
    checker: Arc<dyn Checker>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestInput {
    /// `changed` (the default) for what the uncommitted changes touch, `all`
    /// for the whole repository, or scopes, files and folders by name, with
    /// commas between.
    #[serde(default)]
    pub scope: Option<String>,
    /// The recipes Snout let this call run, by hash. Snout sets it.
    #[serde(default)]
    #[schemars(skip)]
    recipes: Option<String>,
}

/// A [`TestReport`](agenkitty_core::recipes::TestReport).
#[derive(Clone, Debug, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct TestOutput(Value);

impl TestTool {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            checker: Arc::new(crate::plan::run::SandboxChecker),
        }
    }

    async fn run(&self, input: TestInput) -> anyhow::Result<TestOutput> {
        let Some(loaded) = crate::recipes::load(&self.workspace)? else {
            anyhow::bail!(
                "This repository has no {RECIPES_FILE} yet. Find how its tests run (a justfile, \
                 manifests, .gitmodules, CI), then write the file; the person is asked first. It \
                 reads like this:\n\n{SHAPE}\n\nA scope has paths, a dir its commands run in, or \
                 both. Changed files run the scopes that cover them, and default when none does"
            );
        };
        if input.recipes.as_deref() != Some(&crate::recipes::recipes_hash(&loaded.text)) {
            anyhow::bail!("{RECIPES_FILE} changed since this call was allowed. Call test again");
        }
        let (asked, chosen) =
            crate::recipes::choose(&self.workspace, &loaded.recipes, input.scope.as_deref())
                .await?;
        let report = crate::recipes::run(
            self.checker.as_ref(),
            crate::recipes::Place::here(&self.workspace),
            asked,
            &chosen,
        )
        .await?;
        Ok(TestOutput(serde_json::to_value(report)?))
    }
}

impl AiTool for TestTool {
    const ID: &'static str = TEST_TOOL;
    type Input = TestInput;
    type Output = TestOutput;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(
            TEST_TOOL,
            "Run this repository's tests with the commands in .agenkitty/recipes.toml, in the \
             command sandbox. Prefer it to running tests with the shell. Returns each command's \
             result and output. While the file is missing, call this to learn how it reads \
             before you write one. When a command itself is wrong, fix recipes.toml and say why in \
             a line. When the code is wrong, fix the code. Never change recipes.toml to hide a \
             failure.",
        )
        .side_effecting()
    }

    fn call(
        &self,
        input: Self::Input,
        ctx: AiToolContext,
    ) -> BoxFuture<'_, AgenkitResult<Self::Output>> {
        Box::pin(async move {
            tokio::select! {
                biased;
                () = ctx.cancelled() => Err(AgenkitError::Cancelled),
                output = self.run(input) => output.map_err(|error| {
                    AgenkitError::validation(redact_text(&format!("{error:#}")))
                }),
            }
        })
    }
}
