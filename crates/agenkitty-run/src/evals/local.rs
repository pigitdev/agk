//! Jobs run independently of whoever collects their answers. Each queue
//! waits for one of its own folders, held until the try is over.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use futures::future::{BoxFuture, select_all};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};
use tokio::time::Instant;

use super::checkout::{checkout, verify};
use super::process::{self, End};
use super::receipts::Receipts;
use super::{EnvironmentDigest, EvalJob, Evals, JobId, LocalSettings, Outcome, Queue, Receipt};

/// Runs trusted commands on this computer with Git and a Unix shell.
/// The host must authorize both the code and the commands. A slot keeps
/// work apart but doesn't confine a process.
pub struct LocalEvals {
    runner: Arc<Runner>,
    last: AtomicU64,
    jobs: Mutex<HashMap<JobId, Pending>>,
}

struct Pending {
    cancel: Option<oneshot::Sender<()>>,
    answer: watch::Receiver<Option<Result<Option<Receipt>, String>>>,
}

pub(crate) struct Slots {
    pub line: crate::Line,
    pub workspaces: Arc<dyn crate::Workspaces>,
    pub checker: Arc<dyn crate::Checker>,
}

struct Runner {
    slots: Option<Slots>,
    // Only equal jobs wait for each other. The next waiter sees the durable answer.
    running: Mutex<HashMap<String, std::sync::Weak<AsyncMutex<()>>>>,
    repo: PathBuf,
    logs: PathBuf,
    settings: LocalSettings,
    environment: EnvironmentDigest,
    receipts: AsyncMutex<Receipts>,
    fast: Pool,
    slow: Pool,
}

struct Pool {
    slots: Vec<AsyncMutex<PathBuf>>,
    limit: Duration,
}

impl Pool {
    fn new(root: &Path, name: &str, count: usize, limit: Duration) -> Self {
        let slots = (1..=count)
            .map(|n| AsyncMutex::new(root.join(format!("{name}-{n}"))))
            .collect();
        Self { slots, limit }
    }
}

impl LocalEvals {
    /// Open the host's dedicated folder for this repository. It holds
    /// receipts.jsonl, command logs and the slots. Only one service can
    /// use the folder at a time. Setup and checkout wait for the first job.
    pub fn open(repo: &Path, folder: &Path, settings: LocalSettings) -> Result<Self> {
        let repo = repo.canonicalize()?;
        let environment = settings.digest()?;
        fs::create_dir_all(folder)?;
        let folder = folder.canonicalize()?;
        let receipts = AsyncMutex::new(Receipts::open(&folder, &environment)?);
        let logs = folder.join("logs");
        fs::create_dir_all(&logs)?;
        let mut last = 0;
        for entry in fs::read_dir(&logs)? {
            if let Ok(n) = entry?.file_name().to_string_lossy().parse::<u64>() {
                last = last.max(n);
            }
        }
        let slots = folder.join("slots").join(&environment.0);
        fs::create_dir_all(&slots)?;
        ensure!(
            slots.canonicalize()? == slots,
            "The slot folder mustn't be a link"
        );
        Ok(Self {
            runner: Arc::new(Runner {
                slots: None,
                running: Mutex::default(),
                repo,
                logs,
                environment,
                receipts,
                fast: Pool::new(&slots, "fast", settings.fast_slots, settings.fast_limit),
                slow: Pool::new(&slots, "slow", settings.slow_slots, settings.slow_limit),
                settings,
            }),
            last: AtomicU64::new(last),
            jobs: Mutex::default(),
        })
    }

    pub(crate) fn for_run(slots: Slots, folder: &Path, round: bool) -> Result<Self> {
        let mut settings = slots.checker.settings();
        if round {
            // The slow round must be able to retry the exact commit that
            // exhausted a task's budget. This is a different runner limit.
            settings.slow_limit = settings
                .slow_limit
                .saturating_mul(2)
                .max(Duration::from_secs(1800));
        }
        let mut service = Self::open(&slots.line.workspace, folder, settings)?;
        Arc::get_mut(&mut service.runner)
            .context("Runner already shared")?
            .slots = Some(slots);
        Ok(service)
    }

    /// The digest this service requires when a job specifies one.
    pub fn environment(&self) -> &EnvironmentDigest {
        &self.runner.environment
    }

    /// Cancel outstanding jobs and discard uncollected answers. Once this
    /// returns the slots and receipt lock are free to open again. Dropping
    /// the service alone requests cancellation without waiting for it.
    pub async fn close(self) {
        let mut jobs = self
            .jobs
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        // Stop the whole queue before waiting for any one slot to empty.
        for pending in jobs.values_mut() {
            pending.cancel.take();
        }
        for mut pending in jobs.into_values() {
            let _ = pending.answer.changed().await;
        }
    }

