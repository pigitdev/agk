//! `/goal`: what the session works toward until it holds. agk checks it
//! with a model each time the agent is about to stop, and carries the turn
//! on with what is missing; each check shows in the transcript.

use agk_core::stream::SESSION_GOAL_META;
use serde_json::{Value, json};

use super::followups::PromptDraft;
use super::{App, PromptSource};
use crate::text::safe_text;

/// Words that clear the goal in place of setting one.
const CLEAR: [&str; 3] = ["clear", "off", "none"];

impl App<'_> {
    /// `/goal` shows the goal, `/goal clear` clears it, and `/goal ‹condition›`
    /// sets it and starts on it.
    pub(super) async fn goal_command(&mut self, args: &str) -> anyhow::Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session first");
            return Ok(());
        };
        let goal = args.trim();
        if goal.is_empty() {
            let shown = match &client.goal {
                Some(goal) => format!("Goal: {}", safe_text(goal)),
                None => "No goal · /goal ‹condition› keeps working until it holds".to_owned(),
            };
            self.flash(shown);
            return Ok(());
        }
        if CLEAR.contains(&goal.to_ascii_lowercase().as_str()) {
            let id = client.configure("goal", json!("")).await?;
            self.goal_request = Some(id);
            return Ok(());
        }
        let id = client.configure("goal", json!(goal)).await?;
        self.goal_request = Some(id);
        // agk reads requests in order, so the turn starts with the goal set.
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

    /// agk's answer to setting or clearing the goal. True when `frame` was it.
    pub(super) fn goal_answered(&mut self, frame: &Value) -> bool {
        if self.goal_request.is_none() || frame["id"].as_u64() != self.goal_request {
            return false;
        }
        self.goal_request = None;
        if let Some(error) = frame["error"]["message"].as_str() {
            self.flash(format!("Goal not set: {}", safe_text(error)));
            return true;
        }
        let goal = frame["result"]["_meta"][SESSION_GOAL_META]
            .as_str()
            .map(str::to_owned);
        if goal.is_none() {
            self.flash("Goal cleared");
        }
        if let Some(client) = self.client.as_mut() {
            client.goal = goal;
        }
        self.apply_configuration(&frame["result"]);
        true
    }

    /// A goal check from agk, as it happened.
    pub(super) fn goal_checked(&mut self, params: &Value) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        if params["sessionId"] != client.session.as_str() {
            return;
        }
        // A goal that holds is done with.
        if params["verdict"] == "met" {
            client.goal = None;
        }
        self.transcript.update(&crate::acp::goal_update(params));
    }
}
