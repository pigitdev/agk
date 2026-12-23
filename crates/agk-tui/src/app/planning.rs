//! Planning in the session (RFC-123, board 21). `/plan ‹words›` puts the
//! session into planning: the agent reads, changes nothing, and drafts the
//! plan as a card that every message revises. `/start` kicks off its goal,
//! here for one task or on the plan for more, and `/plan off` keeps the
//! draft in the plan list.

use agenkitty_core::plan::{PLAN_PLANNING_REQUEST, PLAN_START_REQUEST};
use anyhow::Result;
use serde_json::{Value, json};

use super::followups::PromptDraft;
use super::notice::Notice;
use super::{App, PromptSource};
use crate::text::safe_text;

/// What a planning request asked Snout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlanningAsk {
    On,
    /// On, with a draft from the list.
    Revise,
    Off,
    Start,
}

impl App<'_> {
    /// `/plan ‹words›`: plan in the session, starting with `words`.
    pub(super) async fn plan_words(&mut self, words: &str) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session from /accounts to plan");
            return Ok(());
        };
        if !client.planning {
            let id = client
                .plan_run(PLAN_PLANNING_REQUEST, json!({"on": true}))
                .await?;
            client.planning = true;
            self.planning_request = Some((id, PlanningAsk::On));
        }
        // Snout reads requests in order, so the turn plans.
        let draft = PromptDraft {
            text: words.to_owned(),
            tray: std::mem::take(&mut self.tray),
        };
        if let Err((draft, error)) = self.send_prompt(draft, PromptSource::Composer).await {
            self.tray = draft.tray;
            self.report_send_error(error);
        }
        Ok(())
    }

    /// `r` on a draft: plan on with it here, whichever session drafted it.
    pub(super) async fn revise_draft(&mut self, slug: &str) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session from /accounts to plan");
            return Ok(());
        };
        let id = client
            .plan_run(PLAN_PLANNING_REQUEST, json!({"on": true, "draft": slug}))
            .await?;
        self.planning_request = Some((id, PlanningAsk::Revise));
        Ok(())
    }

    /// `/plan off`: leave planning. The draft waits in the plan list.
    pub(super) async fn leave_planning(&mut self) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            return Ok(());
        };
        if !client.planning {
            self.flash("Not planning · /plan ‹words› plans in this session");
            return Ok(());
        }
        let id = client
            .plan_run(PLAN_PLANNING_REQUEST, json!({"on": false}))
            .await?;
        self.planning_request = Some((id, PlanningAsk::Off));
        Ok(())
    }

    /// `/start`, or ▸ Start on the card: kick off the draft's goal.
    pub(super) async fn start_planned(&mut self) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session from /accounts to start a plan");
            return Ok(());
        };
        let id = client.plan_run(PLAN_START_REQUEST, json!({})).await?;
        self.planning_request = Some((id, PlanningAsk::Start));
        Ok(())
    }

    /// Snout's answer to a planning request. True when `frame` was it.
    pub(super) fn planning_answered(&mut self, frame: &Value) -> bool {
        let Some((request, ask)) = self.planning_request else {
            return false;
        };
        if frame["id"].as_u64() != Some(request) {
            return false;
        }
        self.planning_request = None;
        if let Some(error) = frame["error"]["message"].as_str() {
            if ask == PlanningAsk::On
                && let Some(client) = self.client.as_mut()
            {
                client.planning = false;
            }
            self.show_notice(Notice::error(&safe_text(error)));
            return true;
        }
        let result = &frame["result"];
        if let Some(client) = self.client.as_mut() {
            client.planning = result["planning"]
                .as_bool()
                .unwrap_or(matches!(ask, PlanningAsk::On | PlanningAsk::Revise));
            if ask == PlanningAsk::Start {
                client.planning = false;
            }
        }
        self.apply_configuration(result);
        match ask {
            PlanningAsk::On => {}
            PlanningAsk::Revise => self.flash("Planning again · say what to change"),
            PlanningAsk::Off => match result["draft"].as_str() {
                Some(_) => self.flash("Left planning · the draft waits in /plan"),
                None => self.flash("Left planning"),
            },
            PlanningAsk::Start => self.planned_started(result),
        }
        true
    }

    /// A goal the session handed to a plan: its draft fit the `[plan]`
    /// defaults, so the plan started without Start.
    pub(super) fn started_on_its_own(&mut self, params: &Value) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        if params["sessionId"] != client.session.as_str() {
            return;
        }
        client.planning = false;
        self.apply_configuration(params);
        self.planned_started(params);
    }

    /// The draft started: here, with its task's brief as the turn, or on a
    /// plan that carries the goal.
    fn planned_started(&mut self, result: &Value) {
        let Some(slug) = result["slug"].as_str() else {
            return;
        };
        self.transcript.plan_started(slug);
        self.goal_handed_to_plan(slug, result);
        if result["mode"] == "here" {
            if let Some(client) = self.client.as_mut() {
                client.goal_plan = None;
            }
            self.transcript.update(&crate::acp::goal_update(&json!({
                "verdict": "set",
                "reason": "here · one task, so the session works it",
            })));
            let goal = result["goal"].as_str().unwrap_or_default();
            let brief = result["brief"].as_str().unwrap_or_default();
            // The brief goes next, as the session's turn.
            self.followups.queued.push_front(PromptDraft::text(format!(
                "Work until this holds: {goal}\n\n{brief}"
            )));
            return;
        }
        let tasks = result["tasks"].as_u64().unwrap_or_default();
        let groups = result["groups"].as_u64().unwrap_or_default();
        let reason = format!(
            "on the plan · {tasks} {} in {groups} {}",
            if tasks == 1 { "task" } else { "tasks" },
            if groups == 1 { "group" } else { "groups" },
        );
        self.transcript.update(&crate::acp::goal_update(&json!({
            "verdict": "set",
            "reason": reason,
        })));
        let workspace = self.options.workspace.clone();
        self.plans.refresh(&workspace);
    }
}
