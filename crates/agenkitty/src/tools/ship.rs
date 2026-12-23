//! `ship`: commits the conversation's work, and takes it out for review
//! (RFC-131).

use std::path::PathBuf;
use std::sync::Arc;

use agenkitty_core::recipes::RECIPES_FILE;
use agenkitty_core::ship::{SHIP_TOOL, ShipReport};
use agenkitty_run::Checker;
use agenkitty_run::git::git;
use agk::server::{AiTool, AiToolContext, BoxFuture};
use agk_core::{AgenkitError, AgenkitResult, ToolDescriptor};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::shipping::{CommitAsked, Gh, Outgoing, PushAsked, Pushed, Ships};
use crate::tools::session::redact_text;

#[derive(Clone)]
pub struct ShipTool {
    workspace: PathBuf,
    checker: Arc<dyn Checker>,
    gh: Gh,
    ships: Ships,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Run the repository's checks, make a branch when the work is on the
    /// base branch, and commit.
    Commit,
    /// Push the branch and open its pull request. The person is asked first.
    Push,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShipInput {
    pub action: Action,
    /// The commit's title, or the pull request's: what changed, in one line.
    /// A push without one takes the last commit's.
    #[serde(default)]
    pub title: Option<String>,
    /// What changed, why, and how it was checked, as you would tell a
    /// reviewer.
    #[serde(default)]
    pub body: Option<String>,
    /// For a commit on the base branch: a short name for the new branch,
    /// such as `fix/retry-jitter`.
    #[serde(default)]
    pub branch: Option<String>,
    /// For a commit: the files and folders this conversation's work changed.
    /// Leave out what someone else changed.
    #[serde(default)]
    pub files: Vec<String>,
    /// The recipes Snout let this call run, by hash. Snout sets it.
    #[serde(default)]
    #[schemars(skip)]
    recipes: Option<String>,
    /// What the person allowed to go out, by hash. Snout sets it.
    #[serde(default)]
    #[schemars(skip)]
    seal: Option<String>,
}

/// A [`ShipReport`].
#[derive(Clone, Debug, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct ShipOutput(Value);

impl ShipTool {
    pub(crate) fn new(workspace: impl Into<PathBuf>, gh: Gh, ships: Ships) -> Self {
        Self {
            workspace: workspace.into(),
            checker: Arc::new(crate::plan::run::SandboxChecker),
            gh,
            ships,
        }
    }

    async fn run(&self, input: ShipInput) -> anyhow::Result<ShipReport> {
        let loaded = crate::recipes::load(&self.workspace)?;
        let hash = loaded
            .as_ref()
            .map(|loaded| crate::recipes::recipes_hash(&loaded.text));
        if hash != input.recipes {
            anyhow::bail!("{RECIPES_FILE} changed since this call was allowed. Call ship again");
        }
        let recipes = loaded.and_then(|loaded| loaded.recipes.ship);
        let pull_request = recipes.as_ref().map(|ship| ship.pr).unwrap_or_default();
        let before = recipes.map(|ship| ship.before).unwrap_or_default();
        match input.action {
            Action::Commit => {
                let unchecked = before.is_empty();
                let mut report = crate::shipping::commit(
                    self.checker.as_ref(),
                    &self.workspace,
                    CommitAsked {
                        title: input.title.unwrap_or_default(),
                        body: input.body.unwrap_or_default(),
                        branch: input.branch,
                        files: input.files,
                    },
                    before,
                )
                .await?;
                if unchecked && report.passed {
                    report.note = Some(format!(
                        "No checks ran: {RECIPES_FILE} has no `[ship] before`"
                    ));
                }
                Ok(report)
            }
            Action::Push => {
                let out = Outgoing::read(&self.workspace).await?;
                if input.seal.as_deref() != Some(&out.seal()) {
                    anyhow::bail!(
                        "The branch or its remote changed since this push was allowed. Call ship again"
                    );
                }
                let asked = self.titled(input.title, input.body).await?;
                let report =
                    crate::shipping::push(&self.gh, &self.workspace, asked, pull_request, &out)
                        .await?;
                self.ships.pushed(
                    &self.workspace,
                    Pushed {
                        report: report.clone(),
                        head: out.head,
                        commits: out.commits,
                        destination: out.destination,
                        before,
                    },
                );
                Ok(report)
            }
        }
    }

    /// The pull request's words, from the last commit where none were given.
    async fn titled(
        &self,
        title: Option<String>,
        body: Option<String>,
    ) -> anyhow::Result<PushAsked> {
        let given = |text: Option<String>| {
            text.map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
        };
        let last = |format: &'static str| {
            let workspace = self.workspace.clone();
            async move { git(&workspace, &["log", "-1", format]).await }
        };
        Ok(PushAsked {
            title: match given(title) {
                Some(title) => title.replace('\n', " "),
                None => last("--format=%s").await?,
            },
            body: match given(body) {
                Some(body) => body,
                None => last("--format=%b").await?,
            },
        })
    }
}

impl AiTool for ShipTool {
    const ID: &'static str = SHIP_TOOL;
    type Input = ShipInput;
    type Output = ShipOutput;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(
            SHIP_TOOL,
            "Ship this conversation's work, only when the person asks for it. First `commit`: it \
             runs `[ship] before` from .agenkitty/recipes.toml, makes a branch when the work is \
             on the base branch, and commits the files you name. When a check fails nothing is \
             committed: fix the code and call it again. Then `push`: the person is asked, the \
             branch goes to their own remote and a pull request opens. After that Snout reviews \
             the change and watches the pull request by itself, so end your turn. Use this \
             instead of git commit, git push and gh. It never merges and never force-pushes.",
        )
        .side_effecting()
    }

    fn call(
        &self,
        input: Self::Input,
        ctx: AiToolContext,
    ) -> BoxFuture<'_, AgenkitResult<Self::Output>> {
        Box::pin(async move {
            let shipped = async {
                let report = self.run(input).await?;
                anyhow::Ok(ShipOutput(serde_json::to_value(report)?))
            };
            tokio::select! {
                biased;
                () = ctx.cancelled() => Err(AgenkitError::Cancelled),
                output = shipped => output.map_err(|error| {
                    AgenkitError::validation(redact_text(&format!("{error:#}")))
                }),
            }
        })
    }
}
