use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub(super) fn config_directory() -> Option<PathBuf> {
    if let Some(path) = env::var_os("AGK_CONFIG_DIR").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let root = if cfg!(windows) {
        env::var_os("APPDATA").map(PathBuf::from)
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    };
    root.map(|path| path.join("agk"))
}

pub(super) fn save(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("AGK preference directory is required")?;
    fs::create_dir_all(parent).context("Create AGK preference directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(contents)?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
