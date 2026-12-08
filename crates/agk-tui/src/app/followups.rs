use std::collections::VecDeque;

use anyhow::Result;
use serde_json::Value;

use super::{
    App, BuiltIn, Notice, Panel, PromptSource,
    attachments::{FileMention, Image},
};

const MAX_FOLLOW_UPS: usize = 32;

#[derive(Clone)]
pub(super) struct PromptDraft {
    pub text: String,
    pub images: Vec<Image>,
    pub files: Vec<FileMention>,
}

impl PromptDraft {
    pub fn text(text: String) -> Self {
        Self {
            text,
            images: Vec::new(),
            files: Vec::new(),
        }
    }
}

pub(super) struct PendingSteer {
    pub request: u64,
    pub id: Option<u64>,
    pub text: String,
}

#[derive(Default)]
pub(super) struct FollowUps {
    pub thread: String,
    pub queued: VecDeque<PromptDraft>,
    pub steering: Vec<PendingSteer>,
    pub paused: bool,
}

impl FollowUps {
    pub fn has_room(&self) -> bool {
        self.queued.len() + self.steering.len() < MAX_FOLLOW_UPS
    }

    pub fn finish_turn(&mut self, completed: bool) {
        for steer in self.steering.drain(..).rev() {
            self.queued.push_front(PromptDraft::text(steer.text));
        }
        if self.queued.is_empty() {
            self.paused = false;
        } else if !completed {
            self.paused = true;
        }
    }
}

impl App<'_> {
    pub(super) fn switch_follow_ups(&mut self, session: &str) {
        if session == self.followups.thread {
            return;
        }
        let next = self
            .parked_followups
            .remove(session)
            .unwrap_or_else(|| FollowUps {
                thread: session.to_owned(),
                ..FollowUps::default()
            });
        let previous = std::mem::replace(&mut self.followups, next);
        if !previous.queued.is_empty() {
            self.parked_followups
                .insert(previous.thread.clone(), previous);
        }
    }

    pub(super) fn follow_up_ready(&self) -> bool {
        self.request.is_none()
            && self.client.is_some()
            && self.permissions.is_empty()
            && matches!(self.panel, Panel::Compose)
            && !self.followups.paused
            && !self.followups.queued.is_empty()
    }

    pub(super) fn enqueue_draft(&mut self) {
        if self.composer.text().trim().is_empty() && !self.has_attachments() {
            return;
        }
        if !self.followups.has_room() {
            self.flash("Follow-up queue is full · /queue Manage");
            return;
        }
        let text = self.composer.take_text();
        let (images, files) = if BuiltIn::parse(&text).is_some() {
            (Vec::new(), Vec::new())
        } else {
            (
                std::mem::take(&mut self.images),
                std::mem::take(&mut self.files),
            )
        };
        self.followups.queued.push_back(PromptDraft {
            text,
            images,
            files,
        });
        self.slash_selected = 0;
        self.slash_hidden = false;
        self.status.clear();
    }

    pub(super) async fn send_next_follow_up(&mut self) -> Result<bool> {
        let Some(draft) = self.followups.queued.pop_front() else {
            return Ok(false);
        };
        if let Some((command, args)) = BuiltIn::parse(&draft.text) {
            return self.run_command(command, args).await;
        }
        if let Err((draft, error)) = self.send_prompt(draft, PromptSource::Queue).await {
            self.followups.queued.push_front(draft);
            self.followups.paused = true;
            self.show_notice(Notice::error(&error.to_string()));
        }
        Ok(false)
    }

    pub(super) fn edit_queued_prompt(&mut self, index: usize) {
        if !self.composer.text().is_empty() || self.has_attachments() {
            self.flash("Finish the current draft before editing a queued follow-up");
            return;
        }
        if let Some(draft) = self.followups.queued.remove(index) {
            self.followups.paused |= !self.followups.queued.is_empty();
            self.composer.replace(&draft.text);
            self.images = draft.images;
            self.files = draft.files;
            self.slash_selected = 0;
            self.slash_hidden = false;
            self.panel = Panel::Compose;
            self.status.clear();
        }
    }

    pub(super) async fn steer_turn(&mut self, text: String) {
        let sent = async {
            anyhow::ensure!(
                !self.has_attachments(),
                "Use Tab to queue a follow-up with attachments"
            );
            anyhow::ensure!(
                self.followups.has_room(),
                "Follow-up queue is full · /queue Manage"
            );
            let client = self
                .client
                .as_mut()
                .filter(|client| client.supports_steering)
                .ok_or_else(|| anyhow::anyhow!("Steering is unavailable · Tab Queue"))?;
            client.steer(&text).await
        }
        .await;
        match sent {
            Ok(request) => {
                self.followups.steering.push(PendingSteer {
                    request,
                    id: None,
                    text,
                });
                self.status.clear();
            }
            Err(error) => {
                self.composer.replace(&text);
                self.show_notice(Notice::error(&error.to_string()));
            }
        }
    }

    pub(super) fn receive_steer_response(&mut self, frame: &Value) -> bool {
        let Some(request) = frame["id"].as_u64() else {
            return false;
        };
        let Some(steer) = self
            .followups
            .steering
            .iter_mut()
            .find(|steer| steer.request == request)
        else {
            return false;
        };
        steer.id = frame["result"]["steerId"].as_u64();
        if steer.id.is_none() {
            self.flash("Steer will be queued when the turn ends");
        }
        true
    }

    pub(super) fn confirm_steer(&mut self, params: &Value) {
        if params["sessionId"].as_str() != Some(&self.followups.thread) {
            return;
        }
        let (Some(id), Some(text)) = (params["steerId"].as_u64(), params["text"].as_str()) else {
            return;
        };
        if let Some(index) = self
            .followups
            .steering
            .iter()
            .position(|steer| steer.id == Some(id))
        {
            let delivered = self.followups.steering.remove(index);
            self.remember_prompt(&delivered.text);
            self.transcript.submit(text);
            self.summary.clear();
            self.status.clear();
        }
    }
}
