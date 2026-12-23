//! Plan drafts as the conversation sees them: news of a draft, a replayed
//! draft in a session that opens again, and asking Snout to run a failed draft
//! again or let it go.

use anyhow::Result;
use serde_json::Value;

use super::App;
use super::notice::Notice;
use super::plans::DraftNews;
use crate::bindings::Action;

impl App<'_> {
    /// Take in a draft's state from Snout.
    pub(super) fn plan_draft_status(&mut self, status: &Value) {
        if status["replayed"] == true {
            self.replay_plan_draft(status);
            return;
        }
        let session = self
            .client
            .as_ref()
            .map(|client| client.session.clone())
            .filter(|session| !session.is_empty());
        match self
            .plans
            .draft_status(&self.options.workspace, status, session.as_deref())
        {
            DraftNews::None => {}
            DraftNews::Drafted {
                title,
                tasks,
                groups,
                questions,
                ours,
            } => {
                if ours {
                    // The session on screen asked for it: its conversation
                    // notes the plan where the session's log has it.
                    self.transcript
                        .plan_drafted(&title, tasks, groups, questions);
                    if !self.plans.focused {
                        self.flash(Action::TogglePane.hint("shows the plan"));
                    }
                } else {
                    self.flash(format!("Plan drafted: {title}"));
                }
                self.attention();
            }
            DraftNews::Failed(message) => self.show_notice(Notice::error(&message)),
        }
    }

    /// A draft in the history of the session being opened: the `/plan` line
    /// where it was asked for, and the plan where it was drafted.
    fn replay_plan_draft(&mut self, status: &Value) {
        match status["state"].as_str() {
            Some("started") => {
                let prompt = status["prompt"].as_str().unwrap_or_default();
                self.transcript.submit(&format!("/plan {prompt}"));
            }
            Some("drafted") => {
                let result = &status["result"];
                let Some(slug) = result["slug"].as_str() else {
                    return;
                };
                let count = |name: &str| {
                    result[name]
                        .as_u64()
                        .and_then(|count| usize::try_from(count).ok())
                        .unwrap_or(0)
                };
                self.transcript.plan_drafted(
                    result["title"].as_str().unwrap_or(slug),
                    count("taskCount"),
                    count("groupCount"),
                    count("openQuestionCount"),
                );
            }
            _ => {}
        }
    }

    /// Ask Snout to run the failed draft `draft` again, or to let it go.
    pub(super) async fn plan_draft_action(&mut self, draft: &str, retry: bool) -> Result<()> {
        match self.client.as_mut() {
            Some(client) => {
                let id = client.plan_draft_action(draft, retry).await?;
                self.plans.draft_actions.push(id);
            }
            None if retry => self.flash("Open a session from /accounts to draft a plan"),
            None => {}
        }
        Ok(())
    }
}
