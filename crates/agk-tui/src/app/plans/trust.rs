//! Plans from elsewhere, such as one that came with a fetched branch. Snout
//! says which plans it trusts to run as they stand. One it doesn't opens
//! with Start off, and starts once the person has read it and held `s` for
//! a second. Snout refuses it otherwise, whatever the client.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::state::{PaneTab, PlanKeyAction, PlanPane};

/// How long `s` is held to start a plan from elsewhere.
pub(super) const HOLD: Duration = Duration::from_secs(1);

/// Whether a plan runs as it stands, as Snout last said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trust {
    Trusted,
    FromElsewhere,
}

/// `s` held on a plan from elsewhere. Without key releases from the
/// terminal, a hold is presses that each come within a hold of the last.
#[derive(Clone, Debug)]
pub(crate) struct Hold {
    slug: String,
    since: Instant,
    last: Instant,
}

impl PlanPane {
    /// Whether the plan `slug` came from elsewhere, as far as Snout has said.
    pub(crate) fn came_from_elsewhere(&self, slug: &str) -> bool {
        self.trust.get(slug) == Some(&Trust::FromElsewhere)
    }

    /// `s` on a plan from elsewhere: a start once it has been held long
    /// enough, and otherwise what to keep doing.
    pub(super) fn hold_to_start(&mut self, slug: &str, now: Instant) -> PlanKeyAction {
        let held = self
            .hold
            .as_ref()
            .filter(|hold| hold.slug == slug && now.duration_since(hold.last) < HOLD)
            .map(|hold| hold.since);
        match held {
            Some(since) if now.duration_since(since) >= HOLD => {
                self.hold = None;
                PlanKeyAction::StartTrusted(slug.to_owned())
            }
            Some(since) => {
                self.hold = Some(Hold {
                    slug: slug.to_owned(),
                    since,
                    last: now,
                });
                PlanKeyAction::Flash("Keep holding s".to_owned())
            }
            None => {
                self.hold = Some(Hold {
                    slug: slug.to_owned(),
                    since: now,
                    last: now,
                });
                PlanKeyAction::Flash(
                    "This plan came from elsewhere · read it, then hold s to start it".to_owned(),
                )
            }
        }
    }

    /// The open plan whose trust Snout hasn't been asked about since its
    /// files were last read.
    pub(crate) fn trust_to_ask(&self) -> Option<String> {
        match self.active()? {
            PaneTab::Plan { slug, .. } if !self.trust_asked.contains_key(slug) => {
                Some(slug.clone())
            }
            _ => None,
        }
    }

    pub(crate) fn trust_requested(&mut self, slug: String, id: u64) {
        self.trust_asked.insert(slug, Some(id));
    }

    /// Snout's answer about a plan's trust. True when `frame` was it.
    pub(crate) fn trust_answered(&mut self, frame: &Value) -> bool {
        let Some(id) = frame["id"].as_u64() else {
            return false;
        };
        let Some(slug) = self
            .trust_asked
            .iter()
            .find_map(|(slug, asked)| (*asked == Some(id)).then(|| slug.clone()))
        else {
            return false;
        };
        self.trust_asked.insert(slug.clone(), None);
        match frame["result"]["trusted"].as_bool() {
            Some(true) => {
                self.trust.insert(slug, Trust::Trusted);
            }
            Some(false) => {
                self.trust.insert(slug, Trust::FromElsewhere);
            }
            None => {}
        }
        true
    }

    /// Started once the person said they trust it.
    pub(crate) fn set_trust(&mut self, slug: &str, trust: Trust) {
        self.trust.insert(slug.to_owned(), trust);
    }

    /// Snout refused to start `slug` for coming from elsewhere: its tab goes
    /// back to the plan, to be read.
    pub(crate) fn refused_from_elsewhere(&mut self, slug: &str) {
        self.set_trust(slug, Trust::FromElsewhere);
        for tab in &mut self.tabs {
            if let PaneTab::Plan {
                slug: open,
                view,
                scroll,
                ..
            } = tab
                && open == slug
            {
                *view = super::state::PlanViewTab::Doc;
                *scroll = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s_starts_a_plan_from_elsewhere_once_held_for_a_second() {
        let mut pane = PlanPane::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(matches!(
            pane.hold_to_start("one", at(0)),
            PlanKeyAction::Flash(_)
        ));
        // Key repeat, each press within a hold of the last.
        assert!(matches!(
            pane.hold_to_start("one", at(500)),
            PlanKeyAction::Flash(_)
        ));
        assert!(matches!(
            pane.hold_to_start("one", at(900)),
            PlanKeyAction::Flash(_)
        ));
        assert_eq!(
            pane.hold_to_start("one", at(1_000)),
            PlanKeyAction::StartTrusted("one".to_owned())
        );
        // Two taps far apart are no hold.
        assert!(matches!(
            pane.hold_to_start("one", at(5_000)),
            PlanKeyAction::Flash(_)
        ));
        assert!(matches!(
            pane.hold_to_start("one", at(6_500)),
            PlanKeyAction::Flash(_)
        ));
        // Nor is holding it on another plan.
        assert!(matches!(
            pane.hold_to_start("two", at(6_900)),
            PlanKeyAction::Flash(_)
        ));
    }
}
