//! UI-facing contracts for `/machines`: machine rows, read-only SSH check
//! reports, rule-failure descriptions, `~/.ssh/config` host completions, and
//! host-owned persistence and checking traits.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime};

/// Reserved name for this computer.
pub const LOCAL_MACHINE_NAME: &str = "here";

/// Default remote folder pre-filled in `+ Add machine`.
pub const DEFAULT_MACHINE_FOLDER: &str = "~/snout-work";

/// What kind of work a machine may take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MachineUse {
    #[default]
    Build,
    Run,
    Both,
}

impl MachineUse {
    pub const ALL: [Self; 3] = [Self::Build, Self::Run, Self::Both];

    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "build on",
            Self::Run => "run on",
            Self::Both => "both",
        }
    }
}

/// When a plan may send work to a machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MachineWhen {
    Always,
    #[default]
    Idle,
    OnBattery,
}

impl MachineWhen {
    pub const ALL: [Self; 3] = [Self::Always, Self::Idle, Self::OnBattery];

    pub fn label(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Idle => "when idle",
            Self::OnBattery => "when this computer is on battery",
        }
    }

    pub fn list_suffix(self) -> Option<&'static str> {
        match self {
            Self::Always => None,
            Self::Idle => Some("when idle"),
            Self::OnBattery => Some("on battery"),
        }
    }
}

/// Power state of this computer, used for the `when this computer is on battery` rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LocalPower {
    OnPower,
    OnBattery,
    #[default]
    Unknown,
}

/// One tool checked over SSH with `command -v`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineToolReport {
    pub name: String,
    pub found: bool,
    pub version: Option<String>,
}

impl MachineToolReport {
    pub fn display_label(&self) -> String {
        match &self.version {
            Some(version) if !version.is_empty() => format!("{} {version}", self.name),
            _ => self.name.clone(),
        }
    }
}

/// Whether `git ls-remote` reached a remote from the machine, read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineRemoteReport {
    pub target: String,
    pub reachable: bool,
}

/// Snapshot returned by a successful read-only SSH check.
#[derive(Clone, Debug, PartialEq)]
pub struct MachineCheckReport {
    pub os: String,
    pub cores: u32,
    pub memory_bytes: u64,
    pub disk_free_bytes: u64,
    pub load_1m: f64,
    pub gpu: Option<String>,
    pub active_plans: u32,
    pub tools: Vec<MachineToolReport>,
    pub remotes: Vec<MachineRemoteReport>,
    pub has_sudo: bool,
    pub known_host: bool,
    pub elapsed_ms: u64,
}

impl MachineCheckReport {
    /// Hardware summary for the `/machines` list row.
    pub fn list_summary(&self) -> String {
        let cores = format_cores(self.cores);
        match self.gpu.as_deref().filter(|gpu| !gpu.trim().is_empty()) {
            Some(gpu) => format!(
                "{cores} · {} · {}",
                gpu.trim(),
                format_storage(self.disk_free_bytes)
            ),
            None => format!(
                "{cores} · {} · {} free",
                format_memory(self.memory_bytes),
                format_storage(self.disk_free_bytes)
            ),
        }
    }

    /// Detailed summary line for the Add/Edit machine form.
    pub fn detail_summary(&self) -> String {
        let mut parts = vec![self.os.trim().to_owned(), format_cores(self.cores)];
        if let Some(gpu) = self.gpu.as_deref().filter(|gpu| !gpu.trim().is_empty()) {
            parts.push(gpu.trim().to_owned());
        }
        parts.push(format_memory(self.memory_bytes));
        parts.push(format!("{} free", format_storage(self.disk_free_bytes)));
        parts.push(format!(
            "load {} of {}",
            format_load(self.load_1m),
            self.cores
        ));
        parts.join(" · ")
    }

    pub fn elapsed_label(&self) -> String {
        format_elapsed(self.elapsed_ms)
    }
}

