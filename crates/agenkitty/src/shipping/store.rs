//! Ships on disk, in the user's own data folder and outside every
//! repository: Snout pushes and answers for a ship it finds here, so no
//! repository can bring one along.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use agenkitty_core::ToolProfile;
use agenkitty_core::plan::RunCost;
use agenkitty_core::ship::ShipStatus;
use agk_core::ThinkingLevel;
use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use super::push::Destination;
use crate::trust_file::workspace_key;

/// A ship as it is kept.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    pub status: ShipStatus,
    /// The commit the branch has at the remote.
    pub head: String,
    /// Where the person let it push.
    pub destination: Destination,
    /// The checks each fix passes before it goes out, as the person allowed
    /// them.
    pub before: Vec<String>,
    pub session: String,
    pub model: String,
    pub effort: ThinkingLevel,
    pub profile: ToolProfile,
    /// The review is done.
    #[serde(default)]
    pub reviewed: bool,
    /// Comments from before the ship are not its to answer, once it knows
    /// which those are.
    #[serde(default)]
    pub skip_earlier: bool,
    /// Checks, comments and conflicts that are dealt with.
    #[serde(default)]
    pub handled: BTreeSet<String>,
    /// How often each check was fixed.
    #[serde(default)]
    pub fixes: BTreeMap<String, u32>,
    /// Findings the person sent back, with their words.
    #[serde(default)]
    pub sent_back: Vec<(usize, String)>,
    /// The worker's thread, so that it knows what it did before.
    #[serde(default)]
    pub thread: Option<String>,
    #[serde(default)]
    pub spent: BTreeMap<String, RunCost>,
}

/// Held while this Snout works on a ship.
#[derive(Debug)]
pub(crate) struct Lock {
    _file: File,
}

#[derive(Clone, Debug)]
pub(crate) struct Store {
    dir: PathBuf,
}

impl Store {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The name of `branch`'s ship: one that is safe as a file's, and no
    /// other branch's.
    pub(crate) fn id(branch: &str) -> String {
        let safe: String = branch
            .chars()
            .map(|char| {
                if char.is_ascii_alphanumeric() {
                    char.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .take(60)
            .collect();
        let hash = agk_primitives::sha256_hex(branch.as_bytes());
        format!("{safe}-{}", &hash[..6])
    }

    fn folder(&self, workspace: &Path) -> PathBuf {
        let hash = agk_primitives::sha256_hex(workspace_key(workspace).as_bytes());
        self.dir.join(&hash[..16])
    }

    /// Where the ship's checkout is.
    pub(super) fn checkout(&self, workspace: &Path, id: &str) -> PathBuf {
        self.folder(workspace).join("checkouts").join(id)
    }

    fn file(&self, workspace: &Path, id: &str) -> Result<PathBuf> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            bail!("No ship is called `{id}`");
        }
        Ok(self.folder(workspace).join(format!("{id}.json")))
    }

    pub(super) fn save(&self, record: &Record) -> Result<()> {
        let path = self.file(Path::new(&record.status.workspace), &record.status.id)?;
        let parent = path.parent().context("A ship needs a folder")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not make {}", parent.display()))?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&serde_json::to_vec_pretty(record)?)?;
        file.persist(&path).map_err(|error| error.error)?;
        Ok(())
    }

    pub(super) fn load(&self, workspace: &Path, id: &str) -> Result<Option<Record>> {
        let path = self.file(workspace, id)?;
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| format!("{} doesn't read as a ship", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("Could not read {}", path.display())),
        }
    }

    /// Every ship of `workspace` that reads.
    pub(super) fn all(&self, workspace: &Path) -> Vec<Record> {
        let Ok(entries) = std::fs::read_dir(self.folder(workspace)) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name();
                let id = name.to_str()?.strip_suffix(".json")?;
                match self.load(workspace, id) {
                    Ok(record) => record,
                    Err(error) => {
                        tracing::warn!(%error, "could not read a ship");
                        None
                    }
                }
            })
            .collect()
    }

    pub(super) fn lock(&self, workspace: &Path, id: &str) -> Result<Lock> {
        let path = self.file(workspace, id)?.with_extension("lock");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("Could not open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Lock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => bail!("Another Snout works on this ship"),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}
