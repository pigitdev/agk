//! What a plan needs from whatever runs its agents and its checks, so the
//! plan's own logic doesn't depend on any one of them.
//!
//! A plan only ever asks for an agent turn: work in this folder, under this
//! profile, on this model, with these instructions and this prompt. Snout's
//! own agent loop is one [`AgentHarness`]; a host can add others, such as a
//! coding agent it drives through its own session harness, and choose one by
//! the model a task names. Checks go through a [`Checker`] the same way.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::run::{OwnStep, RunTool, SteerId, SteerRead, Stopping};
use agenkitty_core::ToolProfile;
use agenkitty_core::plan::PlanRunStatus;
use agk::server::{ToolCall, ToolDecision, ToolEnded};
use agk_core::ThinkingLevel;
use anyhow::Result;
use futures::future::BoxFuture;
use serde_json::Value;

/// One agent turn a plan asks for.
#[derive(Clone, Debug)]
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
    /// The agent's own name, as a person knows it: a run's agent's name.
    /// Empty where the plan gives its agents none; a host shows the role.
    pub name: String,
    pub model: String,
    pub effort: ThinkingLevel,
    /// What the agent may do: [`ToolProfile::ReadOnly`] for one that only
    /// reads, the session's own profile for a worker.
    pub profile: ToolProfile,
    /// Instructions that hold for the whole thread.
    pub instructions: String,
    pub prompt: String,
    /// Tools the run offers for this turn.
    pub tools: Vec<RunTool>,
    /// What the turn works toward: the turn doesn't end until it holds or
    /// can't without the person. A harness with no goal check of its own
    /// can put it in the prompt.
    pub goal: Option<String>,
    /// The machine the turn's builds and tests run on, when that isn't this
    /// computer. A harness that can't offer it runs them here.
    pub machine: Option<Arc<dyn MachineFolder>>,
}

/// The copy of a turn's folder on another machine. The folder here stays
/// the original: a command runs on its files as they stand, and what the
/// command changes comes back.
pub trait MachineFolder: Send + Sync + std::fmt::Debug {
    /// The machine's name, as the person gave it.
    fn machine(&self) -> &str;

    /// Run `command` with the machine's shell in `cwd`, a folder inside the
    /// turn's root, or the root itself. All of its output goes to `log`.
    /// Dropping the future ends the command there too.
    fn run<'a>(
        &'a self,
        command: &'a str,
        cwd: Option<&'a Path>,
        log: &'a Path,
    ) -> BoxFuture<'a, Result<MachineRun>>;
}

/// How a command on a machine ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineRun {
    pub exit_code: i32,
    /// It changed files, and the changes are in the turn's folder now.
    pub changed: bool,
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

/// What a thread has cost so far, over all its turns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadCost {
    /// In millionths of a US dollar.
    pub micros: u64,
    /// Some of what it used has no known price, so it cost more than this.
    pub unpriced: bool,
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
    /// The agent and task of this turn in a run. A plan has neither.
    fn assignment(&self) -> Option<(crate::run::AgentId, crate::run::TaskId)> {
        None
    }

    /// The agent and opening words of a turn held for a person.
    fn direct(&self) -> Option<(crate::run::AgentId, SteerId)> {
        None
    }

    /// Whether the run is on hold, as it changes, for a harness whose agent
    /// runs calls it never asks about ([`before_tool`](Self::before_tool)
    /// waits out a hold by itself). It stops its agent after the call under
    /// way, keeps the session, and has it go on with
    /// [`carry_on`](Self::carry_on)'s words once the hold ends. A plan is
    /// never on hold.
    fn hold(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        None
    }

    /// What an agent stopped by a hold hears when the run goes on. Asked for
    /// once, as the words are sent.
    fn carry_on(&self) -> String {
        "Carry on from where you stopped.".into()
    }

    /// The agent read the steer, or the harness couldn't deliver it.
    fn steered(&self, id: SteerId, read: Result<(), String>) {
        let _ = (id, read);
    }

    /// The agent's conversation was shortened.
    fn compacted(&self) {}

    /// The harness replaced its list of the agent's steps.
    fn own_steps(&self, steps: &[OwnStep]) {
        let _ = steps;
    }

    /// Call one of the run's tools on this turn's task.
    fn call<'a>(&'a self, tool: &'a str, input: &'a Value) -> BoxFuture<'a, Result<Value, String>> {
        let _ = (tool, input);
        Box::pin(async { Err("This turn has no run tools".into()) })
    }

    /// Ask before checking the goal when the agent would stop.
    fn stopping<'a>(&'a self, last_words: &'a str) -> BoxFuture<'a, Stopping> {
        let _ = last_words;
        Box::pin(async {
            Stopping::Check {
                goal: String::new(),
                todos: String::new(),
            }
        })
    }

    /// The turn's thread, as soon as it has one, so a restart can carry it on.
    fn started(&self, thread: &str);

    /// What the turn's thread has cost, its earlier turns included. A
    /// harness that knows says so before the turn ends, however it ends, so
    /// a plan can keep to its budget.
    fn spent(&self, thread: &str, cost: ThreadCost) {
        let _ = (thread, cost);
    }

    /// Ask the person, for as long as they take. Resolves with the index of
    /// their choice, or `None` when it can't be answered, such as when the
    /// plan stops first.
    fn ask(&self, question: Question) -> BoxFuture<'static, Option<usize>>;

    /// A tool is about to run in the turn's folder, once the person or the
    /// policy allowed it. Resolves to whether it runs; a block's reason goes
    /// to the agent. A harness that holds its agent's loop awaits it; one
    /// that can't calls it as soon as it knows of the call, which may be too
    /// late to stop it, and says so in its documentation.
    fn before_tool<'a>(&'a self, call: &'a ToolCall) -> BoxFuture<'a, ToolDecision> {
        let _ = call;
        Box::pin(async { ToolDecision::Proceed })
    }

    /// A batch of tool calls ended. A harness that holds its agent's loop
    /// awaits it before the model is asked again; one that can't reports
    /// each batch, in order, as soon as it knows.
    fn tools_ended<'a>(&'a self, ended: &'a [ToolEnded]) -> BoxFuture<'a, ()> {
        let _ = ended;
        Box::pin(async {})
    }
}

