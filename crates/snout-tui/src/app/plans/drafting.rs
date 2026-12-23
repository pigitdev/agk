//! Drafting tabs: one for each plan draft Snout runs in the background, until
//! the plan is written or the draft is let go of.
//!
//! `/plan` now plans in the session (RFC-123); a background draft comes from
//! another host or an earlier Snout. Snout runs it apart from the session that
//! asked for it, so it carries on across interrupts, session switches and
//! restarts, and its tab is keyed by the draft Snout names.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::state::{PaneTab, PlanPane, PlanViewTab};
use super::store::load_plan;

/// What the conversation hears of a draft's news.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DraftNews {
    None,
    Drafted {
        title: String,
        tasks: usize,
        groups: usize,
        questions: usize,
        /// The draft belongs to the session on screen.
        ours: bool,
    },
    Failed(String),
}

impl PlanPane {
    /// Whether a draft shown here is still running.
    pub(crate) fn is_drafting(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| matches!(tab, PaneTab::Drafting { error: None, .. }))
    }

    fn drafting_tab(&self, wanted: &str) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| matches!(tab, PaneTab::Drafting { draft, .. } if draft == wanted))
    }

    fn push_tab(&mut self, tab: PaneTab) {
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.open = true;
    }

    /// Take in a draft's state from Snout. A draft of the session on screen
    /// gets a tab when it has none, such as one that carried on after a
    /// restart; another session's draft is only followed if it has a tab.
    pub(crate) fn draft_status(
        &mut self,
        workspace: &Path,
        status: &Value,
        session: Option<&str>,
    ) -> DraftNews {
        let Some(draft) = status["draftId"].as_str() else {
            return DraftNews::None;
        };
        let ours = session.is_some() && status["sessionId"].as_str() == session;
        let index = self.drafting_tab(draft);
        let new_tab = |error: Option<String>| PaneTab::Drafting {
            prompt: status["prompt"].as_str().unwrap_or_default().to_owned(),
            started_at: started_at(status["startedAtMs"].as_u64()),
            error,
            draft: draft.to_owned(),
        };
        match status["state"].as_str() {
            Some("drafting") => {
                match index {
                    Some(index) => {
                        if let PaneTab::Drafting {
                            error, started_at, ..
                        } = &mut self.tabs[index]
                            && error.take().is_some()
                        {
                            // Running again: its time starts over.
                            *started_at = Instant::now();
                        }
                    }
                    None if ours => self.push_tab(new_tab(None)),
                    None => {}
                }
                DraftNews::None
            }
            Some("failed") => {
                let message = status["error"]
                    .as_str()
                    .unwrap_or("Plan drafting failed")
                    .to_owned();
                match index {
                    Some(index) => {
                        if let PaneTab::Drafting { error, .. } = &mut self.tabs[index] {
                            *error = Some(message.clone());
                        }
                    }
                    None if ours => self.push_tab(new_tab(Some(message.clone()))),
                    None => return DraftNews::None,
                }
                DraftNews::Failed(message)
            }
            Some("drafted") => {
                let result = &status["result"];
                let Some(slug) = result["slug"].as_str() else {
                    return DraftNews::None;
                };
                if index.is_some() || ours {
                    self.show_drafted(workspace, index, slug);
                } else {
                    self.refresh(workspace);
                }
                let count = |name: &str| {
                    result[name]
                        .as_u64()
                        .and_then(|count| usize::try_from(count).ok())
                        .unwrap_or(0)
                };
                DraftNews::Drafted {
                    title: result["title"].as_str().unwrap_or(slug).to_owned(),
                    tasks: count("taskCount"),
                    groups: count("groupCount"),
                    questions: count("openQuestionCount"),
                    ours,
                }
            }
            _ => DraftNews::None,
        }
    }

    /// Show the drafted plan in Doc view, in place of its drafting tab when
    /// it has one. Focus doesn't move: keys meant for the conversation must
    /// not land on the plan, where a digit answers a question.
    fn show_drafted(&mut self, workspace: &Path, index: Option<usize>, slug: &str) {
        self.refresh(workspace);
        let Some(entry) = load_plan(workspace, slug) else {
            return;
        };
        let tab = PaneTab::Plan {
            notes: super::progress::NoteCursor::default(),
            slug: entry.slug.clone(),
            view: PlanViewTab::Doc,
            scroll: 0,
            entry: Box::new(entry),
        };
        let open = index.or_else(|| {
            self.tabs
                .iter()
                .position(|existing| matches!(existing, PaneTab::Plan { slug: s, .. } if s == slug))
        });
        match open {
            Some(index) => {
                self.tabs[index] = tab;
                self.active_tab = index;
                self.open = true;
            }
            None => self.push_tab(tab),
        }
    }

    /// Snout went away: no draft here will be heard from again on this
    /// connection. A saved draft carries on when its session opens again.
    pub(crate) fn connection_lost(&mut self, message: &str) {
        for tab in &mut self.tabs {
            if let PaneTab::Drafting {
                error: error @ None,
                ..
            } = tab
            {
                *error = Some(message.to_owned());
            }
        }
    }
}

/// When a draft started, from Snout's clock, as this process counts time.
fn started_at(started_ms: Option<u64>) -> Instant {
    let now = Instant::now();
    let Some(started_ms) = started_ms else {
        return now;
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        });
    now.checked_sub(Duration::from_millis(now_ms.saturating_sub(started_ms)))
        .unwrap_or(now)
}
