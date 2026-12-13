//! Plan drafting through the session's existing agent loop (RFC-122).

mod draft;
mod drafts;
pub mod run;
#[cfg(test)]
mod tests;
mod trust;

pub(crate) use draft::{COORDINATOR, draft_thread};
pub use draft::{DraftRequest, DraftedPlan, draft_plan, extract_plan_and_script};
pub(crate) use drafts::{
    DraftRecord, DraftStore, EVENT_KEY, PlanDrafts, draft_dir, now_ms, valid_id,
};
pub(crate) use run::PlanRuns;
pub(crate) use trust::PlanTrust;
