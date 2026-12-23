//! What a run allows a task before it moves on (RFC-127).

use std::time::Duration;

use anyhow::{Result, ensure};

/// The local slow limit and a quarter of an hour for the queue.
pub const EVAL_WAIT: Duration = Duration::from_secs(45 * 60);

/// How long the run waits for the answer to a cancel before it lets the
/// job go, so a service that has stopped answering cannot hold a task.
pub(crate) const CANCEL_WAIT: Duration = Duration::from_secs(60);

/// What a run allows each task, read each time the run starts. Each holds
/// for one try: a conflict that sets a try aside starts the next with its
/// own counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// How often one failure, by its mark, may be seen in a try before the
    /// try stops. `0` never stops for a repeat.
    pub repeats: u32,
    /// How many evals may fail in a try before it stops. `0` never stops
    /// for the total.
    pub failed_evals: u32,
    /// How long a try's turns may take in all; waiting for an eval does
    /// not count. `None` never stops for time.
    pub try_time: Option<Duration>,
    /// How often a stopped try starts its agent afresh before the person
    /// is asked.
    pub fresh_starts: u32,
    /// The longest a task waits for its eval's answer, counted from the
    /// moment the job is submitted. Past it the job is cancelled and the
    /// work lands unchecked, owing its eval to the next round. A round's
    /// check waits twice as long, as a round's runner allows twice the slow
    /// limit. `None` waits as long as the answer takes.
    pub eval_wait: Option<Duration>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            repeats: 3,
            failed_evals: 6,
            try_time: Some(Duration::from_secs(2 * 60 * 60)),
            fresh_starts: 1,
            eval_wait: Some(EVAL_WAIT),
        }
    }
}

impl Limits {
    /// How long a round's check waits.
    pub(crate) fn round_wait(&self) -> Option<Duration> {
        self.eval_wait.map(|wait| wait.saturating_mul(2))
    }

    /// Refused when the wait couldn't outlast the checker's slow limit,
    /// which would land every slow eval unchecked.
    pub(crate) fn check(&self, slow_limit: Duration) -> Result<()> {
        let Some(wait) = self.eval_wait else {
            return Ok(());
        };
        ensure!(
            wait > slow_limit,
            "The wait for an eval ({}) must be longer than the slow limit ({})",
            minutes(wait),
            minutes(slow_limit)
        );
        let round = crate::evals::round_limit(slow_limit);
        ensure!(
            wait.saturating_mul(2) > round,
            "A round waits twice the wait for an eval ({}), which must be longer than a round's slow limit ({})",
            minutes(wait.saturating_mul(2)),
            minutes(round)
        );
        Ok(())
    }
}

/// A span in whole minutes where it has them, as a person reads it.
pub(crate) fn minutes(span: Duration) -> String {
    let seconds = span.as_secs();
    if seconds.is_multiple_of(60) {
        format!("{} min", seconds / 60)
    } else {
        format!("{seconds} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_under_the_slow_limit_is_refused() {
        let limits = Limits {
            eval_wait: Some(Duration::from_secs(10 * 60)),
            ..Limits::default()
        };
        let error = limits
            .check(Duration::from_secs(30 * 60))
            .expect_err("A wait shorter than the slow limit lands every slow eval unchecked");
        assert_eq!(
            error.to_string(),
            "The wait for an eval (10 min) must be longer than the slow limit (30 min)"
        );
    }

    #[test]
    fn a_wait_whose_double_misses_the_round_limit_is_refused() {
        let limits = Limits {
            eval_wait: Some(Duration::from_secs(12 * 60)),
            ..Limits::default()
        };
        assert!(limits.check(Duration::from_secs(10 * 60)).is_err());
        let limits = Limits {
            eval_wait: Some(Duration::from_secs(16 * 60)),
            ..Limits::default()
        };
        assert!(limits.check(Duration::from_secs(10 * 60)).is_ok());
    }

    #[test]
    fn the_default_wait_outlasts_the_default_slow_limit_and_no_wait_needs_none() {
        let slow = crate::evals::LocalSettings::default()
            .slow_limit
            .expect("the default has a slow limit");
        assert!(Limits::default().check(slow).is_ok());
        assert!(
            Limits {
                eval_wait: None,
                ..Limits::default()
            }
            .check(slow)
            .is_ok()
        );
        assert_eq!(
            Limits::default().round_wait(),
            Some(Duration::from_secs(90 * 60))
        );
    }

    #[test]
    fn a_span_reads_in_minutes_when_it_has_them() {
        assert_eq!(minutes(Duration::from_secs(45 * 60)), "45 min");
        assert_eq!(minutes(Duration::from_secs(90)), "90 s");
    }
}
