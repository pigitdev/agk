//! What this user trusts to run, kept outside every repository so that none
//! can bring its own: one JSON file from a name to a hash of what it covers.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

#[derive(Clone, Debug)]
pub(crate) struct TrustFile {
    path: PathBuf,
}

impl TrustFile {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub(crate) fn change(&self, change: impl FnOnce(&mut BTreeMap<String, String>)) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("The trust file needs a folder")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not make {}", parent.display()))?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.path.with_extension("lock"))
            .context("Could not open the trust file's lock")?;
        lock.lock().context("Could not lock the trust file")?;
        let mut trusted = self.read()?;
        change(&mut trusted);
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(&serde_json::to_vec_pretty(&trusted)?)?;
        file.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }

    pub(crate) fn read(&self) -> Result<BTreeMap<String, String>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} doesn't read as JSON", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => {
                Err(error).with_context(|| format!("Could not read {}", self.path.display()))
            }
        }
    }
}

/// How the file names a workspace.
pub(crate) fn workspace_key(workspace: &Path) -> String {
    workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf())
        .display()
        .to_string()
}
