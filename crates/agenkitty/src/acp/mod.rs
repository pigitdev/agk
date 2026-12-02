//! The ACP v1 stdio agent backed by the native AGK session runner.

mod agent;
mod approvals;
mod replay;
mod rpc;
mod turn;

pub(crate) use agent::{run, run_stream};
