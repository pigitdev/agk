//! Plan runs as the conversation sees them: starting, pausing, stopping
//! and answering a run, deleting a plan, and what a run's news means here.

use anyhow::Result;
use serde_json::{Value, json};

use agenkitty_core::plan::{
    PLAN_DELETE_REQUEST, PLAN_RUN_ADD_TASK_REQUEST, PLAN_RUN_ANSWER_REQUEST,
    PLAN_RUN_PAUSE_REQUEST, PLAN_RUN_REQUEST, PLAN_RUN_SEND_BACK_REQUEST, PLAN_RUN_STOP_REQUEST,
    PLAN_RUN_TRANSCRIPT_REQUEST, PLAN_TRUST_REQUEST, PlanRunStatus,
};

use super::App;
use super::notice::Notice;
use super::plans::{AddLine, RunNews, Trust};
use crate::bindings::Action;

impl App<'_> {
    /// Take in a run's state from Snout.
    pub(super) fn plan_run_status(&mut self, params: &Value) {
        let Ok(status) = serde_json::from_value::<PlanRunStatus>(params.clone()) else {
            return;
        };
        self.plans.agent_run_changed(&status.slug);
        let slug = status.slug.clone();
        match self.plans.run_status(&self.options.workspace, status) {
            RunNews::None => {}
            RunNews::NeedsYou { title, asks } => {
                let hint = if self.plans.focused {
                    "its tab in the pane answers it".to_owned()
                } else {
                    Action::TogglePane.hint("to answer")
                };
                // The plan carrying the session's goal waits: the goal does.
                if self
                    .client
                    .as_ref()
                    .and_then(|client| client.goal_plan.as_deref())
                    == Some(slug.as_str())
                {
                    self.transcript.update(&crate::acp::goal_update(&json!({
                        "verdict": "needs_you",
                        "reason": format!("◇ {title} · {asks} · {hint}"),
                    })));
                } else {
                    self.transcript.plan_needs_you(&title, &asks, &hint);
                }
                self.attention();
            }
            RunNews::Done(title) => {
                self.flash(format!("Plan done: {title}"));
                self.attention();
            }
            RunNews::Failed { title, error } => {
                self.show_notice(Notice::error(&format!("{title} couldn't go on: {error}")));
            }
        }
    }

    /// Ask Snout to start or carry on the plan `slug`, pause it, or answer
    /// one of its cards.
    pub(super) async fn plan_run_request(
        &mut self,
        method: &str,
        slug: &str,
        extra: Value,
    ) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session from /accounts to run a plan");
            return Ok(());
        };
        let mut params = json!({"slug": slug});
        if let (Some(params), Value::Object(extra)) = (params.as_object_mut(), extra) {
            params.extend(extra);
        }
        let id = client.plan_run(method, params).await?;
        self.plans.run_requests.push((id, slug.to_owned()));
        Ok(())
    }

    /// Start a plan from elsewhere that the person held `s` to trust.
    pub(super) async fn start_trusted_plan_run(&mut self, slug: &str) -> Result<()> {
        self.plan_run_request(PLAN_RUN_REQUEST, slug, json!({"trust": true}))
            .await?;
        self.plans.set_trust(slug, Trust::Trusted);
        Ok(())
    }

    /// What the pane needs from Snout now: the open agent's thread once its
    /// run has changed, and whether the open plan runs as it stands.
    pub(super) async fn plan_upkeep(&mut self) {
        self.reload_agent().await;
        let Some(slug) = self.plans.trust_to_ask() else {
            return;
        };
        let Some(client) = self.client.as_mut() else {
            return;
        };
        if let Ok(id) = client
            .plan_run(PLAN_TRUST_REQUEST, json!({"slug": slug}))
            .await
        {
            self.plans.trust_requested(slug, id);
        }
    }

    /// Ask Snout for the thread of one of the run's agents, for the pane.
    pub(super) async fn load_agent_transcript(&mut self, slug: &str, thread: &str) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session from /accounts to read an agent");
            return Ok(());
        };
        let id = client
            .plan_run(
                PLAN_RUN_TRANSCRIPT_REQUEST,
                json!({"slug": slug, "thread": thread}),
            )
            .await?;
        self.plans.agent_requested(id);
        Ok(())
    }

    /// Read the open agent's thread again once its run has changed.
    pub(super) async fn reload_agent(&mut self) {
        let Some((slug, thread)) = self.plans.agent_to_reload() else {
            return;
        };
        if let Err(error) = self.load_agent_transcript(&slug, &thread).await {
            self.flash(format!("Couldn't read the agent: {error}"));
        }
    }

    pub(super) async fn start_plan_run(&mut self, slug: &str) -> Result<()> {
        self.plan_run_request(PLAN_RUN_REQUEST, slug, Value::Null)
            .await
    }

    pub(super) async fn pause_plan_run(&mut self, slug: &str) -> Result<()> {
        self.plan_run_request(PLAN_RUN_PAUSE_REQUEST, slug, Value::Null)
            .await
    }

    pub(super) async fn plan_task_waits(&mut self, slug: &str, task: u32) -> Result<()> {
        self.plan_run_request(PLAN_RUN_SEND_BACK_REQUEST, slug, json!({"task": task}))
            .await
    }

    /// Have the coordinator draft a task from the words on `line`, which
    /// come back to the pane if Snout can't take them.
    pub(super) async fn add_plan_task(&mut self, line: AddLine) -> Result<()> {
        let mut extra = json!({"words": line.words});
        if let Some(draft) = &line.changes {
            extra["changes"] = json!(draft);
        }
        let asked = self.plans.run_requests.len();
        self.plan_run_request(PLAN_RUN_ADD_TASK_REQUEST, &line.slug, extra)
            .await?;
        match self.plans.run_requests.get(asked) {
            Some((id, _)) => self.plans.add_sent = Some((*id, line)),
            None => self.plans.add = Some(line),
        }
        Ok(())
    }

    pub(super) async fn stop_plan_run(&mut self, slug: &str) -> Result<()> {
        self.plan_run_request(PLAN_RUN_STOP_REQUEST, slug, Value::Null)
            .await
    }

    /// Ask Snout to delete the plan `slug`.
    pub(super) async fn delete_plan(&mut self, slug: &str) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session from /accounts to delete a plan");
            return Ok(());
        };
        let id = client
            .plan_run(PLAN_DELETE_REQUEST, json!({"slug": slug}))
            .await?;
        self.plans.delete_requests.push((id, slug.to_owned()));
        Ok(())
    }

    /// Snout's answer to deleting the plan `slug`.
    pub(super) fn plan_deleted(&mut self, slug: &str, frame: &Value) {
        if let Some(error) = frame["error"]["message"].as_str() {
            self.show_notice(Notice::error(error));
            return;
        }
        self.plans.deleted(&self.options.workspace, slug);
        self.goal_plan_deleted(slug);
        let kept: Vec<&str> = frame["result"]["kept"]
            .as_array()
            .map(|kept| kept.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if kept.is_empty() {
            self.flash(format!("Deleted {slug}"));
        } else {
            self.flash(format!(
                "Deleted {slug} · kept {} with its work",
                kept.join(", ")
            ));
        }
    }

    pub(super) async fn answer_plan_card(
        &mut self,
        slug: &str,
        card: u64,
        choice: usize,
    ) -> Result<()> {
        self.plan_run_request(
            PLAN_RUN_ANSWER_REQUEST,
            slug,
            json!({"card": card, "choice": choice}),
        )
        .await
    }
}
