//! `<config>/machines.toml`: personal machines that plans may build or run on
//! over SSH. Snout stores no SSH keys or passwords here — it uses the user's own
//! SSH config and agent.

use std::fs;
use std::io::Write;
use std::path::Path;

use agenkitty_core::{MachineSpec, MachinesFile};
use anyhow::{Context, Result};

const HEADER: &str = "# Machines added in Snout's /machines. Snout stores no SSH keys or passwords:\n\
# connections use your own ~/.ssh/config, known_hosts, and SSH agent.\n\n";

/// Parse and strictly validate the text of `machines.toml`.
pub fn parse(text: &str) -> Result<Vec<MachineSpec>> {
    let file: MachinesFile = toml::from_str(text).context("parse machines.toml")?;
    file.validate().context("validate machines.toml")?;
    Ok(file.machines)
}

/// Validate and serialize `machines` to `machines.toml` text.
pub fn serialize(machines: &[MachineSpec]) -> Result<String> {
    let file = MachinesFile {
        machines: machines.to_vec(),
    };
    file.validate().context("validate machines before saving")?;
    let body = toml::to_string_pretty(&file).context("serialize machines.toml")?;
    Ok(format!("{HEADER}{body}"))
}

/// Load `<config>/machines.toml`. A missing file means no saved machines; a
/// file Snout cannot read or parse is an error so it is never overwritten.
pub fn load(path: &Path) -> Result<Vec<MachineSpec>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("read `{}`", path.display()));
        }
    };
    parse(&text).with_context(|| format!("read `{}`", path.display()))
}

/// Update `<config>/machines.toml` under a lock so two Snout windows do not lose
/// each other's changes.
pub fn update<T>(
    path: &Path,
    change: impl FnOnce(&mut Vec<MachineSpec>) -> Result<T>,
) -> Result<T> {
    let parent = path
        .parent()
        .context("Snout machines directory is required")?;
    fs::create_dir_all(parent)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let result = (|| {
        let mut machines = load(path)?;
        let value = change(&mut machines)?;
        let contents = serialize(&machines)?;
        save_atomic(path, contents.as_bytes())?;
        Ok(value)
    })();
    let _ = lock.unlock();
    result
}

fn save_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("Snout machines directory is required")?;
    fs::create_dir_all(parent).context("create Snout config directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(contents)?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use agenkitty_core::{MachineUse, MachineWhen};

    use super::*;

    #[test]
    fn registry_round_trips_and_never_writes_keys() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("machines.toml");
        assert!(load(&path)?.is_empty());

        update(&path, |machines| {
            machines.push(MachineSpec {
                name: "build-box".to_owned(),
                host: "build-box".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Build,
                when: MachineWhen::Idle,
            });
            machines.push(MachineSpec {
                name: "gpu-1".to_owned(),
                host: "ops@gpu-1.lan:2222".to_owned(),
                folder: "/srv/snout-work".to_owned(),
                use_for: MachineUse::Run,
                when: MachineWhen::OnBattery,
            });
            Ok(())
        })?;

        let raw = fs::read_to_string(&path)?;
        assert!(raw.starts_with("# Machines added in Snout's /machines."));
        assert!(raw.contains("[[machine]]"));
        assert!(raw.contains("use = \"build\""));
        assert!(raw.contains("when = \"idle\""));
        assert!(raw.contains("when = \"on-battery\""));
        assert!(!raw.to_ascii_lowercase().contains("password ="));
        assert!(!raw.to_ascii_lowercase().contains("private_key ="));
        assert!(!raw.to_ascii_lowercase().contains("key ="));

        let loaded = load(&path)?;
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].name, "build-box");
        assert_eq!(loaded[1].host, "ops@gpu-1.lan:2222");

        update(&path, |machines| {
            machines.retain(|machine| machine.name != "gpu-1");
            Ok(())
        })?;
        let remaining = load(&path)?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].name, "build-box");
        Ok(())
    }

    #[test]
    fn registry_rejects_malformed_unknown_duplicate_and_reserved_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("machines.toml");

        // Broken TOML syntax.
        fs::write(&path, "[[machine]\nname = \"oops\"")?;
        assert!(load(&path).is_err());

        // Unknown field (typo or credential).
        fs::write(
            &path,
            "[[machine]]\nname = \"box\"\nhost = \"box\"\nfolder = \"~/w\"\nuse = \"build\"\nwhen = \"always\"\nkey = \"secret\"\n",
        )?;
        assert!(load(&path).is_err());

        // Reserved name `here`.
        fs::write(
            &path,
            "[[machine]]\nname = \"here\"\nhost = \"localhost\"\nfolder = \"~/w\"\nuse = \"build\"\nwhen = \"always\"\n",
        )?;
        assert!(load(&path).is_err());

        // Duplicate name (case-insensitive).
        fs::write(
            &path,
            "[[machine]]\nname = \"build-box\"\nhost = \"a\"\nfolder = \"~/w\"\nuse = \"build\"\nwhen = \"always\"\n\n\
             [[machine]]\nname = \"Build-Box\"\nhost = \"b\"\nfolder = \"~/w\"\nuse = \"run\"\nwhen = \"idle\"\n",
        )?;
        assert!(load(&path).is_err());

        // Missing required field `when`.
        fs::write(
            &path,
            "[[machine]]\nname = \"build-box\"\nhost = \"a\"\nfolder = \"~/w\"\nuse = \"build\"\n",
        )?;
        assert!(load(&path).is_err());

        // Refuses to save invalid entry in `update`.
        fs::remove_file(&path)?;
        let err = update(&path, |machines| {
            machines.push(MachineSpec {
                name: "bad".to_owned(),
                host: "-oProxyCommand=id".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Build,
                when: MachineWhen::Always,
            });
            Ok(())
        });
        assert!(err.is_err());
        assert!(!path.exists());
        Ok(())
    }
}
