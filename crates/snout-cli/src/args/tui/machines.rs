//! Bridges `snout_cli::machines` (`machines.toml`, `~/.ssh/config`, read-only
//! SSH checks, and local hardware probe) into `snout_tui`'s `/machines` panel.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
use snout_agent::{
    LocalPowerState, MachineCheck, MachineCheckOutcome, MachineSpec, MachineUse, MachineWhen,
};
use snout_tui::{
    LocalMachine, LocalPower, Machine, MachineCheckReport, MachineCheckResult, MachineDraft,
    MachineRemoteReport, MachineStore, MachineToolReport, MachineUse as TuiUse,
    MachineWhen as TuiWhen, SshHostOption,
};

use super::super::preferences;
use crate::machines::{
    CheckRequest, LOCAL_SSH_ENV, LocalMachineInfo, SshHostEntry, SshRunner, SystemSshRunner,
    check_machine, load_registry, load_ssh_config, probe_local_machine, resolve_display_address,
    ssh_config_path, update_registry,
};

/// Host-side state for `/machines`, persisted in `<config>/machines.toml`.
/// When each machine last answered lives beside it in
/// `<config>/machine-answers.json`: it is state, not something to edit.
pub(super) struct Store {
    pub file: Option<PathBuf>,
    pub answers_file: Option<PathBuf>,
    /// Why `machines.toml` couldn't be read. Every save is refused while it
    /// is set, so a broken file is never replaced by an empty list.
    pub problem: Option<String>,
    pub ssh_hosts: Vec<SshHostEntry>,
    pub specs: RefCell<Vec<MachineSpec>>,
}

/// Machine name to the Unix time, in seconds, it last answered a check.
type Answers = BTreeMap<String, u64>;

impl Store {
    /// Read the saved machines and `~/.ssh/config` under `home`. A
    /// `machines.toml` that can't be read doesn't stop Snout: `/machines` shows
    /// why, and nothing is saved over it.
    pub fn load(
        config_root: Option<&Path>,
        home: Option<&Path>,
    ) -> (Self, Vec<Machine>, Vec<SshHostOption>) {
        let file = config_root.map(|root| root.join("machines.toml"));
        let answers_file = config_root.map(|root| root.join("machine-answers.json"));
        let (specs, problem) = match file.as_deref().map(load_registry) {
            Some(Ok(specs)) => (specs, None),
            Some(Err(error)) => (Vec::new(), Some(format!("{error:#}"))),
            None => (Vec::new(), None),
        };
        let ssh_hosts = home
            .map(|home| load_ssh_config(&ssh_config_path(home)))
            .unwrap_or_default();
        let answers = load_answers(answers_file.as_deref());
        let ui_machines = specs
            .iter()
            .map(|spec| to_tui_machine(spec, &ssh_hosts, answered_at(&answers, &spec.name)))
            .collect();
        let ui_hosts = ssh_hosts
            .iter()
            .map(|entry| SshHostOption {
                alias: entry.alias.clone(),
                address: entry.display_address(),
            })
            .collect();
        let store = Self {
            file,
            answers_file,
            problem,
            ssh_hosts,
            specs: RefCell::new(specs),
        };
        (store, ui_machines, ui_hosts)
    }

    fn file(&self) -> Result<&Path> {
        if let Some(problem) = &self.problem {
            anyhow::bail!("machines.toml can't be read, so nothing is saved over it: {problem}");
        }
        self.file
            .as_deref()
            .context("Snout has no configuration directory to keep machines in")
    }

    fn answered_at(&self, name: &str) -> Option<SystemTime> {
        answered_at(&load_answers(self.answers_file.as_deref()), name)
    }
}

fn load_answers(path: Option<&Path>) -> Answers {
    path.and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn answered_at(answers: &Answers, name: &str) -> Option<SystemTime> {
    answers
        .get(&name.to_ascii_lowercase())
        .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(*secs))
}

impl MachineStore for Store {
    fn add(&self, draft: &MachineDraft, _check: &MachineCheckReport) -> Result<Machine> {
        let file = self.file()?;
        let spec = draft_to_spec(draft)?;
        update_registry(file, |machines| {
            ensure!(
                !machines
                    .iter()
                    .any(|existing| existing.name.eq_ignore_ascii_case(&spec.name)),
                "Another machine is already named {}",
                spec.name
            );
            machines.push(spec.clone());
            Ok(())
        })?;
        self.specs.borrow_mut().push(spec.clone());
        Ok(to_tui_machine(
            &spec,
            &self.ssh_hosts,
            self.answered_at(&spec.name),
        ))
    }

