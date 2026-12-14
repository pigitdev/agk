//! `goal.plan`: the session's goal needs more than one agent, so it becomes
//! a plan (RFC-123 flow 2). The session's work goes with it: the plan
//! branches from `HEAD` when the agent committed its work, or from a
//! snapshot of the working tree when it didn't, and the working tree stays
//! as it is. The session then drafts the plan in planning. It is offered
//! only while the session holds a goal of its own.

use std::path::PathBuf;
use std::sync::Arc;

use agenkitty_core::plan::GOAL_PLAN_TOOL;
use agenkitty_core::sessions::GoalHandOff;
use agk::server::{AiTool, AiToolContext, BoxFuture};
use agk_core::{AgenkitError, AgenkitResult, ToolDescriptor};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::sessions::LOCAL_PRINCIPAL;
use crate::tools::session::{SessionRuntime, redact_text};

#[derive(Clone)]
pub struct GoalPlanTool {
    workspace: PathBuf,
    sessions: Arc<SessionRuntime>,
}

impl GoalPlanTool {
    pub fn new(workspace: impl Into<PathBuf>, sessions: Arc<SessionRuntime>) -> Self {
        Self {
            workspace: workspace.into(),
            sessions,
        }
    }

    async fn run(&self, input: GoalPlanInput, session: String) -> AgenkitResult<GoalPlanOutput> {
        let reason = input
            .reason
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if reason.is_empty() {
            return Err(AgenkitError::validation(
                "Say in a line why the goal needs a plan",
            ));
        }
        let store = self.sessions.store();
        let (identity, config) = store
            .configured_identity(&session)
            .await?
            .filter(|(identity, _)| {
                identity.deleted_at_ms.is_none()
                    && identity.principal_key.as_deref() == Some(LOCAL_PRINCIPAL)
            })
            .ok_or_else(|| AgenkitError::validation("goal.plan needs a session"))?;
        let Some(mut config) = config else {
            return Err(AgenkitError::validation("The session holds no goal"));
        };
        let Some(goal) = config.goal.clone() else {
            return Err(AgenkitError::validation("The session holds no goal"));
        };
        if let Some(plan) = &config.goal_owner {
            return Err(AgenkitError::validation(format!(
                "The goal is on the plan {plan} already"
            )));
        }
        if config.planning {
            return Err(AgenkitError::validation(
                "The session is planning already: write the draft with plan.write",
            ));
        }
        let (base, snapshot) = crate::plan::run::work_base(&self.workspace)
            .await
            .map_err(|error| AgenkitError::validation(redact_text(&format!("{error:#}"))))?;
        config.planning = true;
        config.goal_hand_off = Some(GoalHandOff {
            reason: reason.clone(),
            base: base.clone(),
        });
        store.upsert_configured_identity(identity, config).await?;
        Ok(GoalPlanOutput {
            reason: redact_text(&reason),
            goal: redact_text(&goal),
            base,
            snapshot,
            next: "Planning is on. End this turn now with a line for the person; \
                   the plan is drafted next."
                .to_owned(),
        })
    }
}

impl AiTool for GoalPlanTool {
    const ID: &'static str = GOAL_PLAN_TOOL;
    type Input = GoalPlanInput;
    type Output = GoalPlanOutput;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor::new(
            GOAL_PLAN_TOOL,
            "Hand the session's goal to a plan, when it needs more than one agent: for \
             example when the work reaches several parts that can be built at once. Commit \
             the work you did for the goal first, with git, so the plan starts from it; \
             without a commit, the plan starts from a snapshot of the working tree. Then \
             end your turn: the session drafts the plan next.",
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
                session.ok_or_else(|| AgenkitError::validation("goal.plan needs a session"))?;
            self.run(input, session).await
        })
    }
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
pub struct GoalPlanInput {
    /// Why the goal needs a plan, in one line for the person.
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct GoalPlanOutput {
    pub reason: String,
    pub goal: String,
    /// The commit the plan branches from.
    pub base: String,
    /// The plan branches from a snapshot of uncommitted work.
    pub snapshot: bool,
    /// What the agent does now.
    pub next: String,
}