    fn jobs(&self) -> MutexGuard<'_, HashMap<JobId, Pending>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Evals for LocalEvals {
    fn environment(&self) -> &EnvironmentDigest {
        self.environment()
    }

    fn submit(&self, job: EvalJob) -> BoxFuture<'_, Result<JobId>> {
        Box::pin(async move {
            ensure!(
                job.environment
                    .as_ref()
                    .is_none_or(|e| e == self.environment()),
                "This slot has different settings from the ones requested"
            );
            ensure!(
                job.commands
                    .iter()
                    .all(|c| !c.trim().is_empty() && !c.contains('\0')),
                "An eval needs nonempty shell commands"
            );
            verify(&self.runner.repo, &job).await?;
            let last = self
                .last
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .ok()
                .context("No more eval job numbers")?;
            let id = JobId(last + 1);
            let (send, cancel) = oneshot::channel();
            let (done, answer) = watch::channel(None);
            let runner = self.runner.clone();
            tokio::spawn(async move {
                let outcome = runner.run(id, job, cancel).await;
                // Both close and outcome rely on the job giving up its
                // share of the slots and receipt lock before it answers.
                drop(runner);
                let _ = done.send(Some(outcome.map_err(|error| format!("{error:#}"))));
            });
            self.jobs().insert(
                id,
                Pending {
                    cancel: Some(send),
                    answer,
                },
            );
            Ok(id)
        })
    }

    fn receipt(&self, job: JobId) -> BoxFuture<'_, Result<Option<Receipt>>> {
        Box::pin(async move {
            // Leave the job cancellable even while its caller is waiting.
            let mut answer = self
                .jobs()
                .get(&job)
                .context("Unknown eval job")?
                .answer
                .clone();
            let ready = answer.changed().await;
            self.jobs()
                .remove(&job)
                .context("Eval answer already collected")?;
            ready.context("The eval stopped without an answer")?;
            answer
                .borrow()
                .clone()
                .context("No eval answer")?
                .map_err(anyhow::Error::msg)
        })
    }

    fn cancel(&self, job: JobId) {
        if let Some(cancel) = self.jobs().get_mut(&job).and_then(|p| p.cancel.take()) {
            let _ = cancel.send(());
        }
    }
}

impl Runner {
    async fn run(
        &self,
        id: JobId,
        job: EvalJob,
        mut cancel: oneshot::Receiver<()>,
    ) -> Result<Option<Receipt>> {
        let key = serde_json::to_string(&(&job.commit, &job.commands, &job.reading))?;
        let lock = {
            let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            running.retain(|_, weak| weak.strong_count() > 0);
            let lock = running
                .get(&key)
                .and_then(std::sync::Weak::upgrade)
                .unwrap_or_default();
            running.insert(key, Arc::downgrade(&lock));
            lock
        };
        let _owner = tokio::select! {
            biased;
            _=&mut cancel=>return Ok(None),
            owner=lock.lock()=>owner,
        };
        let mut queue = {
            let receipts = self.receipts.lock().await;
            match receipts.find(&job, &self.environment) {
                Some(r) if r.final_answer() => return Ok(Some(r.clone())),
                Some(_) => Queue::Slow,
                None => receipts
                    .times
                    .queue(&job, &self.environment, self.fast.limit),
            }
        };
        loop {
            let (pool, name) = match queue {
                Queue::Fast => (&self.fast, "fast"),
                Queue::Slow => (&self.slow, "slow"),
            };
            let slots = pool.slots.iter().map(|slot| Box::pin(slot.lock()));
            #[cfg(test)]
            super::tests::cut("queued");
            let (slot, index, _) = tokio::select! {
                biased;
                _ = &mut cancel => return Ok(None),
                free = select_all(slots) => free,
            };
            let logs = self.logs.join(id.0.to_string()).join(name);
            fs::create_dir_all(&logs)?;
            let (outcome, elapsed, output) = if job.commands.is_empty() {
                (Outcome::Passed, Duration::ZERO, Vec::new())
            } else if let Some(host) = &self.slots {
                let index = match queue {
                    Queue::Fast => index,
                    Queue::Slow => index + self.fast.slots.len(),
                };
                host.commands(index, &job, &logs, pool.limit, &mut cancel)
                    .await?
            } else {
                if !self.prepare(&slot, &job, &logs, &mut cancel).await? {
                    return Ok(None);
                }
                #[cfg(test)]
                super::tests::cut("prepared");
                self.commands(&slot, &logs, &job.commands, pool.limit, &mut cancel)
                    .await?
            };
            if outcome == Outcome::Cancelled {
                return Ok(None);
            }
            let receipt = Receipt {
                job: id,
                reading: job.reading.clone(),
                settings: Some(self.settings.public()),
                commit: job.commit.clone(),
                tree: job.tree.clone(),
                commands: job.commands.clone(),
                environment: self.environment.clone(),
                queue,
                elapsed,
                logs: output,
                outcome,
            };
            #[cfg(test)]
            super::tests::cut("ran");
            self.receipts.lock().await.add(&receipt).await?;
            #[cfg(test)]
            super::tests::cut("recorded");
            if queue != Queue::Fast || !matches!(receipt.outcome, Outcome::TimedOut { .. }) {
                return Ok(Some(receipt));
            }
            queue = Queue::Slow;
        }
    }

