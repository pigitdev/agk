//! A run that starts empty: its host adds agents and tasks as it goes, each
//! task with a goal and an eval, and assigns tasks to agents that outlive
//! them, through a set of harnesses. A task's loop is open, turn, goal,
//! complete, eval, land, close; every step is a line of the run's log, and a
//! restart carries on from it.

mod absorb;
mod base;
mod batches;
mod book;
mod changes;
mod direct;
mod engine;
#[cfg(test)]
mod git_tests;
mod handle;
mod hold;
#[cfg(test)]
mod hold_tests;
mod limits;
mod log;
mod prompt;
mod questions;
mod records;
mod rounds;
mod steers;
mod stops;
mod talk;
#[cfg(test)]
mod talk_tests;
#[cfg(test)]
mod tests;
mod todos;
mod tools;

pub use batches::Proposal;
pub use direct::{Delivery, DirectStatus, DirectTurn, DirectWords};
pub use handle::{RunHandle, RunHost, RunStart, start, start_with_answerer, start_with_evals};
pub use hold::Held;
pub use limits::{EVAL_WAIT, Limits};
pub use records::{
    AgentChange, AgentId, AgentStatus, Card, Eval, NewAgent, NewTask, RunState, Status, TaskChange,
    TaskId, TaskState, TaskStatus, Unchecked,
};
pub use rounds::{Member, Push, Round, RoundResult};
pub use steers::SteerRefusal;
pub use talk::{
    Absorbed, Answer, AnsweredBy, Answerer, Asked, Basis, NewSteer, Owed, OwnStep, RunTool,
    SteerId, SteerRead, Steerer, Stopping, Todo, TodoFrom, TodoId, TodoState,
};
pub use tools::tools as task_tools;
