//! Running a plan (RFC-122): its script read into steps, each task done by a
//! worker in a worktree of its own, each group taken in one commit on the
//! plan's branch, and the checks run in between.
//!
//! The run depends on its host only through [`AgentHarness`], [`Checker`]
//! and [`RunWatcher`], which live in `agenkitty-run` so a host can link them
//! alone; any harness that runs an agent turn can do a plan's work.

mod adding;
mod agk;
mod check;
mod delete;
mod engine;
mod goal_check;
mod hub;
mod log;
mod machines;
mod questions;
mod recover;
mod script;
mod task;

pub(crate) use agenkitty_run::git::work_base;
pub use agenkitty_run::{
    AgentHarness, AgentReply, AgentTurn, CheckJob, CheckRun, Checker, GitWorktrees, GoalOutcome,
    Question, RunWatcher, ThreadCost, TurnEvents, Unstarted, Workspaces,
};
pub(crate) use agk::{AgkHarness, Runners};
pub(crate) use check::SandboxChecker;
pub use delete::Deleted;
pub use engine::{PlanRun, RunControl, RunHost, RunLock, RunRequest, idle_status};
pub(crate) use hub::PlanRuns;
pub use machines::PlanMachines;
pub(crate) use recover::check_runnable;
pub use task::WORKER;

#[cfg(test)]
mod tests;