/// Result of running a read-only SSH check on a host and folder.
#[derive(Clone, Debug, PartialEq)]
pub enum MachineCheckResult {
    Ready(MachineCheckReport),
    UnknownHostKey { detail: String, elapsed_ms: u64 },
    Offline { detail: String },
    ParseError { detail: String, elapsed_ms: u64 },
}

/// Why a machine's rule does not currently hold, for its row badge and card.
#[derive(Clone, Debug, PartialEq)]
pub enum MachineRuleIssue {
    Offline { detail: String },
    UnknownHostKey { detail: String },
    ParseError { detail: String },
    BusyOtherPlan { active_plans: u32 },
    BusyLoad { load_1m: f64, cores: u32 },
    LocalOnPower,
    BatteryUnknown,
}

impl MachineRuleIssue {
    /// Compact badge shown on the right of a machine row.
    pub fn short_status(&self) -> String {
        match self {
            Self::Offline { .. } => "no answer".to_owned(),
            Self::UnknownHostKey { .. } => "unknown host key".to_owned(),
            Self::ParseError { .. } => "check error".to_owned(),
            Self::BusyOtherPlan { active_plans } => {
                if *active_plans == 1 {
                    "busy · 1 plan".to_owned()
                } else {
                    format!("busy · {active_plans} plans")
                }
            }
            Self::BusyLoad { load_1m, cores } => {
                format!("busy · load {} of {cores}", format_load(*load_1m))
            }
            Self::LocalOnPower => "on power".to_owned(),
            Self::BatteryUnknown => "battery unknown".to_owned(),
        }
    }

    /// Card explanation lines matching Board Step D.
    pub fn card_lines(&self, name: &str) -> Vec<String> {
        match self {
            Self::Offline { .. } => vec![format!("{name} is offline and did not answer.")],
            Self::UnknownHostKey { .. } => vec![
                format!("{name}'s host key is not in known_hosts."),
                "Snout never accepts a new host key for you.".to_owned(),
            ],
            Self::ParseError { detail } => vec![
                format!("{name}'s check output could not be read."),
                detail.clone(),
            ],
            Self::BusyOtherPlan { active_plans } => {
                let plans = if *active_plans == 1 {
                    "another plan".to_owned()
                } else {
                    format!("{active_plans} other plans")
                };
                vec![
                    format!("{name} is busy with {plans},"),
                    "and its rule is when idle.".to_owned(),
                ]
            }
            Self::BusyLoad { load_1m, cores } => vec![
                format!("{name} is busy, load {} of {cores},", format_load(*load_1m)),
                "and its rule is when idle.".to_owned(),
            ],
            Self::LocalOnPower => vec![
                "This computer is on power,".to_owned(),
                format!("and {name}'s rule is {}.", MachineWhen::OnBattery.label()),
            ],
            Self::BatteryUnknown => vec![
                "Could not read this computer's power state,".to_owned(),
                format!("and {name}'s rule is {}.", MachineWhen::OnBattery.label()),
            ],
        }
    }

    pub fn is_fault(&self) -> bool {
        matches!(
            self,
            Self::Offline { .. } | Self::UnknownHostKey { .. } | Self::ParseError { .. }
        )
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, Self::BusyLoad { .. } | Self::BusyOtherPlan { .. })
    }
}

/// Evaluate a machine's `when` rule against a check report and local power state.
pub fn check_when_rule(
    when: MachineWhen,
    report: &MachineCheckReport,
    power: LocalPower,
) -> Option<MachineRuleIssue> {
    match when {
        MachineWhen::Always => None,
        MachineWhen::Idle => {
            if report.active_plans > 0 {
                Some(MachineRuleIssue::BusyOtherPlan {
                    active_plans: report.active_plans,
                })
            } else if report.cores == 0 || report.load_1m >= f64::from(report.cores) {
                Some(MachineRuleIssue::BusyLoad {
                    load_1m: report.load_1m,
                    cores: report.cores,
                })
            } else {
                None
            }
        }
        MachineWhen::OnBattery => match power {
            LocalPower::OnBattery => None,
            LocalPower::OnPower => Some(MachineRuleIssue::LocalOnPower),
            LocalPower::Unknown => Some(MachineRuleIssue::BatteryUnknown),
        },
    }
}

