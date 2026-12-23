use std::collections::HashMap;
use std::time::Duration;

use super::{EnvironmentDigest, EvalJob, Queue};

/// How long each eval has taken in each environment, across trees.
#[derive(Default)]
pub struct Measurements {
    times: HashMap<EnvironmentDigest, HashMap<Vec<String>, Vec<Duration>>>,
}

impl Measurements {
    /// Count one try. A reused receipt adds no time.
    pub fn record(&mut self, commands: &[String], environment: &EnvironmentDigest, time: Duration) {
        self.times
            .entry(environment.clone())
            .or_default()
            .entry(commands.to_vec())
            .or_default()
            .push(time);
    }

    /// The shortest time in which at least 95 percent of the tries
    /// finished. With fewer than twenty tries this is the longest one.
    pub fn p95(&self, commands: &[String], environment: &EnvironmentDigest) -> Option<Duration> {
        let mut times = self.times.get(environment)?.get(commands)?.clone();
        let rank = times.len() - times.len() / 20;
        Some(*times.select_nth_unstable(rank - 1).1)
    }

    /// New evals and those strictly under the fast limit can go fast.
    /// The runner supplies its actual digest even if the job left it open.
    pub fn queue(
        &self,
        job: &EvalJob,
        environment: &EnvironmentDigest,
        fast_limit: Duration,
    ) -> Queue {
        if !job.needs_build
            && self
                .p95(&job.commands, environment)
                .is_none_or(|time| time < fast_limit)
        {
            Queue::Fast
        } else {
            Queue::Slow
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_eval_starts_fast_and_moves_with_its_measured_time() {
        let mut job = EvalJob {
            commit: "one".into(),
            tree: "first".into(),
            commands: vec!["echo one".into(), "echo two".into()],
            reading: vec![],
            environment: None,
            needs_build: false,
        };
        let env = EnvironmentDigest("one".into());
        let limit = Duration::from_secs(10);
        let mut times = Measurements::default();
        assert_eq!(times.queue(&job, &env, limit), Queue::Fast);
        times.record(&job.commands, &env, limit);
        for _ in 0..18 {
            times.record(&job.commands, &env, Duration::from_secs(1));
        }
        assert_eq!(times.queue(&job, &env, limit), Queue::Slow);
        times.record(&job.commands, &env, Duration::from_secs(1));
        job.tree = "second".into();
        job.commit = "two".into();
        assert_eq!(times.queue(&job, &env, limit), Queue::Fast);
        assert_eq!(
            times.p95(&job.commands, &EnvironmentDigest("two".into())),
            None
        );
        job.needs_build = true;
        assert_eq!(times.queue(&job, &env, limit), Queue::Slow);
        job.needs_build = false;
        job.commands.reverse();
        assert_eq!(times.queue(&job, &env, limit), Queue::Fast);
    }
}
