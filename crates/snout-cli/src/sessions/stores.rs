//! The session stores this user's sessions are kept in. Each workspace has a
//! store of its own, so usage across workspaces is added up from this list,
//! kept in the user's Snout config directory.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The list's file name in the Snout config directory.
pub(crate) const FILE: &str = "session-stores";

/// Adds a store's metadata directory to the list, unless it is there. One
/// line per store; a path that cannot be one line is left out.
pub(crate) fn remember(list: &Path, metadata: &Path) -> io::Result<()> {
    let metadata = metadata.canonicalize()?;
    let Some(line) = metadata.to_str().filter(|line| !line.contains('\n')) else {
        return Ok(());
    };
    if listed(list)?.contains(&metadata) {
        return Ok(());
    }
    if let Some(parent) = list.parent() {
        fs::create_dir_all(parent)?;
    }
    // One append of one line, so sessions starting at once each add theirs.
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(list)?
        .write_all(format!("{line}\n").as_bytes())
}

/// The listed stores that still exist, each once.
pub(crate) fn known(list: &Path) -> Vec<PathBuf> {
    let mut stores: Vec<PathBuf> = Vec::new();
    for store in listed(list).unwrap_or_default() {
        if store.is_dir() && !stores.contains(&store) {
            stores.push(store);
        }
    }
    stores
}

fn listed(list: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_to_string(list) {
        Ok(text) => Ok(text
            .lines()
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_is_listed_once_and_a_removed_one_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("config").join(FILE);
        let first = dir.path().join("a").join("metadata");
        let second = dir.path().join("b").join("metadata");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();

        assert!(known(&list).is_empty());
        remember(&list, &first).unwrap();
        remember(&list, &first).unwrap();
        remember(&list, &second).unwrap();
        let first = first.canonicalize().unwrap();
        let second = second.canonicalize().unwrap();
        assert_eq!(known(&list), [first.clone(), second.clone()]);
        assert_eq!(fs::read_to_string(&list).unwrap().lines().count(), 2);

        fs::remove_dir_all(&second).unwrap();
        assert_eq!(known(&list), [first]);
    }

    #[test]
    fn a_store_that_does_not_exist_is_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join(FILE);
        assert!(remember(&list, &dir.path().join("missing")).is_err());
        assert!(!list.exists());
    }
}
