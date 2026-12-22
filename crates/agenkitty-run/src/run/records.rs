//! What a run that starts empty is made of: tasks with a goal and an eval
//! each, agents that outlive their tasks, and cards for the person. A host
//! adds them through the run's handle and reads them back in its status.

use agenkitty_core::ToolProfile;
use agk_core::ThinkingLevel;
use serde::{Deserialize, Serialize};

/// A task's number, stable for the life of its run, counted from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(pub u32);

/// An agent's number, stable for the life of its run, counted from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentId(pub u32);

impl std::fmt::Display for TaskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::fmt::Display for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A task to add to a run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTask {
    /// What to do, written for the agent.
    pub sentence: String,
    /// What is true when it is done. Never empty.
    pub goal: String,
    /// How the goal is judged.
    pub eval: Eval,
    /// The host's own words for where the task came from. The run never
    /// reads it.
    #[serde(default)]
    pub origin: String,
    /// The host's own number for the milestone the task is part of. The run
    /// never reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<u32>,
    /// The task it waits for: it doesn't start before that one is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<TaskId>,
}

/// How a task's goal is judged.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Eval {
    /// Statements judged by reading the work. The run keeps and shows them;
    /// it doesn't judge them yet.
    #[serde(default)]
    pub reading: Vec<String>,
    /// Commands run in the try's folder. Every one must pass.
    #[serde(default)]
    pub commands: Vec<String>,
}

/// An agent to add to a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAgent {
    /// Unique among the run's agents that haven't ended.
    pub name: String,
    /// A key of the host's harnesses, which runs this agent's turns.
    pub harness: String,
    pub model: String,
    pub effort: ThinkingLevel,
    pub profile: ToolProfile,
    /// The host's own words about the agent, such as what it is for. The
    /// run never reads it.
    #[serde(default)]
    pub about: String,
}

/// A change to an agent, which its next turn takes. What is `None` stays
/// as it was. Its harness never changes, since its thread is that
/// harness's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ThinkingLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ToolProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
}

/// A change to a task. What is `None` stays as it was.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sentence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eval: Option<Eval>,
    /// `Some(None)` takes it out of its milestone.
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub milestone: Option<Option<u32>>,
    /// `Some(None)` lets it start at once.
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub after: Option<Option<TaskId>>,
}

/// A field that was written, `null` included; one left out reads as `None`.
fn given<'de, D, T>(field: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(field).map(Some)
}

impl TaskChange {
    /// Whether it changes what the agent is told, rather than only the
    /// task's milestone or the task it waits for.
    #[must_use]
    pub fn says_more(&self) -> bool {
        self.sentence.is_some() || self.goal.is_some() || self.eval.is_some()
    }
}

/// Where a task stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskState {
    /// Not started: it has no agent, or its agent is on another task.
    Queued,
    /// Its agent works on it, or its work is being judged or landed.
    Working,
    /// It can't go on without the person, who has a card for it.
    Waiting {
        reason: String,
    },
    /// Its work is on the line, in this commit, or it changed nothing.
    Landed {
        commit: Option<String>,
    },
    /// It failed, and waits on the person's card.
    Failed {
        reason: String,
    },
    Dropped,
}

impl TaskState {
    /// Whether nothing more happens to the task.
    #[must_use]
    pub fn is_over(&self) -> bool {
        matches!(self, Self::Landed { .. } | Self::Dropped)
    }
}

/// Why a task landed without its eval passing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Unchecked {
    /// Its eval has no command, so nothing checks it. It owes no eval to a
    /// round, and stays unchecked.
    NoCommands,
    /// Its eval's final try ran out of time.
    TimedOut,
    /// Its eval's answer didn't come within the run's wait.
    Wait {
        /// How long the run waited.
        after_ms: u64,
    },
}

impl Unchecked {
    /// Whether a round's check on the tip can still settle it.
    #[must_use]
    pub fn owes(&self) -> bool {
        !matches!(self, Self::NoCommands)
    }
}

/// A task as its run's status shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStatus {
    /// It landed without its eval passing, and a later check is still due.
    #[serde(default)]
    pub unchecked: bool,
    /// Why it is unchecked, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unchecked_why: Option<Unchecked>,
    /// Its eval passed, and its commands had passed on the try's base too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guarded: bool,
    pub id: TaskId,
    pub sentence: String,
    pub goal: String,
    pub eval: Eval,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<u32>,
    /// The task it waits for, or waited for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<TaskId>,
    pub agent: Option<AgentId>,
    pub state: TaskState,
    /// Which try it is on, counted from 1.
    pub attempt: u32,
    #[serde(default)]
    pub todos: Vec<super::Todo>,
}

/// An agent as its run's status shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub id: AgentId,
    /// Work kept for a person, including while this agent takes a task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct: Option<super::DirectStatus>,
    pub name: String,
    pub harness: String,
    pub model: String,
    #[serde(default)]
    pub effort: ThinkingLevel,
    #[serde(default)]
    pub profile: ToolProfile,
    #[serde(default)]
    pub about: String,
    /// The task it works on, or `None` while it is idle or has ended.
    pub task: Option<TaskId>,
    /// Its conversation's thread, once it has one. An agent that ended
    /// keeps it, to be read.
    pub thread: Option<String>,
    /// It was ended: it takes no task and starts no turn again.
    #[serde(default)]
    pub ended: bool,
}

/// A question for the person, open until they answer it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: u64,
    /// The task it is about, when it is about one.
    pub task: Option<TaskId>,
    pub title: String,
    pub detail: Option<String>,
    pub choices: Vec<String>,
}

/// Whether a run goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    /// No new turn starts. A run its people hold waits for them, and any
    /// other stops once the turns under way end.
    Paused,
    /// Its turns were stopped. A run its people hold waits for them.
    Stopped,
}

/// The whole state of a run, which its watcher hears on every change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The line the run lands on.
    pub line: String,
    pub state: RunState,
    /// Its people hold it: who, and whether its turns were stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<super::Held>,
    pub tasks: Vec<TaskStatus>,
    pub agents: Vec<AgentStatus>,
    pub cards: Vec<Card>,
}
