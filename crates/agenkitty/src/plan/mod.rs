//! Plan drafting through the session's existing agent loop (RFC-122).

mod draft;
#[cfg(test)]
mod tests;

pub use draft::{DraftRequest, DraftedPlan, draft_plan, extract_plan_and_script};