    fn update(
        &self,
        index: usize,
        draft: &MachineDraft,
        _check: Option<&MachineCheckReport>,
    ) -> Result<Machine> {
        let file = self.file()?;
        let original_name = self
            .specs
            .borrow()
            .get(index)
            .map(|spec| spec.name.clone())
            .context("Unknown machine")?;
        let spec = draft_to_spec(draft)?;
        update_registry(file, |machines| {
            let entry = machines
                .iter_mut()
                .find(|machine| machine.name.eq_ignore_ascii_case(&original_name))
                .context("This machine was removed in another Snout window")?;
            *entry = spec.clone();
            Ok(())
        })?;
        if let Some(slot) = self.specs.borrow_mut().get_mut(index) {
            *slot = spec.clone();
        }
        Ok(to_tui_machine(
            &spec,
            &self.ssh_hosts,
            self.answered_at(&spec.name),
        ))
    }

    fn remove(&self, index: usize) -> Result<()> {
        let file = self.file()?;
        let name = self
            .specs
            .borrow()
            .get(index)
            .map(|spec| spec.name.clone())
            .context("Unknown machine")?;
        update_registry(file, |machines| {
            machines.retain(|machine| !machine.name.eq_ignore_ascii_case(&name));
            Ok(())
        })?;
        self.specs.borrow_mut().remove(index);
        Ok(())
    }

    fn answered(&self, name: &str, at: SystemTime) -> Result<()> {
        let Some(path) = &self.answers_file else {
            return Ok(());
        };
        let secs = at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        let mut answers = load_answers(Some(path));
        answers.insert(name.to_ascii_lowercase(), secs);
        preferences::save(path, &serde_json::to_vec_pretty(&answers)?)
    }
}

/// Probe this computer's specs and power state for the `HERE` row.
pub(super) fn local_machine(workspace: &Path) -> LocalMachine {
    let info: LocalMachineInfo = probe_local_machine(workspace);
    LocalMachine {
        summary: info.summary(),
        host_label: info.host_label,
        power: match info.power {
            LocalPowerState::OnPower => LocalPower::OnPower,
            LocalPowerState::OnBattery => LocalPower::OnBattery,
            LocalPowerState::Unknown => LocalPower::Unknown,
        },
    }
}

/// Build the async SSH checker closure for `snout_tui::Options::check_machine`.
pub(super) fn checker(runner: Arc<dyn SshRunner>) -> Box<snout_tui::MachineChecker> {
    Box::new(move |host, folder| {
        let runner = Arc::clone(&runner);
        check_with_runner(runner, host, folder)
    })
}

/// The checker that runs the system `ssh`. `env` is the environment it may
/// see: the program edge picks it from [`LOCAL_SSH_ENV`].
pub(super) fn system_checker(
    env: impl IntoIterator<Item = (String, OsString)>,
) -> Box<snout_tui::MachineChecker> {
    checker(Arc::new(SystemSshRunner::new("ssh", env)))
}

/// The names in [`LOCAL_SSH_ENV`], so the edge can read just those.
pub(super) fn ssh_env_names() -> &'static [&'static str] {
    LOCAL_SSH_ENV
}

fn check_with_runner(
    runner: Arc<dyn SshRunner>,
    host: String,
    folder: String,
) -> Pin<Box<dyn Future<Output = MachineCheckResult>>> {
    Box::pin(async move {
        let request = CheckRequest::new(folder);
        let outcome = check_machine(runner.as_ref(), &host, &request).await;
        outcome_to_tui(outcome)
    })
}

fn draft_to_spec(draft: &MachineDraft) -> Result<MachineSpec> {
    let spec = MachineSpec {
        name: draft.name.trim().to_owned(),
        host: draft.host.trim().to_owned(),
        folder: draft.folder.trim().to_owned(),
        use_for: match draft.use_for {
            TuiUse::Build => MachineUse::Build,
            TuiUse::Run => MachineUse::Run,
            TuiUse::Both => MachineUse::Both,
        },
        when: match draft.when {
            TuiWhen::Always => MachineWhen::Always,
            TuiWhen::Idle => MachineWhen::Idle,
            TuiWhen::OnBattery => MachineWhen::OnBattery,
        },
    };
    spec.validate().map_err(anyhow::Error::new)?;
    Ok(spec)
}

/// A saved machine as `/machines` shows it before any check in this run.
fn to_tui_machine(
    spec: &MachineSpec,
    ssh_hosts: &[SshHostEntry],
    last_answered: Option<SystemTime>,
) -> Machine {
    Machine {
        name: spec.name.clone(),
        host: spec.host.clone(),
        address: resolve_display_address(&spec.host, ssh_hosts),
        folder: spec.folder.clone(),
        use_for: match spec.use_for {
            MachineUse::Build => TuiUse::Build,
            MachineUse::Run => TuiUse::Run,
            MachineUse::Both => TuiUse::Both,
        },
        when: match spec.when {
            MachineWhen::Always => TuiWhen::Always,
            MachineWhen::Idle => TuiWhen::Idle,
            MachineWhen::OnBattery => TuiWhen::OnBattery,
        },
        offline: false,
        last_answered,
        check: None,
        check_error: None,
        unknown_host_key: false,
        parse_error: None,
    }
}

