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

use super::checkout::{checkout, git_folder, own_file, tracked, verify};
use super::process::{self, End};
use super::receipts::Receipts;
use super::{
    EnvironmentDigest, EvalJob, EvalProgress, Evals, JobId, LocalSettings, Outcome, Queue, Receipt,
};

/// Runs trusted commands on this computer with Git and a Unix shell.
/// The host must authorize both the code and the commands. A slot keeps
/// work apart but doesn't confine a process.
pub struct LocalEvals {
    runner: Arc<Runner>,
    last: AtomicU64,
    jobs: Mutex<HashMap<JobId, Pending>>,
}

struct Pending {
    progress: watch::Receiver<EvalProgress>,
    cancel: Option<oneshot::Sender<()>>,
    answer: watch::Receiver<Option<Result<Option<Receipt>, String>>>,
}

pub(crate) struct Slots {
    pub line: crate::Line,
    pub workspaces: Arc<dyn crate::Workspaces>,
    pub checker: Arc<dyn crate::Checker>,
}

/// What runs a job's commands.
enum Host {
    /// A shell of the service's own, with the person's full permissions.
    Shell,
    /// The run's checker, in folders the run's workspaces make.
    Run(Slots),
    /// A checker, in the service's own slots.
    Checker {
        checker: Arc<dyn crate::Checker>,
        workspace: PathBuf,
        /// The workspace's folder inside the repository.
        prefix: PathBuf,
    },
}

struct Runner {
    host: Host,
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
    limit: Option<Duration>,
}

impl Pool {
    fn new(root: &Path, name: &str, count: usize, limit: Option<Duration>) -> Self {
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
        let environment = settings.digest()?;
        Self::with_host(repo, folder, settings, environment, Host::Shell)
    }

    /// Like [`open`](Self::open), with each command run by `checker` in the
    /// workspace's folder of a slot. The service's slots are its own clones,
    /// and what `checker` confines a command to is all it can write.
    pub async fn with_checker(
        workspace: &Path,
        folder: &Path,
        settings: LocalSettings,
        checker: Arc<dyn crate::Checker>,
    ) -> Result<Self> {
        ensure!(
            settings.setup.is_none() && settings.environment.is_empty(),
            "The checker gives its commands their environment"
        );
        let (repo, prefix) = crate::git::locate(workspace).await?;
        let host = serde_json::to_string(&(checker.identity(workspace)?, &prefix))?;
        let environment = settings.digest_with(&host)?;
        let host = Host::Checker {
            checker,
            workspace: workspace.to_path_buf(),
            prefix,
        };
        Self::with_host(&repo, folder, settings, environment, host)
    }

