//! What a plan run (RFC-122) needs from its host, so a host can link the
//! run's seams without Snout's terminal, command line or script reader.
//!
//! A run asks its host for agent turns and checks through [`AgentHarness`]
//! and [`Checker`], and tells it how it stands through [`RunWatcher`]. Its
//! tasks work in folders, and their work lands, through [`Workspaces`]:
//! [`GitWorktrees`] answers with a branch and a worktree each.
//!
//! [`run`] is a run that starts empty and takes tasks one at a time, each
//! with a goal and an eval, done by agents that outlive their tasks.
//! A host that lands batches can use [`run::RunHandle::check_round`] to
//! check the whole line before handing that revision to [`run::Push`].
//!
//! [`goal::check`] says whether a turn's goal holds, for a host whose agent
//! runs outside Snout as for Snout's own loop.
//!
//! With the `testing` feature, `MemoryWorkspaces` answers in memory, and
//! `conformance` holds the checks every answer must pass.
//!
//! Everything here runs agents, processes and Git, so on wasm32 the crate is
//! empty, as snout-cli is.

#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "testing")))]
pub mod conformance;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod conformance_tests;
#[cfg(not(target_arch = "wasm32"))]
pub mod evals;
#[cfg(not(target_arch = "wasm32"))]
pub mod git;
#[cfg(not(target_arch = "wasm32"))]
mod git_worktrees;
#[cfg(not(target_arch = "wasm32"))]
pub mod goal;
#[cfg(not(target_arch = "wasm32"))]
mod harness;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "testing")))]
mod memory;
#[cfg(not(target_arch = "wasm32"))]
pub mod run;
#[cfg(not(target_arch = "wasm32"))]
mod workspaces;

#[cfg(not(target_arch = "wasm32"))]
pub use evals::{Evals, Receipt};
#[cfg(not(target_arch = "wasm32"))]
pub use git_worktrees::GitWorktrees;
#[cfg(not(target_arch = "wasm32"))]
pub use harness::{
    AgentHarness, AgentReply, AgentTurn, CheckJob, CheckRun, Checker, GoalOutcome, LiveTurn,
    MachineFolder, MachineRun, Question, RunWatcher, ThreadCost, TurnEvents, Unstarted,
};
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "testing")))]
pub use memory::{Call, MemoryWorkspaces};
#[cfg(not(target_arch = "wasm32"))]
pub use run::{OwnStep, RunTool, SteerId, Stopping};
#[cfg(not(target_arch = "wasm32"))]
pub use workspaces::{
    Attempt, Batches, Candidate, Completed, Composed, DirectAttempt, DirectSave, DirectWorkspaces,
    Frozen, History, HostLog, HostRecord, Keep, Landed, Line, LineStart, Published, Revision,
    Staged, Working, Workspace, Workspaces,
};