    /// Return false if the host stopped the job during setup.
    async fn prepare(
        &self,
        slot: &Path,
        job: &EvalJob,
        logs: &Path,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<bool> {
        checkout(&self.repo, slot, job, &self.settings).await?;
        let ready = slot.join(".git/agk-ready");
        if let Some(setup) = &self.settings.setup
            && !ready.try_exists()?
        {
            let log = logs.join("setup.log");
            let deadline = Instant::now()
                .checked_add(self.slow.limit)
                .context("Invalid setup deadline")?;
            match process::run(slot, &self.settings, setup, &log, deadline, cancel).await? {
                End::Cancelled => return Ok(false),
                End::TimedOut => bail!("Slot setup timed out. See {}", log.display()),
                End::Exit(status) => ensure!(
                    status.success(),
                    "Slot setup failed ({status}). See {}",
                    log.display()
                ),
            }
            // Setup may have written into the source tree. Keep only
            // the same folders we would keep on a later try.
            checkout(&self.repo, slot, job, &self.settings).await?;
            fs::write(ready, b"")?;
        }
        Ok(true)
    }

    async fn commands(
        &self,
        slot: &Path,
        logs: &Path,
        commands: &[String],
        limit: Duration,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<(Outcome, Duration, Vec<PathBuf>)> {
        let mut output = Vec::new();
        let start = Instant::now();
        let deadline = start.checked_add(limit).context("Invalid eval deadline")?;
        for (i, command) in commands.iter().enumerate() {
            let log = logs.join(format!("{}.log", i + 1));
            let end = process::run(slot, &self.settings, command, &log, deadline, cancel).await?;
            let elapsed = start.elapsed();
            output.push(log.clone());
            let outcome = match end {
                End::Cancelled => Outcome::Cancelled,
                End::Exit(status) if !status.success() => Outcome::Failed {
                    command: command.clone(),
                    ending: status.to_string(),
                    log,
                },
                End::Exit(_) if elapsed < limit => continue,
                End::TimedOut | End::Exit(_) => Outcome::TimedOut {
                    command: command.clone(),
                    after: elapsed,
                    log,
                },
            };
            return Ok((outcome, elapsed, output));
        }
        Ok((Outcome::Passed, start.elapsed(), output))
    }
}

impl Slots {
    async fn commands(
        &self,
        index: usize,
        job: &EvalJob,
        logs: &Path,
        limit: Duration,
        cancel: &mut oneshot::Receiver<()>,
    ) -> Result<(Outcome, Duration, Vec<PathBuf>)> {
        let place = self
            .workspaces
            .batches()
            .context("No evaluator slots")?
            .evaluator(&self.line, index, &job.commit)
            .await?;
        let mut output = Vec::new();
        let start = Instant::now();
        for (i, command) in job.commands.iter().enumerate() {
            let log = logs.join(format!("{}.log", i + 1));
            let check = crate::CheckJob {
                command,
                workspace: &self.line.workspace,
                worktree: &place.folder,
                cwd: &place.root,
                log: &log,
            };
            let answer = tokio::select! {
                biased;
                _= &mut *cancel =>return Ok((Outcome::Cancelled,start.elapsed(),output)),
                result=self.checker.within(check,limit.saturating_sub(start.elapsed()))=>result?,
            };
            output.push(log.clone());
            let elapsed = start.elapsed();
            let outcome = match answer {
                Some(r) if !r.passed => Outcome::Failed {
                    command: command.clone(),
                    ending: r.ending,
                    log,
                },
                Some(_) if elapsed < limit => continue,
                _ => Outcome::TimedOut {
                    command: command.clone(),
                    after: elapsed,
                    log,
                },
            };
            return Ok((outcome, elapsed, output));
        }
        Ok((Outcome::Passed, start.elapsed(), output))
    }
}
