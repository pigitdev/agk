//! What a plan needs from whatever runs its agents and its checks, so the
//! plan's own logic doesn't depend on any one of them.
//!
//! A plan only ever asks for an agent turn: work in this folder, under this
//! profile, on this model, with these instructions and this prompt. agk's
//! own agent loop is one [`AgentHarness`]; a host can add others, such as a
//! coding agent it drives through its own session harness, and choose one by
//! the model a task names. Checks go through a [`Checker`] the same way.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::PlanRunStatus;
use agk_core::ThinkingLevel;
use anyhow::Result;
use futures::future::BoxFuture;

/// One agent turn a plan asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTurn {
    /// The person's own checkout the work is for. Its project settings and
    /// instructions apply.
    pub workspace: PathBuf,
    /// Where the agent works: the workspace's folder in a worktree, or the
    /// workspace itself for an agent that only reads.
    pub root: PathBuf,
    /// The session the work belongs to. The agent's thread is part of it,
    /// not a session of its own.
    pub session: Option<String>,
    /// The thread of the agent's earlier turns, to carry on with its history.
    pub thread: Option<String>,
    /// What the agent is to the plan, such as `plan-worker`. Saved with its
    /// thread.
    pub role: String,
    pub model: String,
    pub effort: ThinkingLevel,
    /// What the agent may do: [`ToolProfile::ReadOnly`] for one that only
    /// reads, the session's own profile for a worker.
    pub profile: ToolProfile,
    /// Instructions that hold for the whole thread.
    pub instructions: String,
    pub prompt: String,
    /// What the turn works toward: the turn doesn't end until it holds or
    /// can't without the person. A harness with no goal check of its own
    /// can put it in the prompt.
    pub goal: Option<String>,
}

/// How a turn's goal stood when it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalOutcome {
    Met,
    /// It can't hold without the person, for this reason.
    Stuck(String),
    /// It couldn't be checked, for this reason.
    Unchecked(String),
}

/// How a turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentReply {
    pub thread: String,
    /// The agent's last words.
    pub text: String,
    /// How the turn's goal stood at the end, when it had one and the
    /// harness checked it.
    pub goal: Option<GoalOutcome>,
}

/// A question for the person, answered with one of its choices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub title: String,
    pub detail: Option<String>,
    pub choices: Vec<String>,
}

/// What a turn tells the plan while it runs.
pub trait TurnEvents: Send + Sync {
    /// The turn's thread, as soon as it has one, so a restart can carry it on.
    fn started(&self, thread: &str);

    /// Ask the person, for as long as they take. Resolves with the index of
    /// their choice, or `None` when it can't be answered, such as when the
    /// plan stops first.
    fn ask(&self, question: Question) -> BoxFuture<'static, Option<usize>>;
}

/// Runs agent turns. A turn that fails returns an error saying why.
pub trait AgentHarness: Send + Sync {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>>;
}

/// One check to run.
#[derive(Clone, Copy, Debug)]
pub struct CheckJob<'a> {
    pub command: &'a str,
    /// The person's own checkout. Its project settings apply.
    pub workspace: &'a Path,
    /// The plan's worktree, where the check may write.
    pub worktree: &'a Path,
    /// The workspace's folder in that worktree, where the check runs.
    pub cwd: &'a Path,
    /// Where all of the check's output goes.
    pub log: &'a Path,
}

/// How a check went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRun {
    pub passed: bool,
    /// How it ended, such as "exit 101".
    pub ending: String,
}

/// Runs checks, for as long as each takes.
pub trait Checker: Send + Sync {
    fn check<'a>(&'a self, job: CheckJob<'a>) -> BoxFuture<'a, Result<CheckRun>>;
}

/// Hears the whole state of a run on every change.
pub trait RunWatcher: Send + Sync {
    fn status(&self, status: &PlanRunStatus);
}
