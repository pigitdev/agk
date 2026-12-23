//! The ships of this Snout. They go on apart from any connection: each
//! connection hears how all of them go.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use agenkitty_core::ship::{ShipCommit, ShipReport, ShipState, ShipStatus};
use agenkitty_run::git::{self, git, git_remote};
use anyhow::{Context as _, Result, bail};
use tokio::sync::mpsc;

use super::forge::Gh;
use super::push::Destination;
use super::store::{Record, Store};
use super::watch::{Ship, ShipHost, ShipSession};

/// A branch that a call of `ship` pushed.
#[derive(Clone, Debug)]
pub(crate) struct Pushed {
    pub report: ShipReport,
    pub head: String,
    pub commits: Vec<ShipCommit>,
    pub destination: Destination,
    pub before: Vec<String>,
}

#[derive(Clone, Default)]
pub(crate) struct Ships(Arc<Mutex<Hub>>);

#[derive(Default)]
struct Hub {
    store: Option<Store>,
    /// Pushed by the tool, and not yet watched.
    pushed: HashMap<(PathBuf, String), Pushed>,
    running: HashMap<(PathBuf, String), Arc<Ship>>,
    listeners: Vec<mpsc::UnboundedSender<ShipStatus>>,
}

impl std::fmt::Debug for Ships {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Ships")
    }
}

impl Ships {
    fn hub(&self) -> MutexGuard<'_, Hub> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep ships in `dir`, a folder of the user's own.
    pub(crate) fn kept_in(&self, dir: PathBuf) {
        self.hub().store = Some(Store::new(dir));
    }