/// This computer (`here`), always shown first in `/machines`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalMachine {
    pub host_label: String,
    pub summary: String,
    pub power: LocalPower,
}

impl Default for LocalMachine {
    fn default() -> Self {
        Self {
            host_label: "local".to_owned(),
            summary: String::new(),
            power: LocalPower::Unknown,
        }
    }
}

/// One saved remote machine listed in `/machines`.
#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    pub name: String,
    pub host: String,
    /// Display address resolved from `~/.ssh/config` (e.g. `mambisi@build-box`).
    pub address: String,
    pub folder: String,
    pub use_for: MachineUse,
    pub when: MachineWhen,
    pub offline: bool,
    /// When the machine last answered a check, kept between runs by the host.
    pub last_answered: Option<SystemTime>,
    pub check: Option<MachineCheckReport>,
    pub check_error: Option<String>,
    pub unknown_host_key: bool,
    pub parse_error: Option<String>,
}

impl Machine {
    pub fn use_and_when_label(&self) -> String {
        match self.when.list_suffix() {
            Some(when) => format!("{} · {when}", self.use_for.label()),
            None => self.use_for.label().to_owned(),
        }
    }

    pub fn spec_summary(&self) -> String {
        if self.offline {
            match self.last_answered {
                Some(when) => format!("last answered {}", answered_ago(when, SystemTime::now())),
                None => "not answered yet".to_owned(),
            }
        } else if let Some(report) = &self.check {
            report.list_summary()
        } else {
            "not checked yet".to_owned()
        }
    }

    pub fn rule_issue(&self, local_power: LocalPower) -> Option<MachineRuleIssue> {
        if self.unknown_host_key {
            return Some(MachineRuleIssue::UnknownHostKey {
                detail: self.check_error.clone().unwrap_or_default(),
            });
        }
        if let Some(detail) = &self.parse_error {
            return Some(MachineRuleIssue::ParseError {
                detail: detail.clone(),
            });
        }
        if self.offline {
            return Some(MachineRuleIssue::Offline {
                detail: self.check_error.clone().unwrap_or_default(),
            });
        }
        let report = self.check.as_ref()?;
        check_when_rule(self.when, report, local_power)
    }

    /// Whether a check has said anything about this machine yet.
    pub fn is_checked(&self) -> bool {
        self.offline || self.check.is_some()
    }

    /// Take the check status of `earlier`, such as after an edit that kept
    /// its host and folder.
    pub fn keep_status(&mut self, earlier: &Self) {
        self.offline = earlier.offline;
        self.last_answered = earlier.last_answered;
        self.check = earlier.check.clone();
        self.check_error = earlier.check_error.clone();
        self.unknown_host_key = earlier.unknown_host_key;
        self.parse_error = earlier.parse_error.clone();
    }

    /// Apply a fresh SSH check result to this machine entry, checked at `at`.
    pub fn apply_check(&mut self, result: MachineCheckResult, at: SystemTime) {
        match result {
            MachineCheckResult::Ready(report) => {
                self.offline = false;
                self.unknown_host_key = false;
                self.parse_error = None;
                self.check_error = None;
                self.last_answered = Some(at);
                self.check = Some(report);
            }
            MachineCheckResult::UnknownHostKey { detail, .. } => {
                self.offline = true;
                self.unknown_host_key = true;
                self.parse_error = None;
                self.check_error = Some(detail);
            }
            MachineCheckResult::Offline { detail } => {
                self.offline = true;
                self.unknown_host_key = false;
                self.parse_error = None;
                self.check_error = Some(detail);
            }
            MachineCheckResult::ParseError { detail, .. } => {
                self.offline = true;
                self.unknown_host_key = false;
                self.parse_error = Some(detail.clone());
                self.check_error = Some(detail);
            }
        }
    }
}

/// One `~/.ssh/config` host candidate for tab completion in `+ Add machine`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshHostOption {
    pub alias: String,
    pub address: String,
}

