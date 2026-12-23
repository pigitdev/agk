//! `plan.write`: the one change a planning session can make (RFC-123). It
//! writes the session's plan draft, after Snout checks that the plan reads and
//! its script runs as written. It is offered only on planning turns.

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use snout::server::{AiTool, AiToolContext, BoxFuture};
use snout_agent::plan::PLAN_WRITE_TOOL;
use snout_core::{AgenkitError, AgenkitResult, ToolDescriptor};

use crate::tools::session::redact_text;

#[derive(Clone)]
pub struct PlanWriteTool {
    workspace: PathBuf,
}

impl PlanWriteTool {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
        }
    }

    async fn run(&self, input: PlanWriteInput, session: String) -> AgenkitResult<PlanWriteOutput> {
        let plan = crate::plan::check_draft(&input.plan, &input.script)
            .await
            .map_err(|error| AgenkitError::validation(redact_text(&format!("{error:#}"))))?;
        let workspace = self.workspace.clone();
        let written = tokio::task::spawn_blocking(move || {
            crate::plan::write_draft(&workspace, &session, plan, &input.script)
        })
        .await
        .map_err(|_| AgenkitError::internal("The plan couldn't be written"))?
        .map_err(|error| AgenkitError::validation(redact_text(&format!("{error:#}"))))?;
        Ok(PlanWriteOutput {
            slug: written.slug,
            title: written.title,
            tasks: written.tasks,
            groups: written.groups,
            questions: written.questions,
            revised: written.revised,
        })
    }
}

impl AiTool for PlanWriteTool {
    const ID: &'static str = PLAN_WRITE_TOOL;
    type Input = PlanWriteInput;
    type Output = PlanWriteOutput;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(
            PLAN_WRITE_TOOL,
            "Write the plan draft: the whole plan document and the whole script. Each call \
             replaces the session's draft. Snout checks both first and says what is wrong. \
             Nothing runs until the person starts the plan.",
        )
        .side_effecting()
    }

    fn call(
        &self,
        input: Self::Input,
        ctx: AiToolContext,
    ) -> BoxFuture<'_, AgenkitResult<Self::Output>> {
        let session = ctx.thread_id().map(|id| id.as_str().to_owned());
        Box::pin(async move {
            let session =
                session.ok_or_else(|| AgenkitError::validation("plan.write needs a session"))?;
            self.run(input, session).await
        })
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct PlanWriteInput {
    /// The whole plan document: front matter, title, goal, tasks, and any
    /// open questions and decisions.
    pub plan: String,
    /// The whole script that runs the plan's groups, tasks and checks.
    pub script: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PlanWriteOutput {
    pub slug: String,
    pub title: String,
    pub tasks: usize,
    pub groups: usize,
    pub questions: usize,
    /// It replaced the session's draft rather than starting one.
    pub revised: bool,
}
