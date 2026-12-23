//! Planner-facing machine availability API.
//!
//! The plan runner (RFC-122 P2/P3) calls this module to check machines before a
//! plan or task starts, ask which machines can build or run now, and obtain the
//! exact failure reasons shown on a machine's card when a rule stops holding.

use std::collections::HashMap;

use agenkitty_core::{
    LocalPowerState, MachineAvailability, MachineCheckOutcome, MachineRequest, MachineRuleFailure,
    MachineSpec, WorkKind, evaluate_machine,
};

use super::check::{CheckRequest, check_machine};
use super::local::PowerReader;
use super::ssh::SshRunner;

/// Snapshot of registered machines, their latest read-only SSH checks, and this
/// computer's power state.
#[derive(Clone, Debug, Default)]
pub struct MachineInventory {
    machines: Vec<MachineSpec>,
    checks: HashMap<String, MachineCheckOutcome>,
    power: LocalPowerState,
}

impl MachineInventory {
    pub fn new(machines: Vec<MachineSpec>, power: LocalPowerState) -> Self {
        Self {
            machines,
            checks: HashMap::new(),
            power,
        }
    }

    pub fn machines(&self) -> &[MachineSpec] {
        &self.machines
    }

    pub fn power(&self) -> LocalPowerState {
        self.power
    }

    pub fn set_power(&mut self, power: LocalPowerState) {
        self.power = power;
    }

    pub fn refresh_power(&mut self, reader: &dyn PowerReader) {
        self.power = reader.power_state();
    }

    pub fn record_check(&mut self, name: impl Into<String>, outcome: MachineCheckOutcome) {
        self.checks.insert(name.into(), outcome);
    }

    pub fn check_outcome(&self, name: &str) -> &MachineCheckOutcome {
        self.checks
            .get(name)
            .unwrap_or(&MachineCheckOutcome::Unchecked)
    }

    /// Run a read-only SSH check on one registered machine by name.
    pub async fn check_one(
        &mut self,
        runner: &dyn SshRunner,
        name: &str,
        extra_tools: &[String],
        remote: Option<(&str, &str)>,
    ) -> Option<MachineCheckOutcome> {
        let spec = self
            .machines
            .iter()
            .find(|machine| machine.name.eq_ignore_ascii_case(name))?
            .clone();
        let mut request = CheckRequest::new(&spec.folder).with_extra_tools(extra_tools);
        request = match remote {
            Some((label, url)) => request.with_remote(label, url),
            None => request.without_remote(),
        };
        let outcome = check_machine(runner, &spec.host, &request).await;
        self.checks.insert(spec.name, outcome.clone());
        Some(outcome)
    }

    /// Run a read-only SSH check on every registered machine.
    pub async fn check_all(
        &mut self,
        runner: &dyn SshRunner,
        extra_tools: &[String],
        remote: Option<(&str, &str)>,
    ) {
        let specs = self.machines.clone();
        for spec in specs {
            let mut request = CheckRequest::new(&spec.folder).with_extra_tools(extra_tools);
            request = match remote {
                Some((label, url)) => request.with_remote(label, url),
                None => request.without_remote(),
            };
            let outcome = check_machine(runner, &spec.host, &request).await;
            self.checks.insert(spec.name, outcome);
        }
    }

