use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};

use super::EnvironmentDigest;

/// What the host gives each local slot. Use non-secret settings and
/// commands only. A command can write anything it sees to its log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSettings {
    /// The public toolchain name and version.
    #[serde(default)]
    pub toolchain: String,
    /// Run this shell command once in each slot before its first eval.
    pub setup: Option<String>,
    /// The environment supplied to the shells, including setup. Set PATH
    /// here if the shell's default search path won't do.
    pub environment: BTreeMap<String, String>,
    /// Untracked folders to keep between jobs. Each names one folder at
    /// the root so cleaning the rest needs no path or pattern language.
    pub keep: Vec<String>,
    pub fast_slots: usize,
    pub slow_slots: usize,
    /// Both the threshold for the fast queue and its budget per try.
    pub fast_limit: Duration,
    /// The budget for a slow try, or none. Setup gets this long separately.
    pub slow_limit: Option<Duration>,
}

impl Default for LocalSettings {
    fn default() -> Self {
        Self {
            toolchain: "sh".into(),
            setup: None,
            environment: BTreeMap::new(),
            keep: Vec::new(),
            fast_slots: 2,
            slow_slots: 1,
            fast_limit: Duration::from_secs(10),
            slow_limit: Some(Duration::from_secs(30 * 60)),
        }
    }
}

/// How slots are laid out. Slots of another layout are left alone.
const LAYOUT: u32 = 2;

/// The slow limit of a round's local runner. The slow round must be able to
/// retry the exact commit that exhausted a task's budget.
#[must_use]
pub fn round_limit(slow_limit: Duration) -> Duration {
    slow_limit
        .saturating_mul(2)
        .max(Duration::from_secs(30 * 60))
}

impl LocalSettings {
    /// Only public platform facts enter the log. No shell values or setup text.
    #[must_use]
    pub fn public(&self) -> super::RunnerSettings {
        super::RunnerSettings {
            environment: BTreeMap::from([
                ("os".into(), std::env::consts::OS.into()),
                ("arch".into(), std::env::consts::ARCH.into()),
            ]),
            toolchain: self.toolchain.clone(),
            fast_slots: self.fast_slots,
            slow_slots: self.slow_slots,
            fast_limit: self.fast_limit,
            slow_limit: self.slow_limit,
        }
    }

    /// Hash the settings as one Git blob without writing it. Use a sorted
    /// environment and run outside the caller's repository so its object
    /// format and the order in which values were set don't change the key.
    pub fn digest(&self) -> Result<EnvironmentDigest> {
        self.digest_with("")
    }

    /// [`digest`](Self::digest), which also covers `host`: what else of the
    /// host decides how a command ends.
    pub(super) fn digest_with(&self, host: &str) -> Result<EnvironmentDigest> {
        ensure!(
            self.fast_slots > 0 && self.slow_slots > 0,
            "Each queue needs a slot"
        );
        ensure!(
            !self.fast_limit.is_zero()
                && self.slow_limit.is_none_or(|limit| limit >= self.fast_limit),
            "The fast limit must be positive and at most the slow limit"
        );
        ensure!(
            self.slow_limit
                .is_none_or(|limit| std::time::Instant::now().checked_add(limit).is_some()),
            "The slow limit is too long"
        );
        for name in &self.keep {
            ensure!(
                !matches!(name.as_str(), "" | "." | "..")
                    && !name.eq_ignore_ascii_case(".git")
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)),
                "Keep a folder by its plain name at the root"
            );
        }
        for (name, value) in &self.environment {
            ensure!(
                !name.is_empty() && !name.contains(['=', '\0']) && !value.contains('\0'),
                "Invalid environment entry"
            );
        }
        if let Some(setup) = &self.setup {
            ensure!(
                !setup.trim().is_empty() && !setup.contains('\0'),
                "Invalid setup command"
            );
        }
        let bytes = serde_json::to_vec(&(LAYOUT, self, self.public(), host))?;
        let mut child = Command::new("git")
            .args(["hash-object", "--stdin"])
            .current_dir("/")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Could not run git hash-object")?;
        let written = child
            .stdin
            .take()
            .context("Missing git input")?
            .write_all(&bytes);
        let output = child.wait_with_output()?;
        written?;
        ensure!(output.status.success(), "Could not hash the slot settings");
        Ok(EnvironmentDigest(
            String::from_utf8(output.stdout)?.trim().to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_counts_and_the_order_of_environment_entries_doesnt() -> Result<()> {
        let mut settings = LocalSettings::default();
        let digest = settings.digest()?;
        for changed in [
            LocalSettings {
                setup: Some("echo ready".into()),
                ..settings.clone()
            },
            LocalSettings {
                keep: vec!["target".into()],
                ..settings.clone()
            },
            LocalSettings {
                fast_slots: 1,
                ..settings.clone()
            },
            LocalSettings {
                slow_slots: 2,
                ..settings.clone()
            },
            LocalSettings {
                fast_limit: Duration::from_secs(2),
                ..settings.clone()
            },
            LocalSettings {
                slow_limit: Some(Duration::from_secs(60)),
                ..settings.clone()
            },
            LocalSettings {
                slow_limit: None,
                ..settings.clone()
            },
        ] {
            assert_ne!(changed.digest()?, digest);
        }
        settings.environment.insert("B".into(), "one".into());
        settings.environment.insert("A".into(), "two".into());
        let with_values = settings.digest()?;
        assert_ne!(with_values, digest);
        settings.environment =
            BTreeMap::from([("A".into(), "two".into()), ("B".into(), "one".into())]);
        assert_eq!(settings.digest()?, with_values);
        settings.environment.insert("B".into(), "three".into());
        assert_ne!(settings.digest()?, with_values);
        Ok(())
    }

    #[test]
    fn a_kept_folder_cant_escape_the_slot_or_name_a_git_pattern() {
        for name in ["..", ".git", "a/b", "*", "!other", "/tmp"] {
            let settings = LocalSettings {
                keep: vec![name.into()],
                ..LocalSettings::default()
            };
            assert!(settings.digest().is_err());
        }
    }
}
