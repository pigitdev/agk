//! `/goal`: what the session works toward until it holds. Snout checks it
//! with a model each time the agent is about to stop, and carries the turn
//! on with what is missing; each check shows in the transcript.
//!
//! A plan may carry the goal in place of the session (RFC-123). The
//! session is then free of it, `/goal` opens the plan, and `/goal clear`
//! stops the plan.

use serde_json::{Value, json};
use snout_core::stream::SESSION_GOAL_META;

use super::followups::PromptDraft;
use super::{App, PromptSource};
use crate::text::safe_text;

/// Words that clear the goal in place of setting one.
const CLEAR: [&str; 3] = ["clear", "off", "none"];

/// What `/goal ‹condition›` says while a plan carries the goal.
pub(crate) const GOAL_ON_A_PLAN: &str = "◎ The goal is on a plan · /goal clear stops it first";

impl App<'_> {
    /// `/goal` shows the goal, `/goal clear` clears it, and `/goal ‹condition›`
    /// sets it and starts on it.
    pub(super) async fn goal_command(&mut self, args: &str) -> anyhow::Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session first");
            return Ok(());
        };
        let goal = args.trim();
        let plan = client.goal_plan.clone();
        if goal.is_empty() {
            let shown = match (&client.goal, &plan) {
                (Some(goal), Some(_)) => format!("Goal: {} · on its plan", safe_text(goal)),
                (Some(goal), None) => format!("Goal: {}", safe_text(goal)),
                (None, _) => "No goal · /goal ‹condition› keeps working until it holds".to_owned(),
            };
            self.flash(shown);
            // The plan shows how the goal goes.
            if let Some(slug) = plan {
                let workspace = self.options.workspace.clone();
                self.plans.open_plan(&workspace, &slug);
            }
            return Ok(());
        }
        if CLEAR.contains(&goal.to_ascii_lowercase().as_str()) {
            // Snout stops the plan that carries it.
            let id = client.configure("goal", json!("")).await?;
            self.goal_request = Some(id);
            return Ok(());
        }
        if plan.is_some() {
            self.flash(GOAL_ON_A_PLAN);
            return Ok(());
        }
        let id = client.configure("goal", json!(goal)).await?;
        self.goal_request = Some(id);
        // Snout reads requests in order, so the turn starts with the goal set.
        let draft = PromptDraft {
            text: format!("Work until this holds: {goal}"),
            tray: std::mem::take(&mut self.tray),
        };
        if let Err((draft, error)) = self.send_prompt(draft, PromptSource::Composer).await {
            self.tray = draft.tray;
            self.report_send_error(error);
        }
        Ok(())
    }

    /// Snout's answer to setting or clearing the goal. True when `frame` was it.
    pub(super) fn goal_answered(&mut self, frame: &Value) -> bool {
        if self.goal_request.is_none() || frame["id"].as_u64() != self.goal_request {
            return false;
        }
        self.goal_request = None;
        if let Some(error) = frame["error"]["message"].as_str() {
            self.flash(format!("Goal not set: {}", safe_text(error)));
            return true;
        }
        let meta = &frame["result"]["_meta"];
        let goal = meta[SESSION_GOAL_META].as_str().map(str::to_owned);
        let plan = self
            .client
            .as_ref()
            .and_then(|client| client.goal_plan.clone());
        if goal.is_none() {
            match plan {
                // Clearing it stopped the plan that carried it.
                Some(slug) => {
                    let title = self.plan_title(&slug);
                    self.goal_line("cleared", &format!("◇ {title} stopped"));
                }
                None => self.flash("Goal cleared"),
            }
        }
        if let Some(client) = self.client.as_mut() {
            client.goal_plan = goal.as_ref().and_then(|_| crate::acp::goal_plan(meta));
            client.goal = goal;
        }
        self.apply_configuration(&frame["result"]);
        true
    }

    /// A goal check from Snout, as it happened, or the end of the plan that
    /// carried the goal.
    pub(super) fn goal_checked(&mut self, params: &Value) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        if params["sessionId"] != client.session.as_str() {
            return;
        }
        if let Some(slug) = params["plan"].as_str() {
            // The plan was done or stopped, and its goal left with it.
            if client.goal_plan.as_deref() != Some(slug) {
                return;
            }
            client.goal = None;
            client.goal_plan = None;
            let title = match params["title"].as_str() {
                Some(title) if !title.trim().is_empty() => safe_text(title),
                _ => self.plan_title(slug),
            };
            if params["verdict"] == "met" {
                self.goal_line("met", &format!("◇ {title}"));
            } else {
                self.goal_line("cleared", &format!("◇ {title} stopped"));
            }
            return;
        }
        // The goal went to a plan: the session plans now, and no check is
        // news.
        if params["verdict"] == "unchecked" && client.planning {
            return;
        }
        // A goal that holds is done with.
        if params["verdict"] == "met" {
            client.goal = None;
        }
        self.transcript.update(&crate::acp::goal_update(params));
    }

    /// The plan `slug` was deleted: the goal it carried left with it.
    pub(super) fn goal_plan_deleted(&mut self, slug: &str) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        if client.goal_plan.as_deref() != Some(slug) {
            return;
        }
        client.goal = None;
        client.goal_plan = None;
        let title = self.plan_title(slug);
        self.goal_line("cleared", &format!("◇ {title} deleted"));
    }

    /// The plan `slug` took the session's goal when it started.
    pub(super) fn goal_handed_to_plan(&mut self, slug: &str, result: &Value) {
        let Some(goal) = result["_meta"][SESSION_GOAL_META].as_str() else {
            return;
        };
        if let Some(client) = self.client.as_mut() {
            client.goal = Some(goal.to_owned());
            client.goal_plan = Some(slug.to_owned());
        }
    }

    fn goal_line(&mut self, verdict: &str, reason: &str) {
        self.transcript.update(&crate::acp::goal_update(
            &json!({"verdict": verdict, "reason": reason}),
        ));
    }

    /// A plan's title, or its name when the pane doesn't know it.
    fn plan_title(&self, slug: &str) -> String {
        self.plans
            .runs
            .get(slug)
            .map(|status| status.title.clone())
            .or_else(|| {
                self.plans
                    .entries
                    .iter()
                    .find(|entry| entry.slug == slug)
                    .map(|entry| entry.title.clone())
            })
            .filter(|title| !title.trim().is_empty())
            .map_or_else(|| slug.to_owned(), |title| safe_text(&title))
    }
}
