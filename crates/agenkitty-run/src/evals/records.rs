use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

/// The run hands off a finished task's eval, then asks how it went.
/// A job belongs to the answer that took it.
pub trait Evals: Send + Sync {
    /// Return once the job is accepted. The caller needn't wait for a slot.
    fn submit(&self, job: EvalJob) -> BoxFuture<'_, Result<JobId>>;

    /// Collect the answer once. A missing job or trouble running the eval
    /// is an error, distinct from a command that ran and failed.
    fn outcome(&self, job: JobId) -> BoxFuture<'_, Result<Outcome>>;

    /// Stop a queued or running job. A job already over keeps its answer.
    fn cancel(&self, job: JobId);
}

/// A number the service gives a job, good until its answer is collected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub u64);

/// What identifies the runner's settings without putting their values in a receipt.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EnvironmentDigest(pub String);

/// One eval. The service knows the measured times and the limits on its
/// slots, so it chooses the queue and the time allowed there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalJob {
    /// The candidate's full Git object name, as for a run's other commits.
    pub commit: String,
    /// The full name of that commit's tree, checked even on a receipt hit.
    pub tree: String,
    /// Shell commands in order. The first to fail ends the eval.
    pub commands: Vec<String>,
    /// Require these settings, or take the runner's when left out.
    pub environment: Option<EnvironmentDigest>,
    /// A job that needs a build folder must wait for a build slot even
    /// when it usually finishes quickly.
    pub needs_build: bool,
}

/// Where a job waits for a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Queue {
    Fast,
    Slow,
}

/// How an eval ended. Cancellation is its own answer so a caller waiting
/// for a stopped job can tell it apart from a test failure or a timeout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed {
        command: String,
        /// The exit status, including the signal when there was one.
        ending: String,
        log: PathBuf,
    },
    TimedOut {
        command: String,
        /// Time spent on the commands together, up to the one stopped.
        after: Duration,
        log: PathBuf,
    },
    Cancelled,
}

/// One try, including a fast try that ran out of time. The commit tells
/// what ran. Only the tree, commands in order and environment name what
/// can take credit for a pass.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub job: JobId,
    pub commit: String,
    pub tree: String,
    pub commands: Vec<String>,
    pub environment: EnvironmentDigest,
    pub queue: Queue,
    /// Time spent running commands, without the wait, checkout or setup.
    pub elapsed: Duration,
    /// One file per command that ran, in order.
    pub logs: Vec<PathBuf>,
    pub outcome: Outcome,
}
