//! What a plan run (RFC-122) needs from its host, so a host can link the
//! run's seams without agk's terminal, command line or script reader.
//!
//! A run asks its host for agent turns and checks through [`AgentHarness`]
//! and [`Checker`], and tells it how it stands through [`RunWatcher`]. Its
//! tasks work in folders, and their work lands, through [`Workspaces`]:
//! [`GitWorktrees`] answers with a branch and a worktree each.
//!
//! Everything here runs agents, processes and Git, so on wasm32 the crate is
//! empty, as agenkitty is.

#[cfg(not(target_arch = "wasm32"))]
pub mod git;
#[cfg(not(target_arch = "wasm32"))]
mod git_worktrees;
#[cfg(not(target_arch = "wasm32"))]
mod harness;
#[cfg(not(target_arch = "wasm32"))]
mod workspaces;

#[cfg(not(target_arch = "wasm32"))]
pub use git_worktrees::GitWorktrees;
#[cfg(not(target_arch = "wasm32"))]
pub use harness::{
    AgentHarness, AgentReply, AgentTurn, CheckJob, CheckRun, Checker, GoalOutcome, Question,
    RunWatcher, TurnEvents, Unstarted,
};
#[cfg(not(target_arch = "wasm32"))]
pub use workspaces::{
    Attempt, Completed, History, Keep, Landed, Line, LineStart, Workspace, Workspaces,
};