    /// Hear every ship's state from now on.
    pub(crate) fn listen(&self) -> mpsc::UnboundedReceiver<ShipStatus> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.hub().listeners.push(sender);
        receiver
    }

    pub(super) fn tell(&self, status: &ShipStatus) {
        self.hub()
            .listeners
            .retain(|listener| listener.send(status.clone()).is_ok());
    }

    /// The tool pushed a branch. Whoever holds the session watches it next.
    pub(crate) fn pushed(&self, workspace: &Path, pushed: Pushed) {
        let key = (workspace.to_path_buf(), pushed.report.branch.clone());
        self.hub().pushed.insert(key, pushed);
    }

    fn store(&self) -> Result<Store> {
        self.hub()
            .store
            .clone()
            .context("Snout has no folder of its own to keep ships in")
    }

    fn running(&self, workspace: &Path, id: &str) -> Option<Arc<Ship>> {
        self.hub()
            .running
            .get(&(workspace.to_path_buf(), id.to_owned()))
            .cloned()
    }

    /// Review and watch the branch the tool pushed. A ship that branch has
    /// already takes the new commits in.
    pub(crate) fn start(
        &self,
        workspace: &Path,
        branch: &str,
        session: ShipSession,
        host: ShipHost,
    ) -> Result<()> {
        let Some(pushed) = self
            .hub()
            .pushed
            .remove(&(workspace.to_path_buf(), branch.to_owned()))
        else {
            bail!("`{branch}` wasn't pushed by ship");
        };
        let store = self.store()?;
        let id = Store::id(branch);
        if let Some(ship) = self.running(workspace, &id) {
            // It reads the branch from the remote before each step.
            ship.change(|record| {
                record.head = pushed.head;
                record.status.commits = oldest_first(pushed.commits);
                record.destination = pushed.destination;
                record.before = pushed.before;
                record.reviewed = false;
            });
            ship.wake();
            return Ok(());
        }
        let report = pushed.report;
        // One that was watched before keeps what it dealt with.
        let earlier = store
            .load(workspace, &id)
            .ok()
            .flatten()
            .filter(|record| record.status.pull_request == report.pull_request);
        let record = Record {
            status: ShipStatus {
                id,
                workspace: workspace.display().to_string(),
                branch: report.branch,
                base: report.base.unwrap_or_default(),
                title: report.title,
                body: report.body,
                state: ShipState::Reviewing,
                pull_request: report.pull_request,
                doing: None,
                ready: false,
                reader: None,
                findings: Vec::new(),
                checks: Vec::new(),
                remarks: Vec::new(),
                commits: oldest_first(pushed.commits),
                cards: Vec::new(),
                log: Vec::new(),
                cost: Default::default(),
                started_at: now(),
                ended_at: None,
                merged_by: None,
                error: None,
                note: report.note,
            },
            head: pushed.head,
            destination: pushed.destination,
            before: pushed.before,
            session: session.id,
            model: session.model,
            effort: session.effort,
            profile: session.profile,
            reviewed: false,
            skip_earlier: report.already_open && earlier.is_none(),
            handled: earlier.map(|record| record.handled).unwrap_or_default(),
            fixes: Default::default(),
            sent_back: Vec::new(),
            thread: None,
            spent: Default::default(),
        };
        self.run(store, record, host)
    }

    /// Say that the branch the tool pushed isn't watched, and why.
    pub(crate) fn refused(&self, workspace: &Path, branch: &str, error: &anyhow::Error) {
        let status = ShipStatus {
            id: Store::id(branch),
            workspace: workspace.display().to_string(),
            branch: branch.to_owned(),
            base: String::new(),
            title: String::new(),
            body: String::new(),
            state: ShipState::Failed,
            pull_request: None,
            doing: None,
            ready: false,
            reader: None,
            findings: Vec::new(),
            checks: Vec::new(),
            remarks: Vec::new(),
            commits: Vec::new(),
            cards: Vec::new(),
            log: Vec::new(),
            cost: Default::default(),
            started_at: now(),
            ended_at: None,
            merged_by: None,
            error: Some(format!("It is pushed, and Snout can't watch it: {error:#}")),
            note: None,
        };
        self.tell(&status);
    }

    fn run(&self, store: Store, record: Record, host: ShipHost) -> Result<()> {
        let workspace = PathBuf::from(&record.status.workspace);
        let key = (workspace, record.status.id.clone());
        let lock = store.lock(&key.0, &key.1)?;
        let ship = Arc::new(Ship::new(record, store, self.clone(), host));
        self.hub().running.insert(key.clone(), ship.clone());
        let ships = self.clone();
        tokio::spawn(async move {
            ship.run().await;
            drop(lock);
            ships.hub().running.remove(&key);
        });
        Ok(())
    }

    /// Carry on the workspace's ships that were at work when Snout last
    /// stopped, and return the state of the others.
    pub(crate) fn resume(
        &self,
        workspace: &Path,
        host: impl Fn() -> Result<ShipHost>,
    ) -> Vec<ShipStatus> {
        let Ok(store) = self.store() else {
            return Vec::new();
        };
        let mut still = Vec::new();
        for mut record in store.all(workspace) {
            if let Some(ship) = self.running(workspace, &record.status.id) {
                still.push(ship.status());
                continue;
            }
            // Whoever was asked is gone, and the question is asked again.
            record.status.cards.clear();
            record.status.doing = None;
            if record.status.state.is_live() {
                let status = record.status.clone();
                match host().and_then(|host| self.run(store.clone(), record, host)) {
                    Ok(()) => continue,
                    Err(error) => still.push(ShipStatus {
                        note: Some(format!("{error:#}")),
                        ..status
                    }),
                }
            } else {
                still.push(record.status);
            }
        }
        still
    }

    pub(crate) fn answer(
        &self,
        workspace: &Path,
        id: &str,
        card: u64,
        choice: usize,
    ) -> Result<()> {
        self.running(workspace, id)
            .context("This ship isn't at work")?
            .answer(card, choice)
    }

    /// Pause a ship at work, or carry on one that isn't.
    pub(crate) fn pause(
        &self,
        workspace: &Path,
        id: &str,
        host: impl FnOnce() -> Result<ShipHost>,
    ) -> Result<()> {
        if let Some(ship) = self.running(workspace, id) {
            ship.end(ShipState::Paused);
            return Ok(());
        }
        let store = self.store()?;
        let mut record = store
            .load(workspace, id)?
            .context("There is no such ship")?;
        if record.status.state.is_over() && record.status.state != ShipState::Stopped {
            bail!("{} is {}", record.status.name(), record.status.word());
        }
        record.status.state = ShipState::Watching;
        record.status.error = None;
        record.status.ended_at = None;
        self.run(store, record, host()?)
    }

    pub(crate) fn stop(&self, workspace: &Path, id: &str) -> Result<()> {
        if let Some(ship) = self.running(workspace, id) {
            ship.end(ShipState::Stopped);
            return Ok(());
        }
        let store = self.store()?;
        let mut record = store
            .load(workspace, id)?
            .context("There is no such ship")?;
        if !record.status.state.is_over() {
            let _lock = store.lock(workspace, id)?;
            record.status.state = ShipState::Stopped;
            record.status.ended_at = Some(now());
            store.save(&record)?;
            self.tell(&record.status);
        }
        Ok(())
    }

    /// Send a finding back with the person's words.
    pub(crate) fn reply(
        &self,
        workspace: &Path,
        id: &str,
        finding: usize,
        words: &str,
    ) -> Result<()> {
        let ship = self
            .running(workspace, id)
            .context("This ship isn't at work. Carry it on first")?;
        if ship.status().findings.get(finding).is_none() {
            bail!("The review has no such finding");
        }
        ship.change(|record| record.sent_back.push((finding, words.to_owned())));
        ship.wake();
        Ok(())
    }

    /// Change the pull request's title and body.
    pub(crate) async fn edit(
        &self,
        gh: &Gh,
        workspace: &Path,
        id: &str,
        title: &str,
        body: &str,
    ) -> Result<()> {
        let store = self.store()?;
        let title = title.trim();
        if title.is_empty() || title.contains('\n') {
            bail!("A pull request needs a title of one line");
        }
        // Clients see the text with what looks like a secret taken out.
        if title.contains("[redacted]") || body.contains("[redacted]") {
            bail!("Part of the text was hidden here; edit it on the pull request's page");
        }
        let status = match self.running(workspace, id) {
            Some(ship) => ship.status(),
            None => {
                store
                    .load(workspace, id)?
                    .context("There is no such ship")?
                    .status
            }
        };
        if let Some(pull) = &status.pull_request {
            gh.edit_pull(workspace, pull.number, title, body).await?;
        }
        let words = |record: &mut Record| {
            record.status.title = title.to_owned();
            record.status.body = body.to_owned();
        };
        if let Some(ship) = self.running(workspace, id) {
            ship.change(words);
        } else if let Some(mut record) = store.load(workspace, id)? {
            words(&mut record);
            store.save(&record)?;
            self.tell(&record.status);
        }
        Ok(())
    }

    /// What the ship changes against its base.
    pub(crate) async fn diff(&self, workspace: &Path, id: &str) -> Result<String> {
        let record = match self.running(workspace, id) {
            Some(ship) => ship.record(),
            None => self
                .store()?
                .load(workspace, id)?
                .context("There is no such ship")?,
        };
        diff(workspace, &record.status.base, &record.head).await
    }

    /// Switch the person's checkout back to the base branch, up to date.
    pub(crate) async fn back(&self, workspace: &Path, id: &str) -> Result<String> {
        let record = self
            .store()?
            .load(workspace, id)?
            .context("There is no such ship")?;
        let base = record.status.base;
        if base.is_empty() {
            bail!("The repository has no base branch");
        }
        git(workspace, &["switch", "--quiet", &base]).await?;
        let refs = format!("refs/heads/{base}");
        git_remote(workspace, &["fetch", "--quiet", "origin", &refs]).await?;
        git(workspace, &["merge", "--quiet", "--ff-only", "FETCH_HEAD"])
            .await
            .with_context(|| format!("On {base}, which couldn't be brought up to date"))?;
        Ok(base)
    }
}

/// What `head` has that `base` doesn't.
pub(super) async fn diff(dir: &Path, base: &str, head: &str) -> Result<String> {
    let mut from = None;
    for name in [
        format!("refs/remotes/origin/{base}"),
        format!("refs/heads/{base}"),
    ] {
        if !base.is_empty()
            && git::git_status(dir, &["rev-parse", "--verify", "--quiet", &name]).await?
        {
            from = Some(name);
            break;
        }
    }
    let from = from.context("The base branch isn't here")?;
    git(
        dir,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &format!("{from}...{head}"),
        ],
    )
    .await
}

fn oldest_first(mut commits: Vec<ShipCommit>) -> Vec<ShipCommit> {
    commits.reverse();
    commits
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or_default()
}
