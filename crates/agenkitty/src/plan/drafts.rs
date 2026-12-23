//! Plan drafts that run apart from the session that asked for them.
//!
//! A draft is saved before it starts, and its record goes once the plan is
//! written. A draft cut off by Snout closing or crashing therefore carries on
//! the next time Snout opens a session in the workspace, on the same thread,
//! so what the coordinator read before is kept. A failed draft keeps its
//! record until it runs again or is let go.
//!
//! Drafts run on tasks of their own, so closing or switching the session that
//! asked for one doesn't stop it, and every connection hears how it ends. Its
//! thread belongs to that session and its start and end are written to that
//! session's log, so the session shows the draft when it is opened again.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agenkitty_core::{SessionEvent, SessionEventKind, SessionSourceRef};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::draft::{DraftRequest, DraftedPlan, run_draft};
use crate::supervisor::FrameworkRunner;

/// The payload key a draft's events carry in its session's log.
pub(crate) const EVENT_KEY: &str = "plan_draft";

/// One saved draft.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct DraftRecord {
    /// The draft's thread, which also names the draft.
    pub id: String,
    pub request: DraftRequest,
    pub started_at_ms: u64,
    /// Why the last run failed. A draft without one is still drafting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DraftRecord {
    /// The draft's state as clients see it.
    pub(crate) fn status(&self) -> Value {
        let mut status = json!({
            "draftId": self.id,
            "sessionId": self.request.session_id,
            "workspace": self.request.workspace,
            "prompt": self.request.prompt,
            "startedAtMs": self.started_at_ms,
            "state": "drafting",
        });
        if let Some(error) = &self.error {
            status["state"] = json!("failed");
            status["error"] = json!(error);
        }
        status
    }

    fn drafted(&self, drafted: &DraftedPlan) -> Value {
        let mut status = self.status();
        status["state"] = json!("drafted");
        status["result"] = json!({
            "slug": drafted.slug,
            "title": drafted.title,
            "path": drafted.markdown_rel_path,
            "scriptPath": drafted.script_rel_path,
            "taskCount": drafted.plan.task_count(),
            "groupCount": drafted.plan.group_count(),
            "openQuestionCount": drafted.plan.open_questions.len(),
        });
        status
    }

    /// The event that marks the draft's start in its session's log.
    pub(crate) fn started_event(&self) -> SessionEvent {
        let mut event = SessionEvent::new(SessionEventKind::SubagentStarted, self.started_at_ms);
        event.source_refs.push(SessionSourceRef::Thread {
            thread_id: self.id.clone(),
        });
        event.payload =
            Some(json!({EVENT_KEY: {"draftId": self.id, "prompt": self.request.prompt}}));
        event
    }

    fn finished_event(&self, status: &Value) -> SessionEvent {
        let mut event = SessionEvent::new(SessionEventKind::SubagentFinished, now_ms());
        event.source_refs.push(SessionSourceRef::Thread {
            thread_id: self.id.clone(),
        });
        event.payload = Some(json!({EVENT_KEY: status}));
        event
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// A draft id names files here, so only a thread id's characters are taken.
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// Saved drafts of one workspace, a JSON file each.
#[derive(Clone, Debug)]
pub(crate) struct DraftStore {
    dir: PathBuf,
    /// Where a finished draft is trusted, being Snout's own.
    trust: Option<super::PlanTrust>,
}

impl DraftStore {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir, trust: None }
    }

    /// Trust each plan drafted here as it is written.
    pub(crate) fn with_trust(mut self, trust: Option<super::PlanTrust>) -> Self {
        self.trust = trust;
        self
    }

    fn path(&self, id: &str, extension: &str) -> Result<PathBuf> {
        ensure!(valid_id(id), "Unknown plan draft");
        Ok(self.dir.join(format!("{id}.{extension}")))
    }

    pub(crate) fn save(&self, record: &DraftRecord) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("Could not create {}", self.dir.display()))?;
        let path = self.path(&record.id, "json")?;
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(&serde_json::to_vec_pretty(record)?)?;
        file.persist(&path)
            .with_context(|| format!("Could not save {}", path.display()))?;
        Ok(())
    }

    pub(crate) fn load(&self, id: &str) -> Result<Option<DraftRecord>> {
        match fs::read(self.path(id, "json")?) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn remove(&self, id: &str) -> Result<()> {
        for extension in ["json", "lock"] {
            match fs::remove_file(self.path(id, extension)?) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Every saved draft, oldest first. A record that can't be read is left
    /// out rather than failing the rest.
    pub(crate) fn list(&self) -> Vec<DraftRecord> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut records: Vec<DraftRecord> = entries
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                (path.extension()? == "json")
                    .then(|| fs::read(&path).ok())
                    .flatten()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            })
            .collect();
        records.sort_by(|left, right| {
            left.started_at_ms
                .cmp(&right.started_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });
        records
    }

    /// Hold the draft for as long as the file lives, or `None` when another
    /// Snout holds it. The operating system lets go when Snout ends, however it
    /// ends.
    fn lock(&self, id: &str) -> Result<Option<File>> {
        fs::create_dir_all(&self.dir)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.path(id, "lock")?)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

/// The drafts running in this Snout, shared by all its connections.
#[derive(Clone, Default)]
pub(crate) struct PlanDrafts {
    hub: Arc<Mutex<Hub>>,
}

#[derive(Default)]
struct Hub {
    running: HashSet<String>,
    /// The locks of drafts this Snout took and that wait, failed, for a
    /// retry. They are kept rather than taken again: a child process forked
    /// at that moment would hold a dropped lock until it starts its program.
    held: HashMap<String, File>,
    listeners: Vec<UnboundedSender<Value>>,
}

impl std::fmt::Debug for PlanDrafts {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PlanDrafts").finish_non_exhaustive()
    }
}