/// Values edited in the Add / Edit machine form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineDraft {
    pub name: String,
    pub host: String,
    pub folder: String,
    pub use_for: MachineUse,
    pub when: MachineWhen,
}

/// Saves machines added, edited, or removed in `/machines`.
pub trait MachineStore {
    fn add(&self, draft: &MachineDraft, check: &MachineCheckReport) -> anyhow::Result<Machine>;
    fn update(
        &self,
        index: usize,
        draft: &MachineDraft,
        check: Option<&MachineCheckReport>,
    ) -> anyhow::Result<Machine>;
    fn remove(&self, index: usize) -> anyhow::Result<()>;
    /// Remember that `name` answered a check at `at`, for "last answered".
    fn answered(&self, _name: &str, _at: SystemTime) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Runs a read-only SSH check against `(host, folder)`.
pub type MachineChecker =
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = MachineCheckResult>>>;

/// Derive a default machine name from a typed host string.
pub fn derive_machine_name(host: &str) -> String {
    let trimmed = host.trim();
    let without_user = trimmed.split_once('@').map_or(trimmed, |(_, rest)| rest);
    let without_port = if let Some(rest) = without_user.strip_prefix('[') {
        rest.split_once(']').map_or(rest, |(addr, _)| addr)
    } else if without_user.matches(':').count() == 1 {
        without_user
            .split_once(':')
            .map_or(without_user, |(addr, _)| addr)
    } else {
        without_user
    };
    without_port
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        .skip_while(|ch| *ch == '-')
        .collect()
}

/// Match `prefix` against `~/.ssh/config` hosts, cycling by `cycle`.
pub fn complete_ssh_host(prefix: &str, hosts: &[SshHostOption], cycle: usize) -> Option<String> {
    let lower = prefix.trim().to_ascii_lowercase();
    let matches: Vec<&str> = hosts
        .iter()
        .map(|entry| entry.alias.as_str())
        .filter(|alias| lower.is_empty() || alias.to_ascii_lowercase().starts_with(&lower))
        .collect();
    if matches.is_empty() {
        return None;
    }
    Some(matches[cycle % matches.len()].to_owned())
}

/// How long ago `at` was, as the machine list says it.
pub(crate) fn answered_ago(at: SystemTime, now: SystemTime) -> String {
    let minutes = now.duration_since(at).unwrap_or(Duration::ZERO).as_secs() / 60;
    match minutes {
        0 => "just now".to_owned(),
        1..60 => format!("{minutes}m ago"),
        60..1440 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}

pub(crate) fn format_elapsed(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.0)
}

fn format_load(load: f64) -> String {
    let rounded = (load * 10.0).round() / 10.0;
    if (rounded - rounded.trunc()).abs() < 0.05 && rounded >= 1.0 {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    }
}

fn format_cores(cores: u32) -> String {
    if cores == 1 {
        "1 core".to_owned()
    } else {
        format!("{cores} cores")
    }
}

fn format_memory(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        let gb = (bytes as f64 / GIB as f64).round() as u64;
        format!("{gb} GB")
    } else {
        let mb = (bytes as f64 / MIB as f64).round() as u64;
        format!("{mb} MB")
    }
}

fn format_storage(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;
    if bytes >= TIB {
        let tb = bytes as f64 / TIB as f64;
        format!("{tb:.1} TB")
    } else if bytes >= GIB {
        let gb = (bytes as f64 / GIB as f64).round() as u64;
        format!("{gb} GB")
    } else {
        let mb = (bytes as f64 / MIB as f64).round() as u64;
        format!("{mb} MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_answered_reads_as_an_age_that_grows() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let after = |secs| at + Duration::from_secs(secs);
        assert_eq!(answered_ago(at, after(20)), "just now");
        assert_eq!(answered_ago(at, after(5 * 60)), "5m ago");
        assert_eq!(answered_ago(at, after(3 * 3600)), "3h ago");
        assert_eq!(answered_ago(at, after(2 * 86_400)), "2d ago");
        // A clock that went back reads as now rather than failing.
        assert_eq!(answered_ago(after(60), at), "just now");
    }
}
