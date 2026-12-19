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
pub use measurements::Measurements;
pub use records::{EnvironmentDigest, EvalJob, Evals, JobId, Outcome, Queue, Receipt};
pub use settings::LocalSettings;

#[cfg(all(test, unix))]
mod tests;
