//! The ACP v1 stdio agent backed by the native Snout session runner.

mod agent;
mod approvals;
mod plan_drafts;
mod plan_runs;
mod planning;
mod recipes;
mod replay;
mod rpc;
mod session_list;
mod ships;
mod turn;
mod usage;

pub(crate) use agent::{run, run_stream};
