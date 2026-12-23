//! `keys.toml`: API keys Snout saves when the computer has no system keyring,
//! such as a server reached over SSH. Only its owner can read it, and Snout
//! refuses to read it when anyone else can.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use snout::server::SecretString;
use zeroize::Zeroizing;

use super::preferences;

const HEADER: &str = "# API keys Snout saved because this computer has no system keyring.\n\
# Only you can read this file. Remove a key in /accounts or with `snout auth remove`.\n\n";

type Keys = BTreeMap<String, Zeroizing<String>>;

/// Where Snout keeps keys on a computer without a system keyring.
pub(super) fn path() -> Option<PathBuf> {
    preferences::config_directory().map(|dir| dir.join("keys.toml"))
}

/// The key saved under `name`, if any.
pub(super) fn load(path: &Path, name: &str) -> Result<Option<SecretString>> {
    let mut keys = read(path)?;
    Ok(keys.remove(name).map(|key| SecretString::new(key.as_str())))
}

/// Save or replace the key under `name`.
pub(super) fn save(path: &Path, name: &str, key: &SecretString) -> Result<()> {
    update(path, |keys| {
        keys.insert(name.to_owned(), Zeroizing::new(key.expose().to_owned()));
    })
}

/// Remove the key under `name`. Says whether there was one.
pub(super) fn remove(path: &Path, name: &str) -> Result<bool> {
    update(path, |keys| keys.remove(name).is_some())
}

fn read(path: &Path) -> Result<Keys> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Keys::new()),
        Err(error) => return Err(error).with_context(|| format!("read `{}`", path.display())),
    };
    ensure_private(&file, path)?;
    let mut text = Zeroizing::new(String::new());
    file.read_to_string(&mut text)
        .with_context(|| format!("read `{}`", path.display()))?;
    // The parser's message quotes the line it stopped at, which can hold a key.
    let keys: BTreeMap<String, String> = toml::from_str(&text)
        .map_err(|_| anyhow!("`{}` is not a valid Snout key file", path.display()))?;
    Ok(keys
        .into_iter()
        .map(|(name, key)| (name, Zeroizing::new(key)))
        .collect())
}

/// Change the keys under a lock, so two Snout windows don't lose each other's
/// keys. The file goes away with its last key.
fn update<T>(path: &Path, change: impl FnOnce(&mut Keys) -> T) -> Result<T> {
    let parent = path
        .parent()
        .context("Snout's settings folder is required")?;
    fs::create_dir_all(parent).with_context(|| format!("create `{}`", parent.display()))?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut keys = read(path)?;
    let value = change(&mut keys);
    if keys.is_empty() {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove `{}`", path.display()));
            }
        }
        return Ok(value);
    }
    let view: BTreeMap<&str, &str> = keys
        .iter()
        .map(|(name, key)| (name.as_str(), key.as_str()))
        .collect();
    let body = Zeroizing::new(
        toml::to_string(&view).map_err(|_| anyhow!("Snout could not write its key file"))?,
    );
    let mut contents = Zeroizing::new(String::with_capacity(HEADER.len() + body.len()));
    contents.push_str(HEADER);
    contents.push_str(&body);
    write_private(parent, path, contents.as_bytes())
        .with_context(|| format!("write `{}`", path.display()))?;
    Ok(value)
}

/// Write the whole file at once, readable and writable by its owner only.
fn write_private(parent: &Path, path: &Path, contents: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(unix)]
fn ensure_private(file: &fs::File, path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = file.metadata()?.permissions().mode();
    ensure!(
        mode & 0o077 == 0,
        "Other users can read `{}`. Run `chmod 600` on it, then try again.",
        path.display()
    );
    Ok(())
}

#[cfg(not(unix))]
fn ensure_private(_file: &fs::File, _path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(value: &str) -> SecretString {
        SecretString::new(value)
    }

    #[test]
    fn keeps_each_key_under_its_name_and_drops_the_file_with_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agk").join("keys.toml");
        assert!(load(&path, "account:acc_1").unwrap().is_none());

        save(&path, "account:acc_1", &key("sk-one")).unwrap();
        save(&path, "qwen:abc", &key("sk-\"two\\")).unwrap();
        save(&path, "account:acc_1", &key("sk-three")).unwrap();
        assert_eq!(
            load(&path, "account:acc_1").unwrap().unwrap().expose(),
            "sk-three"
        );
        assert_eq!(
            load(&path, "qwen:abc").unwrap().unwrap().expose(),
            "sk-\"two\\"
        );
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .starts_with("# API keys Snout saved")
        );

        assert!(remove(&path, "account:acc_1").unwrap());
        assert!(!remove(&path, "account:acc_1").unwrap());
        assert!(path.exists());
        assert!(remove(&path, "qwen:abc").unwrap());
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn only_its_owner_can_read_it_and_snout_refuses_it_otherwise() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        save(&path, "account:acc_1", &key("sk-one")).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let error = load(&path, "account:acc_1").unwrap_err().to_string();
        assert!(error.contains("chmod 600"), "{error}");
    }

    #[test]
    fn a_broken_file_is_an_error_that_does_not_quote_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        write_private(dir.path(), &path, b"\"account:acc_1\" = sk-secret-value\n").unwrap();
        let error = format!("{:#}", load(&path, "account:acc_1").unwrap_err());
        assert!(error.contains("not a valid Snout key file"), "{error}");
        assert!(!error.contains("sk-secret-value"), "{error}");
    }
}
