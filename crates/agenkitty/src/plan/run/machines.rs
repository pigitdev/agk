//! Where a task or a check runs: the machine its script names, or another
//! the plan allows when that one can't take it now (RFC-122 "Choosing a
//! machine").

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agenkitty_core::{
    LocalPowerState, MachineCheckOutcome, MachineRequest, MachineRuleFailure, MachineSpec,
    evaluate_machine,
};
use anyhow::{Context as _, Result};

use super::script::HERE;
use crate::machines::check::is_safe_tool_name;
use crate::machines::local::{PowerReader as _, SystemPowerReader};
use crate::machines::work::{RemoteCopy, remove_plan};
use crate::machines::{CheckRequest, SystemSshRunner, check_machine, load_registry};

/// The person's machines, for a run to send work to.
#[derive(Clone, Debug)]
pub struct PlanMachines {
    /// The person's `machines.toml`, read again each time: they may change
    /// a machine's rule while the plan runs.
    registry: PathBuf,
    ssh: SystemSshRunner,
}

/// What a task or check asks of a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Wanted {
    /// The machine the script names, when it isn't this computer.
    pub on: Option<String>,
    /// Machines that stopped answering while this work was on them.
    pub lost: BTreeSet<String>,
    /// The person has it wait for `on` rather than go elsewhere.
    pub wait: bool,
    /// What the work needs on the machine's `PATH`.
    pub tools: Vec<String>,
}

/// How long after a look at a machine that work waits for comes the next.
const LOOK_AGAIN: Duration = Duration::from_secs(30);

/// Why a machine can't take work now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NotReady {
    /// In a word or two, for the machine's row.
    pub status: String,
    pub why: String,
}

impl NotReady {
    fn new(status: &str, why: String) -> Self {
        Self {
            status: status.to_owned(),
            why,
        }
    }
}

/// Hears what each look at a machine found: why it can't take work, or
/// `None` when it can.
pub(super) type Seen = dyn Fn(&str, Option<&NotReady>) + Send + Sync;

/// Where work goes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Placed {
    /// The machine, or `None` for this computer.
    pub spec: Option<MachineSpec>,
    /// Why it isn't where the script put it, or, where it is, what made the
    /// machine a good place.
    pub why: String,
    /// The machine it was to run on, when it runs elsewhere.
    pub from: Option<String>,
}

impl Placed {
    pub(super) fn machine(&self) -> Option<String> {
        self.spec.as_ref().map(|spec| spec.name.clone())
    }
}

impl PlanMachines {
    pub fn new(registry: PathBuf, ssh: SystemSshRunner) -> Self {
        Self { registry, ssh }
    }

    /// Whether `name` can take work now, checked over SSH: its entry and
    /// what the check found, or why not.
    async fn ready(
        &self,
        name: &str,
        wanted: &Wanted,
        plan: &str,
    ) -> Result<(MachineSpec, String), NotReady> {
        let machines = load_registry(&self.registry)
            .map_err(|error| NotReady::new("no list", format!("{error:#}")))?;
        let Some(spec) = machines
            .into_iter()
            .find(|machine| machine.name.eq_ignore_ascii_case(name))
        else {
            return Err(NotReady::new(
                "not added",
                format!("{name} isn't among your machines; add it with /machines."),
            ));
        };
        let mut request = MachineRequest::build();
        request.required_tools = std::iter::once("git".to_owned())
            .chain(wanted.tools.iter().cloned())
            .collect();
        let ask = CheckRequest::new(&spec.folder).for_plan(plan, &wanted.tools);
        // A rule the machine can't meet needs no connection.
        let outcome = if spec.use_for.allows(request.work) {
            check_machine(&self.ssh, &spec.host, &ask).await
        } else {
            MachineCheckOutcome::Unchecked
        };
        let power = tokio::task::spawn_blocking(|| SystemPowerReader.power_state())
            .await
            .unwrap_or(LocalPowerState::Unknown);
        let found = evaluate_machine(&spec, &outcome, power, &request);
        if let Some(failure) = found.failures.first() {
            let mut why = failure.card_lines(&spec.name).join(" ");
            if let MachineRuleFailure::Offline { detail } = failure
                && !detail.is_empty()
            {
                why.push_str(&format!(" ssh said: {detail}"));
            }
            return Err(NotReady::new(&failure.short_status(), why));
        }
        let summary = match &outcome {
            MachineCheckOutcome::Ready(check) => check.detail_summary(),
            _ => String::new(),
        };
        Ok((spec, summary))
    }