fn outcome_to_tui(outcome: MachineCheckOutcome) -> MachineCheckResult {
    match outcome {
        MachineCheckOutcome::Ready(check) => MachineCheckResult::Ready(check_to_report(check)),
        MachineCheckOutcome::UnknownHostKey { detail, elapsed_ms } => {
            MachineCheckResult::UnknownHostKey { detail, elapsed_ms }
        }
        MachineCheckOutcome::Offline { detail, .. } => MachineCheckResult::Offline { detail },
        MachineCheckOutcome::ParseError { detail, elapsed_ms } => {
            MachineCheckResult::ParseError { detail, elapsed_ms }
        }
        MachineCheckOutcome::Unchecked => MachineCheckResult::Offline {
            detail: "Machine has not been checked".to_owned(),
        },
    }
}

fn check_to_report(check: MachineCheck) -> MachineCheckReport {
    MachineCheckReport {
        os: check.os,
        cores: check.cores,
        memory_bytes: check.memory_bytes,
        disk_free_bytes: check.disk_free_bytes,
        load_1m: check.load_1m,
        gpu: check.gpu,
        active_plans: check.active_plans,
        tools: check
            .tools
            .into_iter()
            .map(|tool| MachineToolReport {
                name: tool.name,
                found: tool.found,
                version: tool.version,
            })
            .collect(),
        remotes: check
            .remotes
            .into_iter()
            .map(|remote| MachineRemoteReport {
                target: remote.target,
                reachable: remote.reachable,
            })
            .collect(),
        has_sudo: check.has_sudo,
        known_host: check.known_host,
        elapsed_ms: check.elapsed_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_report() -> MachineCheckReport {
        MachineCheckReport {
            os: "Ubuntu 24.04".to_owned(),
            cores: 16,
            memory_bytes: 62 * 1024 * 1024 * 1024,
            disk_free_bytes: 410 * 1024 * 1024 * 1024,
            load_1m: 0.4,
            gpu: None,
            active_plans: 0,
            tools: Vec::new(),
            remotes: Vec::new(),
            has_sudo: false,
            known_host: true,
            elapsed_ms: 1200,
        }
    }

    #[test]
    fn machine_store_persists_add_update_and_remove_in_machines_toml() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (store, initial, _) = Store::load(Some(dir.path()), None);
        assert!(initial.is_empty());

        let added = store.add(
            &MachineDraft {
                name: "build-box".to_owned(),
                host: "build-box".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: TuiUse::Build,
                when: TuiWhen::Idle,
            },
            &sample_report(),
        )?;
        assert_eq!(added.name, "build-box");

        let updated = store.update(
            0,
            &MachineDraft {
                name: "build-box".to_owned(),
                host: "build-box".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: TuiUse::Both,
                when: TuiWhen::OnBattery,
            },
            Some(&sample_report()),
        )?;
        assert_eq!(updated.use_for, TuiUse::Both);
        assert_eq!(updated.when, TuiWhen::OnBattery);

        let reloaded = load_registry(&dir.path().join("machines.toml"))?;
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].use_for, MachineUse::Both);
        assert_eq!(reloaded[0].when, MachineWhen::OnBattery);

        store.remove(0)?;
        assert!(load_registry(&dir.path().join("machines.toml"))?.is_empty());
        Ok(())
    }

    #[test]
    fn last_answered_is_kept_between_runs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(
            dir.path().join("machines.toml"),
            "[[machine]]\nname = \"build-box\"\nhost = \"build-box\"\nfolder = \"~/snout-work\"\nuse = \"build\"\nwhen = \"idle\"\n",
        )?;
        let (store, machines, _) = Store::load(Some(dir.path()), None);
        assert_eq!(machines[0].last_answered, None);
        assert!(
            machines[0].check.is_none(),
            "nothing is ready before a check"
        );

        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_765_000_000);
        store.answered("Build-Box", at)?;
        let (_, machines, _) = Store::load(Some(dir.path()), None);
        assert_eq!(machines[0].last_answered, Some(at));
        Ok(())
    }

    #[test]
    fn a_broken_machines_file_opens_snout_and_is_never_saved_over() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("machines.toml");
        fs::write(&file, "[[machine]]\nname = \"box\"\npassword = \"x\"\n")?;
        let (store, machines, _) = Store::load(Some(dir.path()), None);
        assert!(machines.is_empty());
        assert!(store.problem.is_some());

        let error = store
            .add(
                &MachineDraft {
                    name: "gpu-1".to_owned(),
                    host: "gpu-1".to_owned(),
                    folder: "~/snout-work".to_owned(),
                    use_for: TuiUse::Build,
                    when: TuiWhen::Always,
                },
                &sample_report(),
            )
            .expect_err("saving over a broken file is refused");
        assert!(error.to_string().contains("can't be read"), "{error}");
        assert!(fs::read_to_string(&file)?.contains("password"));
        Ok(())
    }
}
