//! `accounts.toml`: the accounts added in the terminal. Each has a name, a
//! provider, a base URL and a model. Keys stay in the system keyring, or in
//! `keys.toml` on a computer without one, under the account's id, never in
//! this file.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::preferences;

const HEADER: &str = "# Accounts added in Snout's /accounts. Keys are kept in the system keyring, \
or in keys.toml on a computer without one, under each account's id, not in this file.\n\n";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SavedAccount {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct AccountsFile {
    #[serde(default, rename = "account", skip_serializing_if = "Vec::is_empty")]
    accounts: Vec<SavedAccount>,
}

/// The saved accounts. A missing file has none; a file Snout cannot read is an
/// error, so it is never overwritten by mistake.
pub(super) fn load(path: &Path) -> Result<Vec<SavedAccount>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("read `{}`", path.display()));
        }
    };
    let file: AccountsFile =
        toml::from_str(&text).with_context(|| format!("read `{}`", path.display()))?;
    Ok(file.accounts)
}

/// Change the saved accounts under a lock, so two Snout windows do not lose
/// each other's changes.
pub(super) fn update<T>(
    path: &Path,
    change: impl FnOnce(&mut Vec<SavedAccount>) -> Result<T>,
) -> Result<T> {
    let parent = path
        .parent()
        .context("Snout accounts directory is required")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut accounts = load(path)?;
    let value = change(&mut accounts)?;
    let body = toml::to_string_pretty(&AccountsFile { accounts })?;
    preferences::save(path, format!("{HEADER}{body}").as_bytes())?;
    Ok(value)
}

/// A new account id: `acc_` and six hex digits, unused in `taken`.
pub(super) fn new_id(taken: &[SavedAccount]) -> String {
    loop {
        let id = format!("acc_{:06x}", rand::random::<u32>() & 0x00ff_ffff);
        if !taken.iter().any(|account| account.id == id) {
            return id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_round_trip_without_keys_and_ids_stay_unique() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("accounts.toml");
        assert!(load(&path)?.is_empty());
        let id = update(&path, |accounts| {
            let id = new_id(accounts);
            accounts.push(SavedAccount {
                id: id.clone(),
                name: "Local vLLM".to_owned(),
                provider: "openai-compatible".to_owned(),
                base_url: "http://127.0.0.1:8000/v1".to_owned(),
                model: Some("llama-4-scout".to_owned()),
            });
            Ok(id)
        })?;
        assert!(id.starts_with("acc_") && id.len() == 10);
        let text = fs::read_to_string(&path)?;
        assert!(text.starts_with("# Accounts added in Snout"));
        assert!(text.contains("[[account]]"));
        assert!(!text.to_ascii_lowercase().contains("key ="));
        let accounts = load(&path)?;
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].name, "Local vLLM");
        assert_ne!(new_id(&accounts), id);

        update(&path, |accounts| {
            accounts.retain(|account| account.id != id);
            Ok(())
        })?;
        assert!(load(&path)?.is_empty());

        fs::write(&path, "not = [toml")?;
        assert!(load(&path).is_err());
        Ok(())
    }
}
