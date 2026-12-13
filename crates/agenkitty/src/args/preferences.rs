use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use agk_tui::{ModelActivity, ModelHistory};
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

/// Where agk keeps data of its own that isn't settings or a cache, such as
/// plan worktrees: `AGK_DATA_DIR`, or the system's data folder.
pub(super) fn data_directory() -> Option<PathBuf> {
    if let Some(path) = env::var_os("AGK_DATA_DIR").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    if cfg!(windows) {
        return env::var_os("LOCALAPPDATA")
            .map(|path| PathBuf::from(path).join("agk").join("data"));
    }
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
        })
        .map(|root| root.join("agk"))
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

pub(super) fn load_theme(path: Option<&Path>) -> agk_tui::Theme {
    path.and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn load_model_history(path: &Path) -> ModelHistory {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn load_prompt_history(path: Option<&Path>) -> Vec<String> {
    path.and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(super) fn record_prompt(path: &Path, prompt: &str) -> Result<()> {
    if prompt.trim().is_empty() {
        return Ok(());
    }
    let parent = path
        .parent()
        .context("AGK prompt history directory is required")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut history = load_prompt_history(Some(path));
    if history.last().is_none_or(|last| last != prompt) {
        history.push(prompt.to_owned());
        save(path, &serde_json::to_vec(&history)?)?;
    }
    Ok(())
}

pub(super) fn load_command_history(path: Option<&Path>) -> Vec<agk_tui::CommandUse> {
    path.and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Count one more run of a command, such as `/model`, for the command list.
pub(super) fn record_command(path: &Path, name: &str) -> Result<()> {
    let parent = path
        .parent()
        .context("AGK command history directory is required")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut history = load_command_history(Some(path));
    agk_tui::CommandUse::record(&mut history, name, 64);
    save(path, &serde_json::to_vec(&history)?)
}

pub(super) fn record_model(
    path: &Path,
    model: &str,
    activity: ModelActivity,
) -> Result<ModelHistory> {
    let parent = path
        .parent()
        .context("AGK model history directory is required")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let result = (|| {
        let mut history = load_model_history(path);
        history.record(model, activity);
        save(path, &serde_json::to_vec(&history)?)?;
        Ok(history)
    })();
    let _ = lock.unlock();
    result
}

pub(super) fn claim_model_notice(path: &Path, model: &str, day: u64) -> Result<bool> {
    use std::collections::BTreeMap;

    let parent = path
        .parent()
        .context("AGK model notice directory is required")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut seen: BTreeMap<String, u64> = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    seen.retain(|_, recorded| *recorded == day);
    if seen.contains_key(model) {
        return Ok(false);
    }
    seen.insert(model.to_owned(), day);
    save(path, &serde_json::to_vec(&seen)?)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_history_counts_repeats_and_keeps_the_newest_last() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("command-history.json");
        assert!(load_command_history(Some(&path)).is_empty());
        for name in ["/model", "/diff", "/model"] {
            record_command(&path, name)?;
        }
        let history = load_command_history(Some(&path));
        let names: Vec<_> = history
            .iter()
            .map(|entry| (entry.name.as_str(), entry.count))
            .collect();
        assert_eq!(names, [("/diff", 1), ("/model", 2)]);
        Ok(())
    }
}