    /// Evaluate every registered machine against `request`.
    ///
    /// Usable machines come first. For [`WorkKind::Build`], usable machines are
    /// ordered by most free cores descending, matching RFC-122's placement rule.
    pub fn evaluate(&self, request: &MachineRequest) -> Vec<MachineAvailability> {
        let mut results: Vec<MachineAvailability> = self
            .machines
            .iter()
            .map(|spec| {
                let outcome = self.check_outcome(&spec.name);
                evaluate_machine(spec, outcome, self.power, request)
            })
            .collect();
        results.sort_by(|left, right| {
            right.usable.cmp(&left.usable).then_with(|| {
                if request.work == WorkKind::Build && left.usable && right.usable {
                    right
                        .free_cores
                        .partial_cmp(&left.free_cores)
                        .unwrap_or(std::cmp::Ordering::Equal)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
        });
        results
    }

    /// Convenience helper: which machines can build right now, and why not for
    /// the rest.
    pub fn evaluate_for_build(
        &self,
        allowed_machines: Option<Vec<String>>,
        required_tools: Vec<String>,
        required_remotes: Vec<String>,
    ) -> Vec<MachineAvailability> {
        self.evaluate(&MachineRequest {
            work: WorkKind::Build,
            allowed_machines,
            required_tools,
            required_remotes,
        })
    }

    /// Convenience helper: which machines can take long-lived `run` work right
    /// now, and why not for the rest.
    pub fn evaluate_for_run(
        &self,
        allowed_machines: Option<Vec<String>>,
        required_tools: Vec<String>,
        required_remotes: Vec<String>,
    ) -> Vec<MachineAvailability> {
        self.evaluate(&MachineRequest {
            work: WorkKind::Run,
            allowed_machines,
            required_tools,
            required_remotes,
        })
    }

    /// Why a named machine cannot currently take `request` (empty if usable).
    pub fn failures_for(&self, name: &str, request: &MachineRequest) -> Vec<MachineRuleFailure> {
        let Some(spec) = self
            .machines
            .iter()
            .find(|machine| machine.name.eq_ignore_ascii_case(name))
        else {
            return vec![MachineRuleFailure::NotAllowed];
        };
        evaluate_machine(spec, self.check_outcome(&spec.name), self.power, request).failures
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    use agenkitty_core::{MachineUse, MachineWhen, ParsedHostTarget};
    use anyhow::Result;

    use super::*;
    use crate::machines::ssh::SshCommandOutput;

    struct FakeSsh {
        replies: HashMap<String, SshCommandOutput>,
    }

    impl SshRunner for FakeSsh {
        fn run<'a>(
            &'a self,
            target: &'a ParsedHostTarget,
            _remote_script: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<SshCommandOutput>> + Send + 'a>> {
            let reply = self
                .replies
                .get(&target.destination)
                .cloned()
                .unwrap_or_else(|| SshCommandOutput {
                    status_code: Some(255),
                    stdout: String::new(),
                    stderr: "ssh: connect to host: Connection refused\n".to_owned(),
                    elapsed: Duration::from_millis(100),
                });
            Box::pin(async move { Ok(reply) })
        }
    }

    fn ok_output(
        cores: u32,
        load: &str,
        active_plans: u32,
        has_ast_grep: bool,
    ) -> SshCommandOutput {
        let ag = if has_ast_grep {
            "found|0.43.0"
        } else {
            "missing|"
        };
        SshCommandOutput {
            status_code: Some(0),
            stdout: format!(
                "AGK_CHECK_BEGIN\n\
                 OS=Ubuntu 24.04.1 LTS\n\
                 UNAME=Linux 6.8.0\n\
                 CORES={cores}\n\
                 MEM_BYTES=66571993088\n\
                 DISK_FREE_BYTES=440234147840\n\
                 LOAD_1M={load}\n\
                 GPU=\n\
                 ACTIVE_PLANS={active_plans}\n\
                 TOOL=git|found|git version 2.49.0\n\
                 TOOL=cargo|found|cargo 1.95.0\n\
                 TOOL=rsync|found|\n\
                 TOOL=ast-grep|{ag}\n\
                 TOOL=sh|found|\n\
                 SUDO=no\n\
                 AGK_CHECK_END\n"
            ),
            stderr: String::new(),
            elapsed: Duration::from_millis(200),
        }
    }

    #[tokio::test]
    async fn ranks_usable_build_machines_by_free_cores_and_explains_failures() {
        let specs = vec![
            MachineSpec {
                name: "build-small".to_owned(),
                host: "build-small".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Build,
                when: MachineWhen::Always,
            },
            MachineSpec {
                name: "build-big".to_owned(),
                host: "build-big".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Both,
                when: MachineWhen::Idle,
            },
            MachineSpec {
                name: "build-busy".to_owned(),
                host: "build-busy".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Build,
                when: MachineWhen::Idle,
            },
            MachineSpec {
                name: "gpu-1".to_owned(),
                host: "gpu-1".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Run,
                when: MachineWhen::Always,
            },
            MachineSpec {
                name: "battery-box".to_owned(),
                host: "battery-box".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Build,
                when: MachineWhen::OnBattery,
            },
            MachineSpec {
                name: "mini".to_owned(),
                host: "mini".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Build,
                when: MachineWhen::Always,
            },
        ];

        let mut replies = HashMap::new();
        replies.insert("build-small".to_owned(), ok_output(8, "0.5", 0, true));
        replies.insert("build-big".to_owned(), ok_output(16, "0.4", 0, false));
        replies.insert("build-busy".to_owned(), ok_output(16, "16.0", 0, true));
        replies.insert("gpu-1".to_owned(), ok_output(8, "0.2", 0, true));
        replies.insert("battery-box".to_owned(), ok_output(12, "0.1", 0, true));
        // `mini` intentionally omitted -> offline.
        let ssh = FakeSsh { replies };

        let mut inventory = MachineInventory::new(specs, LocalPowerState::OnPower);
        inventory.check_all(&ssh, &[], None).await;

        let build = inventory.evaluate_for_build(None, vec!["cargo".to_owned()], Vec::new());
        // Usable first: build-big (15.6 free cores) before build-small (7.5 free cores).
        assert_eq!(build[0].name, "build-big");
        assert!(build[0].usable);
        assert_eq!(build[1].name, "build-small");
        assert!(build[1].usable);

        // Verify each failure reason.
        let busy = build.iter().find(|m| m.name == "build-busy").unwrap();
        assert!(!busy.usable);
        assert!(matches!(
            busy.primary_failure(),
            Some(MachineRuleFailure::BusyLoad { cores: 16, .. })
        ));

        let gpu = build.iter().find(|m| m.name == "gpu-1").unwrap();
        assert!(!gpu.usable);
        assert_eq!(
            gpu.primary_failure(),
            Some(&MachineRuleFailure::UseMismatch {
                required: WorkKind::Build,
                configured: MachineUse::Run,
            })
        );

        let battery = build.iter().find(|m| m.name == "battery-box").unwrap();
        assert!(!battery.usable);
        assert_eq!(
            battery.primary_failure(),
            Some(&MachineRuleFailure::LocalOnPower)
        );

        let mini = build.iter().find(|m| m.name == "mini").unwrap();
        assert!(!mini.usable);
        assert!(matches!(
            mini.primary_failure(),
            Some(MachineRuleFailure::Offline { .. })
        ));

        // Requiring `ast-grep` disqualifies `build-big` and leaves `build-small`.
        let with_ag = inventory.evaluate_for_build(None, vec!["ast-grep".to_owned()], Vec::new());
        assert_eq!(with_ag[0].name, "build-small");
        assert!(with_ag[0].usable);
        let big = with_ag.iter().find(|m| m.name == "build-big").unwrap();
        assert_eq!(
            big.primary_failure(),
            Some(&MachineRuleFailure::MissingTools(vec![
                "ast-grep".to_owned()
            ]))
        );

        // Switching local computer to battery makes `battery-box` usable.
        inventory.set_power(LocalPowerState::OnBattery);
        assert!(
            inventory
                .failures_for("battery-box", &MachineRequest::build())
                .is_empty()
        );
    }
}
