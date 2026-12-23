//! Snout's own environment variables and folders. It was called AGK before,
//! so the old names still work.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const NAME: &str = "snout";
const OLD_NAME: &str = "agk";

/// `SNOUT_<setting>` from the environment, or `AGK_<setting>` without it. An
/// empty one counts as unset.
pub(super) fn variable(setting: &str) -> Option<OsString> {
    prefer_new(
        env::var_os(format!("SNOUT_{setting}")),
        env::var_os(format!("AGK_{setting}")),
    )
}

fn prefer_new(new: Option<OsString>, old: Option<OsString>) -> Option<OsString> {
    [new, old]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
}

/// Snout's folder in `root`. A computer that has only the folder from before
/// the rename keeps it, so its settings, accounts and trusted plans stay
/// where they are, and an older `agk` beside this one sees the same ones.
pub(super) fn folder(root: &Path) -> PathBuf {
    let (new, old) = (root.join(NAME), root.join(OLD_NAME));
    if !new.exists() && old.is_dir() {
        old
    } else {
        new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_new_variable_wins_and_an_empty_one_counts_as_unset() {
        let value = |text: &str| Some(OsString::from(text));
        assert_eq!(prefer_new(value("new"), value("old")), value("new"));
        assert_eq!(prefer_new(None, value("old")), value("old"));
        assert_eq!(prefer_new(value(""), value("old")), value("old"));
        assert_eq!(prefer_new(value(""), None), None);
    }

    #[test]
    fn a_folder_from_before_the_rename_is_kept_until_there_is_a_new_one() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(folder(root.path()), root.path().join("snout"));
        std::fs::create_dir(root.path().join("agk")).unwrap();
        assert_eq!(folder(root.path()), root.path().join("agk"));
        std::fs::create_dir(root.path().join("snout")).unwrap();
        assert_eq!(folder(root.path()), root.path().join("snout"));
    }
}