    /// Wait until `wanted`'s machine can take its work.
    pub(super) async fn wait_for(&self, wanted: &Wanted, plan: &str, seen: &Seen) {
        let Some(on) = &wanted.on else {
            return;
        };
        loop {
            let found = self.ready(on, wanted, plan).await;
            seen(on, found.as_ref().err());
            if found.is_ok() {
                return;
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    }

    /// A copy of `root`, in the worktree at `worktree`, on a machine.
    pub(super) fn copy(
        &self,
        spec: &MachineSpec,
        plan: &str,
        copy: &str,
        worktree: &Path,
        root: &Path,
        bring_back: bool,
    ) -> Result<RemoteCopy> {
        RemoteCopy::new(
            self.ssh.clone(),
            spec.clone(),
            plan,
            copy,
            worktree,
            root,
            bring_back,
        )
    }

    /// Take the plan's folder away from each of `names`, as well as each
    /// answers.
    pub(super) async fn clear(&self, names: &BTreeSet<String>, plan: &str) {
        let machines = match load_registry(&self.registry) {
            Ok(machines) => machines,
            Err(error) => {
                tracing::warn!(%error, "could not read the machines to clear");
                return;
            }
        };
        let used = machines
            .iter()
            .filter(|machine| names.contains(&machine.name));
        futures::future::join_all(used.map(|spec| async move {
            if let Err(error) = remove_plan(&self.ssh, spec, plan)
                .await
                .with_context(|| format!("clear {}", spec.name))
            {
                tracing::warn!("could not remove the plan's folder: {error:#}");
            }
        }))
        .await;
    }
}

/// Where `wanted` runs: the machine it names, else this computer when the
/// plan allows it, else the first other machine the plan allows that can.
/// `Err` says why none can.
pub(super) async fn place(
    machines: Option<&PlanMachines>,
    allowed: &[String],
    plan: &str,
    wanted: &Wanted,
    seen: &Seen,
) -> Result<Placed, String> {
    let Some(on) = &wanted.on else {
        return Ok(Placed {
            spec: None,
            why: String::new(),
            from: None,
        });
    };
    let Some(machines) = machines else {
        return Err(format!(
            "{on} can't be reached: this Snout has no list of machines"
        ));
    };
    let why = if wanted.lost.contains(on) {
        format!("{on} stopped answering.")
    } else {
        let found = machines.ready(on, wanted, plan).await;
        seen(on, found.as_ref().err());
        match found {
            Ok((spec, why)) => {
                return Ok(Placed {
                    spec: Some(spec),
                    why,
                    from: None,
                });
            }
            Err(not) if wanted.wait => return Err(not.why),
            Err(not) => not.why,
        }
    };
    if allowed.is_empty() || allowed.iter().any(|name| name == HERE) {
        return Ok(Placed {
            spec: None,
            why,
            from: Some(on.clone()),
        });
    }
    let mut reasons = vec![why.clone()];
    for name in allowed {
        if name == on || wanted.lost.contains(name) {
            continue;
        }
        let found = machines.ready(name, wanted, plan).await;
        seen(name, found.as_ref().err());
        match found {
            Ok((spec, _)) => {
                return Ok(Placed {
                    spec: Some(spec),
                    why,
                    from: Some(on.clone()),
                });
            }
            Err(not) => reasons.push(not.why),
        }
    }
    Err(format!(
        "No machine the plan allows can take it. {}",
        reasons.join(" ")
    ))
}

/// The program a check starts with, when its name says what it needs.
pub(super) fn tool_of(command: &str) -> Vec<String> {
    command
        .split_whitespace()
        .find(|word| !word.contains('='))
        .filter(|word| is_safe_tool_name(word))
        .map(|word| vec![word.to_owned()])
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_needs_the_program_it_starts_with() {
        assert_eq!(tool_of("cargo test --workspace"), ["cargo"]);
        assert_eq!(tool_of("RUSTFLAGS=-Dwarnings cargo test"), ["cargo"]);
        assert!(tool_of("./scripts/check.sh").is_empty());
        assert!(tool_of("(cd site && pnpm test)").is_empty());
    }

    #[tokio::test]
    async fn work_with_no_machine_runs_here_and_a_named_one_needs_the_list() {
        let here = place(None, &[], "plan", &Wanted::default(), &|_, _| ()).await;
        assert_eq!(here.map(|placed| placed.machine()), Ok(None));
        let wanted = Wanted {
            on: Some("build-box".to_owned()),
            ..Wanted::default()
        };
        let refused = place(None, &[], "plan", &wanted, &|_, _| ()).await;
        assert!(refused.is_err_and(|why| why.contains("build-box")));
    }
}