    fn with_host(
        repo: &Path,
        folder: &Path,
        settings: LocalSettings,
        environment: EnvironmentDigest,
        host: Host,
    ) -> Result<Self> {
        let repo = repo.canonicalize()?;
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
                host,
                running: Mutex::default(),
                repo,
                logs,
                environment,
                receipts,
                fast: Pool::new(
                    &slots,
                    "fast",
                    settings.fast_slots,
                    Some(settings.fast_limit),
                ),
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
            // A different runner limit from a task's.
            settings.slow_limit = settings.slow_limit.map(super::settings::round_limit);
        }
        let environment = settings.digest()?;
        let repo = slots.line.workspace.clone();
        Self::with_host(&repo, folder, settings, environment, Host::Run(slots))
    }

    /// Remove the slots kept in `folder`, of any settings. The receipts and
    /// logs stay. No service may have the folder open.
    pub fn remove_slots(folder: &Path) -> Result<()> {
        super::checkout::remove(&folder.join("slots"))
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
            let (tell, progress) = watch::channel(EvalProgress::default());
            let runner = self.runner.clone();
            tokio::spawn(async move {
                let outcome = runner.run(id, job, cancel, &tell).await;
                // Both close and outcome rely on the job giving up its
                // share of the slots and receipt lock before it answers.
                drop(runner);
                let _ = done.send(Some(outcome.map_err(|error| format!("{error:#}"))));
            });
            self.jobs().insert(
                id,
                Pending {
                    progress,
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

    fn slow_limit(&self) -> Option<Duration> {
        self.runner.slow.limit
    }

    fn progress(&self, job: JobId) -> Option<watch::Receiver<EvalProgress>> {
        self.jobs()
            .get(&job)
            .map(|pending| pending.progress.clone())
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
        progress: &watch::Sender<EvalProgress>,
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
                    .queue(&job, &self.environment, self.settings.fast_limit),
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
            } else {
                let mut attempt = Try {
                    job: &job,
                    logs: &logs,
                    limit: pool.limit,
                    cancel: &mut cancel,
                    progress,
                };
                match &self.host {
                    Host::Run(slots) => {
                        let index = match queue {
                            Queue::Fast => index,
                            Queue::Slow => index + self.fast.slots.len(),
                        };
                        let place = slots
                            .workspaces
                            .batches()
                            .context("No evaluator slots")?
                            .evaluator(&slots.line, index, &job.commit)
                            .await?;
                        attempt
                            .check(&*slots.checker, &slots.line.workspace, &place)
                            .await?
                    }
                    Host::Checker {
                        checker,
                        workspace,
                        prefix,
                    } => {
                        let place = self.place(&slot, prefix, &job).await?;
                        attempt.check(&**checker, workspace, &place).await?
                    }
                    Host::Shell => {
                        if !self.prepare(&slot, &mut attempt).await? {
                            return Ok(None);
                        }
                        #[cfg(test)]
                        super::tests::cut("prepared");
                        attempt.shell(&slot, &self.settings).await?
                    }
                }
            };
            progress.send_replace(EvalProgress::Queued);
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

    /// The slot at the job's commit, for a checker to run commands in. It
    /// keeps its folders at the repository's root and in the workspace's
    /// folder, except those the commit has files in.
    async fn place(&self, slot: &Path, prefix: &Path, job: &EvalJob) -> Result<crate::Workspace> {
        let mut kept = self.settings.keep.clone();
        if !prefix.as_os_str().is_empty() {
            for folder in &self.settings.keep {
                let path = prefix.join(folder);
                kept.push(
                    path.to_str()
                        .context("An eval path isn't UTF-8")?
                        .to_owned(),
                );
            }
        }
        let tracked = tracked(&self.repo, &job.commit, &kept).await?;
        kept.retain(|folder| !tracked.contains(folder));
        checkout(&self.repo, slot, job, &kept).await?;
        let root = slot.join(prefix);
        ensure!(
            root.canonicalize().is_ok_and(|root| root.starts_with(slot)),
            "The commit has no {}",
            prefix.display()
        );
        Ok(crate::Workspace {
            folder: slot.to_path_buf(),
            root,
        })
    }

    /// Return false if the host stopped the job during setup.
    async fn prepare(&self, slot: &Path, attempt: &mut Try<'_>) -> Result<bool> {
        let job = attempt.job;
        let keep = &self.settings.keep;
        ensure!(
            tracked(&self.repo, &job.commit, keep).await?.is_empty(),
            "The candidate tracks a kept folder"
        );
        checkout(&self.repo, slot, job, keep).await?;
        let ready = own_file(&git_folder(slot), "ready")?;
        if let Some(setup) = &self.settings.setup
            && !ready.try_exists()?
        {
            let log = attempt.logs.join("setup.log");
            let deadline = deadline(Instant::now(), self.slow.limit)?;
            let end = process::run(slot, &self.settings, setup, &log, deadline, attempt.cancel);
            match end.await? {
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
            checkout(&self.repo, slot, job, keep).await?;
            fs::write(ready, b"")?;
        }
        Ok(true)
    }
}

fn deadline(start: Instant, limit: Option<Duration>) -> Result<Option<Instant>> {
    limit
        .map(|limit| start.checked_add(limit).context("Invalid eval deadline"))
        .transpose()
}

/// One try at a job's commands, in a slot that is ready.
struct Try<'a> {
    job: &'a EvalJob,
    logs: &'a Path,
    limit: Option<Duration>,
    cancel: &'a mut oneshot::Receiver<()>,
    progress: &'a watch::Sender<EvalProgress>,
}

type Tried = (Outcome, Duration, Vec<PathBuf>);

impl Try<'_> {
    /// Where the next command's output goes.
    fn log(&self, index: usize) -> PathBuf {
        let log = self.logs.join(format!("{}.log", index + 1));
        self.progress
            .send_replace(EvalProgress::Running { log: log.clone() });
        log
    }

    fn within(&self, elapsed: Duration) -> bool {
        self.limit.is_none_or(|limit| elapsed < limit)
    }

    /// Run the commands in a shell of the service's own.
    async fn shell(&mut self, slot: &Path, settings: &LocalSettings) -> Result<Tried> {
        let mut output = Vec::new();
        let start = Instant::now();
        let deadline = deadline(start, self.limit)?;
        for (index, command) in self.job.commands.iter().enumerate() {
            let log = self.log(index);
            let end = process::run(slot, settings, command, &log, deadline, self.cancel).await?;
            let elapsed = start.elapsed();
            output.push(log.clone());
            let outcome = match end {
                End::Cancelled => Outcome::Cancelled,
                End::Exit(status) if !status.success() => Outcome::Failed {
                    command: command.clone(),
                    ending: status.to_string(),
                    log,
                },
                End::Exit(_) if self.within(elapsed) => continue,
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

    /// Run the commands with `checker`, in `place`.
    async fn check(
        &mut self,
        checker: &dyn crate::Checker,
        workspace: &Path,
        place: &crate::Workspace,
    ) -> Result<Tried> {
        let mut output = Vec::new();
        let start = Instant::now();
        for (index, command) in self.job.commands.iter().enumerate() {
            let log = self.log(index);
            let check = crate::CheckJob {
                command,
                workspace,
                worktree: &place.folder,
                cwd: &place.root,
                log: &log,
            };
            let left = self
                .limit
                .map(|limit| limit.saturating_sub(start.elapsed()));
            let answer = tokio::select! {
                biased;
                _ = &mut *self.cancel => {
                    return Ok((Outcome::Cancelled, start.elapsed(), output));
                }
                answer = checker.bounded(check, left) => answer?,
            };
            output.push(log.clone());
            let elapsed = start.elapsed();
            let outcome = match answer {
                Some(run) if !run.passed => Outcome::Failed {
                    command: command.clone(),
                    ending: run.ending,
                    log,
                },
                Some(_) if self.within(elapsed) => continue,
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
