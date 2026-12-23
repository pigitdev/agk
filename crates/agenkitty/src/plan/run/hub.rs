//! The plan runs going in this agk. They run apart from any connection:
//! each connection hears how all of them go, and any can pause or stop one,
//! answer its cards, or delete a plan that isn't running.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use agenkitty_core::plan::{PLANS_DIR, PlanRunStatus};
use anyhow::{Result, bail};
use tokio::sync::mpsc;

use super::delete::{self, Deleted};
use super::engine::{PlanRun, RunControl, RunHost, RunLock, RunRequest};
use super::machines::PlanMachines;
use agenkitty_run::RunWatcher;

#[derive(Clone, Default)]
pub(crate) struct PlanRuns(Arc<Mutex<Hub>>);

#[derive(Default)]
struct Hub {
    running: HashMap<PathBuf, RunControl>,
    /// Locks of runs that ended here, kept so carrying one on in this agk
    /// never races a child process that still holds the file for a moment.
    held: HashMap<PathBuf, RunLock>,
    statuses: HashMap<PathBuf, PlanRunStatus>,
    listeners: Vec<mpsc::UnboundedSender<PlanRunStatus>>,
}

impl std::fmt::Debug for PlanRuns {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PlanRuns")
    }
}

fn key(workspace: &Path, slug: &str) -> PathBuf {
    workspace.join(PLANS_DIR).join(slug)
}

impl PlanRuns {
    fn hub(&self) -> MutexGuard<'_, Hub> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Hear every run's state from now on.
    pub(crate) fn listen(&self) -> mpsc::UnboundedReceiver<PlanRunStatus> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.hub().listeners.push(sender);
        receiver
    }

    pub(crate) fn is_running(&self, workspace: &Path, slug: &str) -> bool {
        self.hub().running.contains_key(&key(workspace, slug))
    }

    /// The last state this agk knows of the run.
    pub(crate) fn status(&self, workspace: &Path, slug: &str) -> Option<PlanRunStatus> {
        self.hub().statuses.get(&key(workspace, slug)).cloned()
    }

    pub(crate) fn control(&self, workspace: &Path, slug: &str) -> Option<RunControl> {
        self.hub().running.get(&key(workspace, slug)).cloned()
    }

    /// Start the plan, or carry it on from its log. `host` gives the run
    /// what it runs with, told how to report.
    pub(crate) fn start(
        &self,
        request: RunRequest,
        host: impl FnOnce(Arc<dyn RunWatcher>) -> RunHost,
    ) -> Result<()> {
        let key = key(&request.workspace, &request.slug);
        let mut hub = self.hub();
        if hub.running.contains_key(&key) {
            bail!("This plan is running already");
        }
        let lock = match hub.held.remove(&key) {
            Some(lock) => lock,
            None => RunLock::take(&request.workspace, &request.slug)?,
        };
        let watcher = Arc::new(Watcher {
            runs: self.clone(),
            key: key.clone(),
        });
        let (run, control) = PlanRun::new(request, host(watcher), lock)?;
        hub.running.insert(key.clone(), control);
        drop(hub);
        let runs = self.clone();
        tokio::spawn(async move {
            let (_, lock) = run.run().await;
            let mut hub = runs.hub();
            hub.running.remove(&key);
            hub.held.insert(key, lock);
        });
        Ok(())
    }

    /// Delete the plan `slug` of `workspace`, unless a run has it, with the
    /// folder it left on each of `machines`.
    pub(crate) async fn delete(
        &self,
        workspace: &Path,
        slug: &str,
        machines: Option<&PlanMachines>,
        worktrees: Option<&Path>,
    ) -> Result<Deleted> {
        let key = key(workspace, slug);
        let lock = {
            let mut hub = self.hub();
            if hub.running.contains_key(&key) {
                bail!("This plan is running; stop it first");
            }
            match hub.held.remove(&key) {
                Some(lock) => lock,
                None => RunLock::take(workspace, slug)?,
            }
        };
        let deleted = delete::delete(workspace, slug, machines, worktrees, lock).await?;
        self.hub().statuses.remove(&key);
        Ok(deleted)
    }

    fn tell(&self, key: &Path, status: &PlanRunStatus) {
        let mut hub = self.hub();
        hub.statuses.insert(key.to_path_buf(), status.clone());
        hub.listeners
            .retain(|listener| listener.send(status.clone()).is_ok());
    }
}

struct Watcher {
    runs: PlanRuns,
    key: PathBuf,
}

impl RunWatcher for Watcher {
    fn status(&self, status: &PlanRunStatus) {
        self.runs.tell(&self.key, status);
    }
}
