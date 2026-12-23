//! A task's eval on the commit it would land as. A run can hand it to
//! [`Evals`] and can give the agent more work while it waits for the answer.

#[cfg(unix)]
mod checkout;
#[cfg(unix)]
mod local;
#[cfg(unix)]
mod process;
#[cfg(unix)]
mod receipts;

mod measurements;
mod records;
mod settings;

#[cfg(unix)]
pub use local::LocalEvals;
#[cfg(unix)]
pub(crate) use local::Slots;
pub use measurements::Measurements;
pub use records::{
    EnvironmentDigest, EvalJob, EvalProgress, Evals, JobId, Outcome, Queue, Receipt, RunnerSettings,
};
pub use settings::{LocalSettings, round_limit};

#[cfg(all(test, unix))]
mod tests;
