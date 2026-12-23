//! Plan drafting through the session's existing agent loop (RFC-122).

mod draft;
mod drafts;
mod hand_off;
mod planning;
#[cfg(test)]
pub(crate) mod planning_tests;
pub mod run;
#[cfg(test)]
mod tests;
mod trust;

pub(crate) use draft::{COORDINATOR, draft_thread};
pub use draft::{DraftRequest, DraftedPlan, draft_plan, extract_plan_and_script};
pub(crate) use drafts::{
    DraftRecord, DraftStore, EVENT_KEY, PlanDrafts, draft_dir, now_ms, valid_id,
};
pub(crate) use hand_off::{drafting_prompt, goal_tools, ready_draft};
pub(crate) use planning::{
    adopt_draft, check_draft, planning_system, planning_tools, session_draft, write_draft,
};
pub(crate) use run::PlanRuns;
pub use trust::PlanTrust;
