//! Running a plan (RFC-122): its script read into steps, each task done by a
//! worker in a worktree of its own, each group taken in one commit on the
//! plan's branch, and the checks run in between.
//!
//! The run depends on its host only through [`AgentHarness`], [`Checker`]
//! and [`RunWatcher`], so any harness that runs an agent turn can do a
//! plan's work.

mod agk;
mod check;
mod delete;
mod engine;
mod git;
mod goal_check;
mod harness;
mod hub;
mod log;
mod recover;
mod script;
mod task;

pub(crate) use agk::{AgkHarness, Runners};
pub(crate) use check::SandboxChecker;
pub use delete::Deleted;
pub use engine::{PlanRun, RunControl, RunHost, RunLock, RunRequest, idle_status};
pub(crate) use git::work_base;
pub use harness::{
    AgentHarness, AgentReply, AgentTurn, CheckJob, CheckRun, Checker, GoalOutcome, Question,
    RunWatcher, TurnEvents,
};
pub(crate) use hub::PlanRuns;
pub(crate) use recover::check_runnable;
pub use task::WORKER;

#[cfg(test)]
mod tests;
