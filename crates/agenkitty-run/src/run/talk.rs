//! What a host and a turn say to one another while a task runs.

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use super::{AgentId, Eval, NewTask, TaskId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Copy, Hash, PartialOrd, Ord)]
pub struct SteerId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSteer {
    pub text: String,
    pub by: Steerer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Steerer {
    /// A person's words. Put on the task's to-do list as written when the
    /// agent reads them, and passed to the host to take in.
    Person(String),
    /// Words addressed to the agent. Reading them adds an item without
    /// asking the host to reconsider the goal.
    Direct(String),
    /// The host's own steer: an answer, a changed goal, "stop and wait".
    /// With a basis, it also becomes an item of the host's.
    Host { todo: Option<Basis> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Absorbed {
    Same,
    GoalChanged { goal: String, eval: Eval },
    NewTask(NewTask),
    Conflict,
    Withdrawn { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Copy, Hash, PartialOrd, Ord)]
pub struct TodoId(pub u32);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub id: TodoId,
    pub text: String,
    pub from: TodoFrom,
    pub state: TodoState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoFrom {
    Agent,
    Person { by: String, steer: SteerId },
    Direct { by: String, steer: SteerId },
    Host { basis: Basis },
    Engine(Owed),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Owed {
    Conflict { paths: Vec<PathBuf> },
    EvalFailed { command: String, log: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoState {
    Open,
    Doing,
    Done,
    Held,
    Dropped { reason: Option<String> },
    Absorbed,
}

pub trait Answerer: Send + Sync {
    /// None when the run stops before an answer.
    fn answer<'a>(&'a self, asked: &'a Asked) -> BoxFuture<'a, Option<Answer>>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub card: u64,
    pub task: TaskId,
    pub agent: AgentId,
    pub thread: Option<String>,
    pub question: String,
    pub choices: Vec<String>,
    pub lean: Option<String>,
    /// The question comes from a turn that ended before the answer.
    pub turn_gone: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub choice: Option<usize>,
    pub text: Option<String>,
    pub by: AnsweredBy,
    pub basis: Option<Basis>,
    pub adds: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredBy {
    Rule(String),
    Host,
    Person(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    Person { by: String, message: String },
    Repository { path: String },
    Reversible,
    Code { path: String },
}

/// A person's words once the agent has read them, for the host to take in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteerRead {
    pub steer: SteerId,
    pub agent: AgentId,
    pub task: TaskId,
    pub by: String,
    pub text: String,
}

/// One step on a harness's own list. Its state is Open, Doing or Done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnStep {
    pub text: String,
    pub state: TodoState,
}

/// A tool the harness offers its agent for this turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunTool {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// What to do when the agent would stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stopping {
    CarryOn(String),
    Check { goal: String, todos: String },
}
