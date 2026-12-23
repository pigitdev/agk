use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// The run hands off a finished task's eval, then asks how it went.
/// A job belongs to the answer that took it.
pub trait Evals: Send + Sync {
    /// An optional longer budget with its own settings digest for a full round.
    fn round_runner(&self) -> Option<std::sync::Arc<dyn Evals>> {
        None
    }

    /// The identity required on receipts from this service.
    fn environment(&self) -> &EnvironmentDigest;

    /// The longest this service lets a slow job run, when it says. A run's
    /// wait for an eval must outlast it, as it must the checker's.
    fn slow_limit(&self) -> Option<std::time::Duration> {
        None
    }

    /// Return once the job is accepted. The caller needn't wait for a slot.
    fn submit(&self, job: EvalJob) -> BoxFuture<'_, Result<JobId>>;

    /// Collect the answer once. A missing job or trouble running the eval
    /// is an error, distinct from a command that ran and failed.
    fn receipt(&self, job: JobId) -> BoxFuture<'_, Result<Option<Receipt>>>;

    /// A cancelled job has no receipt.
    fn outcome(&self, job: JobId) -> BoxFuture<'_, Result<Outcome>> {
        Box::pin(async move {
            Ok(self
                .receipt(job)
                .await?
                .map_or(Outcome::Cancelled, |r| r.outcome))
        })
    }

    /// Where a job is, and each change of it, when the service tells.
    fn progress(&self, job: JobId) -> Option<watch::Receiver<EvalProgress>> {
        let _ = job;
        None
    }

    /// Stop a queued or running job. A job already over keeps its answer.
    fn cancel(&self, job: JobId);
}

/// Where a job the service took is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum EvalProgress {
    /// It waits for a slot.
    #[default]
    Queued,
    /// Its command under way writes to `log`.
    Running { log: PathBuf },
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
    /// Reading belongs to the eval's identity, even when only its commands run here.
    #[serde(default)]
    pub reading: Vec<String>,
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
    /// No answer came within the run's wait, so the run let the job go.
    /// The run writes this itself; a runner never answers it.
    Unanswered {
        /// How long the run waited from the moment it submitted the job.
        after: Duration,
    },
}

/// One try on this exact commit. A fast overrun leaves the slow try due.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub job: JobId,
    #[serde(default)]
    pub reading: Vec<String>,
    /// Older receipts carried only the digest.
    #[serde(default)]
    pub settings: Option<RunnerSettings>,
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

/// The public settings of a runner. The digest also covers private setup
/// and variables, which must never be copied into a run record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerSettings {
    pub environment: std::collections::BTreeMap<String, String>,
    pub toolchain: String,
    pub fast_slots: usize,
    pub slow_slots: usize,
    pub fast_limit: Duration,
    pub slow_limit: Option<Duration>,
}

impl Receipt {
    #[must_use]
    pub fn matches(&self, job: &EvalJob, environment: &EnvironmentDigest) -> bool {
        self.commit == job.commit
            && self.tree == job.tree
            && self.commands == job.commands
            && self.reading == job.reading
            && &self.environment == environment
    }

    #[must_use]
    pub fn final_answer(&self) -> bool {
        !matches!(
            (&self.outcome, self.queue),
            (Outcome::TimedOut { .. }, Queue::Fast) | (Outcome::Cancelled, _)
        )
    }

    /// The run's own record that `job` had no answer within its wait.
    /// As far as the run knows nothing ran, so it has no settings, logs or
    /// time of its own.
    #[must_use]
    pub fn unanswered(
        job: &EvalJob,
        id: JobId,
        environment: &EnvironmentDigest,
        after: Duration,
    ) -> Self {
        Self::by_run(job, id, environment, Outcome::Unanswered { after })
    }

    /// The run's own record of `job`, which no runner answered.
    #[must_use]
    pub fn by_run(
        job: &EvalJob,
        id: JobId,
        environment: &EnvironmentDigest,
        outcome: Outcome,
    ) -> Self {
        Self {
            job: id,
            reading: job.reading.clone(),
            settings: None,
            commit: job.commit.clone(),
            tree: job.tree.clone(),
            commands: job.commands.clone(),
            environment: environment.clone(),
            queue: Queue::Slow,
            elapsed: Duration::ZERO,
            logs: Vec::new(),
            outcome,
        }
    }
}