/// A turn that never started, such as one on a model its host doesn't
/// offer: the same turn again would fail the same way.
#[derive(Debug)]
pub struct Unstarted(pub String);

impl std::fmt::Display for Unstarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unstarted {}

/// A turn the harness can still steer or stop.
pub trait LiveTurn: Send {
    /// False when the steer couldn't be sent. Report delivery through
    /// [`TurnEvents::steered`] once the agent reads it.
    fn steer(&self, id: SteerId, text: &str) -> bool;
    fn abort(&self);
    /// Take the reply future once. The run keeps the turn to steer it
    /// and to abort it while it waits.
    fn finish(&mut self) -> BoxFuture<'static, Result<AgentReply>>;
}

struct Finished(Option<AgentReply>);

impl LiveTurn for Finished {
    fn steer(&self, _: SteerId, _: &str) -> bool {
        false
    }
    fn abort(&self) {}
    fn finish(&mut self) -> BoxFuture<'static, Result<AgentReply>> {
        let reply = self.0.take();
        Box::pin(async move { reply.ok_or_else(|| anyhow::anyhow!("The turn already ended")) })
    }
}

/// Runs agent turns. A turn that fails returns an error saying why: an
/// [`Unstarted`] one when the agent never ran.
pub trait AgentHarness: Send + Sync {
    fn run<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<AgentReply>>;

    /// Start a turn. The default waits for the reply. Its steers open
    /// the next prompt.
    fn start<'a>(
        &'a self,
        turn: AgentTurn,
        events: Arc<dyn TurnEvents>,
    ) -> BoxFuture<'a, Result<Box<dyn LiveTurn + 'a>>> {
        Box::pin(async move {
            let reply = self.run(turn, events).await?;
            Ok(Box::new(Finished(Some(reply))) as Box<dyn LiveTurn>)
        })
    }

    /// The models a turn for `workspace` can run on, so a plan picks only
    /// from those. Empty when the harness can't say, and then any model the
    /// plan allows is tried.
    fn models<'a>(&'a self, workspace: &'a Path) -> BoxFuture<'a, Vec<String>> {
        let _ = workspace;
        Box::pin(async { Vec::new() })
    }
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
    /// The settings of the local slots this checker uses.
    fn settings(&self) -> crate::evals::LocalSettings {
        crate::evals::LocalSettings::default()
    }

    /// What of this checker decides how a command in `workspace` ends, such
    /// as its sandbox. An eval's answer stands only while this is the same.
    fn identity(&self, workspace: &Path) -> Result<String> {
        let _ = workspace;
        Ok(String::new())
    }

    /// Whether this checker would run `command`, or why not, such as
    /// "it reaches the network". A task whose eval holds a refused command
    /// is refused when it is added or changed, before any agent starts.
    fn admit(&self, command: &str) -> Result<(), String> {
        let _ = command;
        Ok(())
    }

    /// Run a command within `limit`, when there is one. `None` means time
    /// ran out.
    fn bounded<'a>(
        &'a self,
        job: CheckJob<'a>,
        limit: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Option<CheckRun>>> {
        match limit {
            Some(limit) => self.within(job, limit),
            None => Box::pin(async move { self.check(job).await.map(Some) }),
        }
    }

    /// Stop the whole command at the deadline. None means time ran out.
    fn within<'a>(
        &'a self,
        job: CheckJob<'a>,
        remaining: std::time::Duration,
    ) -> BoxFuture<'a, Result<Option<CheckRun>>> {
        Box::pin(async move {
            tokio::time::timeout(remaining, self.check(job))
                .await
                .ok()
                .transpose()
        })
    }

    fn check<'a>(&'a self, job: CheckJob<'a>) -> BoxFuture<'a, Result<CheckRun>>;
}

/// Hears the whole state of a run on every change: a plan run's through
/// [`status`](Self::status), a run that starts empty
/// ([`run`](crate::run)) through [`run_status`](Self::run_status). Each
/// does nothing unless the watcher says otherwise. A watcher never calls
/// back into its run.
pub trait RunWatcher: Send + Sync {
    /// The agent read words addressed to it. No decision is due.
    fn direct_read(&self, steer: &SteerRead) {
        let _ = steer;
    }

    /// Take these words in through the run's handle after returning.
    /// A restart repeats the notice for words still to take in.
    fn steer_read(&self, read: &SteerRead) {
        let _ = read;
    }

    /// The answer to this question couldn't be given to the agent.
    fn answer_refused(&self, card: u64, why: &str) {
        let _ = (card, why);
    }

    fn status(&self, status: &PlanRunStatus) {
        let _ = status;
    }

    fn run_status(&self, status: &crate::run::Status) {
        let _ = status;
    }
}
