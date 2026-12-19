//! A task's eval on the commit it would land as. The run hands it to
//! [`Evals`] and can give the agent more work while it waits for the answer.

mod measurements;
mod records;
mod settings;

pub use measurements::Measurements;
pub use records::{EnvironmentDigest, EvalJob, Evals, JobId, Outcome, Queue, Receipt};
pub use settings::LocalSettings;