impl PlanDrafts {
    /// Hear every draft's status from now on.
    pub(crate) fn listen(&self) -> UnboundedReceiver<Value> {
        let (sender, receiver) = unbounded_channel();
        if let Ok(mut hub) = self.hub.lock() {
            hub.listeners.push(sender);
        }
        receiver
    }

    fn tell(&self, status: &Value) {
        if let Ok(mut hub) = self.hub.lock() {
            hub.listeners
                .retain(|listener| listener.send(status.clone()).is_ok());
        }
    }

    pub(crate) fn is_running(&self, id: &str) -> bool {
        self.hub.lock().is_ok_and(|hub| hub.running.contains(id))
    }

    /// The draft's lock: the one this Snout keeps, or a new one unless
    /// another Snout holds it.
    fn take_lock(&self, store: &DraftStore, id: &str) -> Option<File> {
        if let Some(lock) = self.hub.lock().ok()?.held.remove(id) {
            return Some(lock);
        }
        store.lock(id).ok()?
    }

    fn keep_lock(&self, id: &str, lock: File) {
        if let Ok(mut hub) = self.hub.lock() {
            hub.held.insert(id.to_owned(), lock);
        }
    }

    /// Let go of the draft `id` for good, unless it runs, here or in
    /// another Snout. Returns whether it went.
    pub(crate) fn dismiss(&self, store: &DraftStore, id: &str) -> Result<bool> {
        if self.is_running(id) {
            return Ok(false);
        }
        let Some(lock) = self.take_lock(store, id) else {
            return Ok(false);
        };
        let removed = store.remove(id);
        drop(lock);
        removed.map(|()| true)
    }

    /// Run the saved draft `id` on a task of its own, unless it runs
    /// already, here or in another Snout. A failed draft runs only when
    /// `retry` says to. Returns the draft as it starts, or `None` when it
    /// doesn't. How it goes reaches every listener, and its end is written to
    /// the log of the session that asked for it.
    pub(crate) fn run(
        &self,
        runner: FrameworkRunner,
        store: DraftStore,
        id: &str,
        retry: bool,
    ) -> Option<DraftRecord> {
        if self.is_running(id) {
            return None;
        }
        let lock = self.take_lock(&store, id)?;
        // Read it again under the lock: another Snout may have finished it.
        let Ok(Some(mut record)) = store.load(id) else {
            return None;
        };
        if record.error.is_some() && !retry {
            self.keep_lock(id, lock);
            return None;
        }
        if !self.hub.lock().ok()?.running.insert(record.id.clone()) {
            return None;
        }
        if record.error.take().is_some() {
            let _ = store.save(&record);
        }
        let started = record.clone();
        self.tell(&record.status());
        let drafts = self.clone();
        tokio::spawn(async move {
            let outcome = run_draft(runner.clone(), &record.request, &record.id).await;
            let status = match outcome {
                Ok(drafted) => {
                    // A plan that can't be trusted now only asks the person
                    // to hold s before it starts.
                    if let Some(trust) = &store.trust {
                        let _ = trust.trust(&record.request.workspace, &drafted.slug);
                    }
                    let status = record.drafted(&drafted);
                    let _ = store.remove(&record.id);
                    drop(lock);
                    status
                }
                Err(error) => {
                    record.error = Some(crate::tools::session::redact_text(&format!("{error:#}")));
                    let _ = store.save(&record);
                    drafts.keep_lock(&record.id, lock);
                    record.status()
                }
            };
            if let Some(parent) = record.request.session_id.as_deref() {
                let _ = runner
                    .append_session_event(parent, record.finished_event(&status))
                    .await;
            }
            if let Ok(mut hub) = drafts.hub.lock() {
                hub.running.remove(&record.id);
            }
            drafts.tell(&status);
        });
        Some(started)
    }
}

/// Where a workspace's drafts are saved, beside its sessions.
pub(crate) fn draft_dir(session_root: &Path) -> PathBuf {
    session_root.join("plan-drafts")
}

#[cfg(test)]
mod tests;
