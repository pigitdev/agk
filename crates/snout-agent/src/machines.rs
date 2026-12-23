//! Wasm-safe contracts for `/machines`: registry entries, read-only SSH check
//! results, power state, rule evaluation, and rule-failure descriptions.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The reserved name for this computer. It is always present and cannot be
/// added to or removed from `machines.toml`.
pub const LOCAL_MACHINE_NAME: &str = "here";

/// Default remote working folder for plan copies on a machine.
pub const DEFAULT_MACHINE_FOLDER: &str = "~/snout-work";

/// What kind of work a machine may take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MachineUse {
    /// Task files are copied there, builds and tests run there, and diffs come back.
    #[default]
    Build,
    /// Long-lived work (such as a preview or GPU job) starts and runs there.
    Run,
    /// May take both build/test work and long-lived run work.
    Both,
}

impl MachineUse {
    pub const ALL: [Self; 3] = [Self::Build, Self::Run, Self::Both];

    pub fn allows(self, work: WorkKind) -> bool {
        match (self, work) {
            (Self::Both, _) | (Self::Build, WorkKind::Build) | (Self::Run, WorkKind::Run) => true,
            (Self::Build, WorkKind::Run) | (Self::Run, WorkKind::Build) => false,
        }
    }

    /// Short label as shown in `/machines`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "build on",
            Self::Run => "run on",
            Self::Both => "both",
        }
    }
}

/// Kind of work the planner is placing on a machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkKind {
    Build,
    Run,
}

impl WorkKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "build on",
            Self::Run => "run on",
        }
    }
}

/// When a plan is allowed to send work to a machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MachineWhen {
    /// Any time the machine answers and meets the work's tool requirements.
    Always,
    /// No other Snout plan is using the machine and its 1-minute load average is
    /// below its core count.
    #[default]
    Idle,
    /// Only when this computer is running on battery.
    OnBattery,
}

impl MachineWhen {
    pub const ALL: [Self; 3] = [Self::Always, Self::Idle, Self::OnBattery];

    /// Full label as shown in the `/machines` form and rule cards.
    pub fn label(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Idle => "when idle",
            Self::OnBattery => "when this computer is on battery",
        }
    }

    /// Compact suffix for the `/machines` list row, omitted for `Always`.
    pub fn list_suffix(self) -> Option<&'static str> {
        match self {
            Self::Always => None,
            Self::Idle => Some("when idle"),
            Self::OnBattery => Some("on battery"),
        }
    }
}

/// One `[[machine]]` entry in `<config>/machines.toml`.
///
/// Unknown keys are rejected (`deny_unknown_fields`): Snout stores no SSH keys
/// or passwords in this file, and typos must never be ignored silently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineSpec {
    pub name: String,
    /// An `~/.ssh/config` alias, or `user@host[:port]`.
    pub host: String,
    /// Base directory on the machine where each plan gets its own copy.
    pub folder: String,
    #[serde(rename = "use")]
    pub use_for: MachineUse,
    pub when: MachineWhen,
}

/// Top-level shape of `<config>/machines.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachinesFile {
    #[serde(default, rename = "machine", skip_serializing_if = "Vec::is_empty")]
    pub machines: Vec<MachineSpec>,
}

/// Why a machine entry or `machines.toml` file was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineValidationError {
    EmptyName,
    ReservedName,
    InvalidName(String),
    DuplicateName(String),
    EmptyHost,
    InvalidHost(String),
    InvalidPort(String),
    EmptyFolder,
    InvalidFolder(String),
}

impl fmt::Display for MachineValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => f.write_str("machine name cannot be empty"),
            Self::ReservedName => {
                write!(f, "`{LOCAL_MACHINE_NAME}` is reserved for this computer")
            }
            Self::InvalidName(name) => write!(
                f,
                "invalid machine name `{name}`: use letters, digits, `.`, `_`, or `-`, and do not start with `-`"
            ),
            Self::DuplicateName(name) => {
                write!(f, "duplicate machine name `{name}` in machines.toml")
            }
            Self::EmptyHost => f.write_str("machine host cannot be empty"),
            Self::InvalidHost(host) => write!(
                f,
                "invalid SSH host `{host}`: cannot contain whitespace, control characters, or start with `-`"
            ),
            Self::InvalidPort(host) => {
                write!(f, "invalid SSH port in host `{host}`")
            }
            Self::EmptyFolder => f.write_str("machine folder cannot be empty"),
            Self::InvalidFolder(folder) => write!(
                f,
                "invalid machine folder `{folder}`: cannot contain control characters or NUL bytes"
            ),
        }
    }
}

impl std::error::Error for MachineValidationError {}

/// Parsed SSH destination and optional explicit port from a `host` field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHostTarget {
    pub destination: String,
    pub port: Option<u16>,
}

impl MachineSpec {
    /// Validate name, host, and folder strictly.
    pub fn validate(&self) -> Result<(), MachineValidationError> {
        validate_machine_name(&self.name)?;
        parse_host_target(&self.host)?;
        validate_machine_folder(&self.folder)?;
        Ok(())
    }

    /// Parse `self.host` into an SSH destination and optional port.
    pub fn host_target(&self) -> Result<ParsedHostTarget, MachineValidationError> {
        parse_host_target(&self.host)
    }

    /// Format the use + when summary shown on the `/machines` list row.
    pub fn use_and_when_label(&self) -> String {
        match self.when.list_suffix() {
            Some(when) => format!("{} · {when}", self.use_for.label()),
            None => self.use_for.label().to_owned(),
        }
    }
}

impl MachinesFile {
    /// Validate every entry and reject duplicate machine names (case-insensitive).
    pub fn validate(&self) -> Result<(), MachineValidationError> {
        let mut seen: Vec<String> = Vec::with_capacity(self.machines.len());
        for machine in &self.machines {
            machine.validate()?;
            let normalized = machine.name.to_ascii_lowercase();
            if seen.contains(&normalized) {
                return Err(MachineValidationError::DuplicateName(machine.name.clone()));
            }
            seen.push(normalized);
        }
        Ok(())
    }
}

/// Validate a machine name: non-empty, not `here`, no whitespace/control/slashes,
/// and never starting with `-`.
pub fn validate_machine_name(name: &str) -> Result<(), MachineValidationError> {
    if name.is_empty() || name.trim() != name {
        return Err(if name.trim().is_empty() {
            MachineValidationError::EmptyName
        } else {
            MachineValidationError::InvalidName(name.to_owned())
        });
    }
    if name.eq_ignore_ascii_case(LOCAL_MACHINE_NAME) {
        return Err(MachineValidationError::ReservedName);
    }
    if name.starts_with('-')
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(MachineValidationError::InvalidName(name.to_owned()));
    }
    Ok(())
}

/// Validate a remote working folder path.
pub fn validate_machine_folder(folder: &str) -> Result<(), MachineValidationError> {
    if folder.trim().is_empty() {
        return Err(MachineValidationError::EmptyFolder);
    }
    if folder != folder.trim() || folder.chars().any(char::is_control) {
        return Err(MachineValidationError::InvalidFolder(folder.to_owned()));
    }
    Ok(())
}

/// Parse an SSH host specification (`alias`, `user@host`, `user@host:port`,
/// `[::1]:port`, or `user@[::1]:port`) while rejecting whitespace, control
/// characters, option injection (leading `-`), or invalid ports.
pub fn parse_host_target(raw: &str) -> Result<ParsedHostTarget, MachineValidationError> {
    if raw.trim().is_empty() {
        return Err(MachineValidationError::EmptyHost);
    }
    if raw != raw.trim()
        || raw.starts_with('-')
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(MachineValidationError::InvalidHost(raw.to_owned()));
    }
    let (user_prefix, host_part) = match raw.split_once('@') {
        Some((user, rest)) => {
            if user.is_empty() || rest.is_empty() || user.starts_with('-') {
                return Err(MachineValidationError::InvalidHost(raw.to_owned()));
            }
            (Some(user), rest)
        }
        None => (None, raw),
    };
    if host_part.starts_with('-') {
        return Err(MachineValidationError::InvalidHost(raw.to_owned()));
    }

    let (hostname, port) = if let Some(after_open) = host_part.strip_prefix('[') {
        let Some((addr, remainder)) = after_open.split_once(']') else {
            return Err(MachineValidationError::InvalidHost(raw.to_owned()));
        };
        if addr.is_empty() {
            return Err(MachineValidationError::InvalidHost(raw.to_owned()));
        }
        if remainder.is_empty() {
            (addr, None)
        } else if let Some(port_text) = remainder.strip_prefix(':') {
            let port = parse_port(port_text, raw)?;
            (addr, Some(port))
        } else {
            return Err(MachineValidationError::InvalidHost(raw.to_owned()));
        }
    } else if host_part.matches(':').count() == 1
        && let Some((addr, port_text)) = host_part.split_once(':')
    {
        if addr.is_empty() {
            return Err(MachineValidationError::InvalidHost(raw.to_owned()));
        }
        let port = parse_port(port_text, raw)?;
        (addr, Some(port))
    } else {
        (host_part, None)
    };

    if hostname.is_empty() || hostname.starts_with('-') || hostname.contains('@') {
        return Err(MachineValidationError::InvalidHost(raw.to_owned()));
    }
    // Only characters a host name, an address or an SSH alias can hold, so the
    // destination never carries shell syntax to `ssh` or to a login shell.
    let bracketed = host_part.starts_with('[');
    let host_char = |ch: char| {
        ch.is_ascii_alphanumeric()
            || matches!(ch, '.' | '-' | '_')
            || (bracketed && matches!(ch, ':' | '%'))
    };
    let user_char = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_');
    if !hostname.chars().all(host_char)
        || user_prefix.is_some_and(|user| !user.chars().all(user_char))
    {
        return Err(MachineValidationError::InvalidHost(raw.to_owned()));
    }

    let destination = match user_prefix {
        Some(user) => format!("{user}@{hostname}"),
        None => hostname.to_owned(),
    };
    Ok(ParsedHostTarget { destination, port })
}

fn parse_port(text: &str, raw: &str) -> Result<u16, MachineValidationError> {
    if text.is_empty() || !text.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(MachineValidationError::InvalidPort(raw.to_owned()));
    }
    let port: u16 = text
        .parse()
        .map_err(|_| MachineValidationError::InvalidPort(raw.to_owned()))?;
    if port == 0 {
        return Err(MachineValidationError::InvalidPort(raw.to_owned()));
    }
    Ok(port)
}

/// Derive a clean default machine name from a typed host string.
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

/// One tool checked on a machine via `command -v`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineTool {
    pub name: String,
    pub found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

impl MachineTool {
    /// Display label such as `git 2.49` or `rsync`.
    pub fn display_label(&self) -> String {
        match &self.version {
            Some(version) if !version.is_empty() => format!("{} {version}", self.name),
            _ => self.name.clone(),
        }
    }
}

/// Whether `git ls-remote` reached a remote host from the machine, read-only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteReachability {
    pub target: String,
    pub reachable: bool,
}

/// Snapshot produced by one read-only SSH check of a machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MachineCheck {
    pub os: String,
    pub uname: String,
    pub cores: u32,
    pub memory_bytes: u64,
    pub disk_free_bytes: u64,
    pub load_1m: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<String>,
    /// Number of other active Snout plans currently using this machine.
    #[serde(default)]
    pub active_plans: u32,
    #[serde(default)]
    pub tools: Vec<MachineTool>,
    #[serde(default)]
    pub remotes: Vec<RemoteReachability>,
    #[serde(default)]
    pub has_sudo: bool,
    /// Always `true` when produced by Snout's strict `known_hosts` check.
    #[serde(default)]
    pub known_host: bool,
    /// Wall-clock duration of the SSH check in milliseconds.
    #[serde(default)]
    pub elapsed_ms: u64,
}

impl MachineCheck {
    /// Whether the named tool was found on `PATH`.
    pub fn has_tool(&self, name: &str) -> bool {
        self.tools
            .iter()
            .any(|tool| tool.found && tool.name.eq_ignore_ascii_case(name))
    }

    /// Whether the named remote was checked and reachable.
    pub fn reaches_remote(&self, target: &str) -> bool {
        self.remotes
            .iter()
            .any(|remote| remote.reachable && remote.target.eq_ignore_ascii_case(target))
    }

    /// Approximate free cores (`cores - load_1m`, clamped at 0).
    pub fn free_cores(&self) -> f64 {
        (f64::from(self.cores) - self.load_1m).max(0.0)
    }

    /// Compact hardware summary for the `/machines` list row.
    ///
    /// Matches the board:
    /// - `16 cores · 62 GB · 410 GB free`
    /// - `8 cores · RTX 4090 · 1.2 TB` (when a GPU is present)
    pub fn list_summary(&self) -> String {
        let cores = format_cores(self.cores);
        match &self.gpu {
            Some(gpu) if !gpu.trim().is_empty() => {
                format!(
                    "{cores} · {} · {}",
                    gpu.trim(),
                    format_storage(self.disk_free_bytes)
                )
            }
            _ => format!(
                "{cores} · {} · {} free",
                format_memory(self.memory_bytes),
                format_storage(self.disk_free_bytes)
            ),
        }
    }

    /// Full hardware + load line for the Add/Edit machine form.
    ///
    /// Matches the board:
    /// `Ubuntu 24.04 · 16 cores · 62 GB · 410 GB free · load 0.4 of 16`
    pub fn detail_summary(&self) -> String {
        let os = if self.os.trim().is_empty() {
            self.uname.trim()
        } else {
            self.os.trim()
        };
        let mut parts = vec![os.to_owned(), format_cores(self.cores)];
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
}

/// Latest check outcome known for a machine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum MachineCheckOutcome {
    Ready(MachineCheck),
    UnknownHostKey {
        detail: String,
        elapsed_ms: u64,
    },
    Offline {
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_answered: Option<String>,
    },
    ParseError {
        detail: String,
        elapsed_ms: u64,
    },
    #[default]
    Unchecked,
}

/// Power state of this computer, used to evaluate `when = "on-battery"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LocalPowerState {
    OnPower,
    OnBattery,
    #[default]
    Unknown,
}

impl LocalPowerState {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::OnPower => "on power",
            Self::OnBattery => "on battery",
            Self::Unknown => "power unknown",
        }
    }
}

/// Why a machine cannot take a task or check right now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MachineRuleFailure {
    /// The machine is not in the plan's allowed `machines` list.
    NotAllowed,
    /// The machine's `use` setting does not permit this kind of work.
    UseMismatch {
        required: WorkKind,
        configured: MachineUse,
    },
    /// The machine did not answer over SSH.
    Offline { detail: String },
    /// No check has run yet for this machine.
    Unchecked,
    /// The host key is not in `~/.ssh/known_hosts`.
    UnknownHostKey { detail: String },
    /// The read-only check output failed to parse.
    ParseError { detail: String },
    /// `when = "idle"` failed because another Snout plan is using the machine.
    BusyOtherPlan { active_plans: u32 },
    /// `when = "idle"` failed because 1-minute load average is at or above core count.
    BusyLoad { load_1m: f64, cores: u32 },
    /// `when = "on-battery"` failed because this computer is plugged into power.
    LocalOnPower,
    /// `when = "on-battery"` failed because this computer's power state could not be read.
    BatteryUnknown,
    /// One or more required tools were not found on the machine's `PATH`.
    MissingTools(Vec<String>),
    /// A required remote was not reachable from the machine.
    RemoteUnreachable(String),
}

impl MachineRuleFailure {
    /// Short status badge for the machine row (as drawn on Step A and Step D).
    pub fn short_status(&self) -> String {
        match self {
            Self::NotAllowed => "not allowed".to_owned(),
            Self::UseMismatch { configured, .. } => format!("{} only", configured.label()),
            Self::Offline { .. } => "offline".to_owned(),
            Self::Unchecked => "not checked".to_owned(),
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
            Self::MissingTools(tools) => format!("missing {}", tools.join(", ")),
            Self::RemoteUnreachable(remote) => format!("no {remote}"),
        }
    }

    /// Plain-language reason lines for a machine's card, matching Board Step D.
    ///
    /// Example for `BusyLoad { load_1m: 15.0, cores: 16 }`:
    /// - `"build-box is busy, load 15 of 16,"`
    /// - `"and its rule is when idle."`
    pub fn card_lines(&self, machine_name: &str) -> Vec<String> {
        match self {
            Self::NotAllowed => vec![format!(
                "{machine_name} is not in this plan's machines list."
            )],
            Self::UseMismatch {
                required,
                configured,
            } => vec![format!(
                "{machine_name} is set to {}, not {}.",
                configured.label(),
                required.label()
            )],
            Self::Offline { .. } => vec![format!("{machine_name} is offline and did not answer.")],
            Self::Unchecked => vec![format!("{machine_name} has not been checked over SSH yet.")],
            Self::UnknownHostKey { .. } => vec![
                format!("{machine_name}'s host key is not in known_hosts."),
                "Snout never accepts a new host key for you.".to_owned(),
            ],
            Self::ParseError { detail } => vec![
                format!("{machine_name}'s check output could not be read."),
                detail.clone(),
            ],
            Self::BusyOtherPlan { active_plans } => {
                let plans = if *active_plans == 1 {
                    "another plan".to_owned()
                } else {
                    format!("{active_plans} other plans")
                };
                vec![
                    format!("{machine_name} is busy with {plans},"),
                    "and its rule is when idle.".to_owned(),
                ]
            }
            Self::BusyLoad { load_1m, cores } => vec![
                format!(
                    "{machine_name} is busy, load {} of {cores},",
                    format_load(*load_1m)
                ),
                "and its rule is when idle.".to_owned(),
            ],
            Self::LocalOnPower => vec![
                "This computer is on power,".to_owned(),
                format!(
                    "and {machine_name}'s rule is {}.",
                    MachineWhen::OnBattery.label()
                ),
            ],
            Self::BatteryUnknown => vec![
                "Could not read this computer's power state,".to_owned(),
                format!(
                    "and {machine_name}'s rule is {}.",
                    MachineWhen::OnBattery.label()
                ),
            ],
            Self::MissingTools(tools) => {
                vec![format!("{machine_name} is missing {}.", tools.join(", "))]
            }
            Self::RemoteUnreachable(remote) => {
                vec![format!("{machine_name} cannot reach {remote}.")]
            }
        }
    }

    /// Short clause for transcript notices (e.g. `build-box is busy · mini is offline`).
    pub fn notice_clause(&self, machine_name: &str) -> String {
        match self {
            Self::BusyLoad { .. } | Self::BusyOtherPlan { .. } => {
                format!("{machine_name} is busy")
            }
            Self::Offline { .. } => format!("{machine_name} is offline"),
            Self::LocalOnPower => "this computer is on power".to_owned(),
            Self::BatteryUnknown => "power state is unknown".to_owned(),
            Self::NotAllowed => format!("{machine_name} is not allowed"),
            Self::UseMismatch { configured, .. } => {
                format!("{machine_name} is {} only", configured.label())
            }
            Self::Unchecked => format!("{machine_name} is not checked"),
            Self::UnknownHostKey { .. } => format!("{machine_name} has an unknown host key"),
            Self::ParseError { .. } => format!("{machine_name} failed its check"),
            Self::MissingTools(tools) => {
                format!("{machine_name} is missing {}", tools.join(", "))
            }
            Self::RemoteUnreachable(remote) => {
                format!("{machine_name} cannot reach {remote}")
            }
        }
    }
}

/// Requirements for placing work on a machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineRequest {
    pub work: WorkKind,
    /// When `Some`, only machines named here may be used.
    pub allowed_machines: Option<Vec<String>>,
    /// Tools that must be present on the machine's `PATH`.
    pub required_tools: Vec<String>,
    /// Remotes that must be reachable from the machine.
    pub required_remotes: Vec<String>,
}

impl MachineRequest {
    pub fn build() -> Self {
        Self {
            work: WorkKind::Build,
            allowed_machines: None,
            required_tools: Vec::new(),
            required_remotes: Vec::new(),
        }
    }

    pub fn run() -> Self {
        Self {
            work: WorkKind::Run,
            allowed_machines: None,
            required_tools: Vec::new(),
            required_remotes: Vec::new(),
        }
    }
}

/// Planner-facing evaluation of one machine against a [`MachineRequest`].
#[derive(Clone, Debug, PartialEq)]
pub struct MachineAvailability {
    pub name: String,
    pub usable: bool,
    pub failures: Vec<MachineRuleFailure>,
    pub free_cores: f64,
}

impl MachineAvailability {
    /// The primary failure, if the machine cannot take the requested work.
    pub fn primary_failure(&self) -> Option<&MachineRuleFailure> {
        self.failures.first()
    }
}

/// Evaluate only a machine's `when` rule against a successful check and local power state.
pub fn evaluate_when_rule(
    when: MachineWhen,
    check: &MachineCheck,
    power: LocalPowerState,
) -> Option<MachineRuleFailure> {
    match when {
        MachineWhen::Always => None,
        MachineWhen::Idle => {
            if check.active_plans > 0 {
                Some(MachineRuleFailure::BusyOtherPlan {
                    active_plans: check.active_plans,
                })
            } else if check.cores == 0 || check.load_1m >= f64::from(check.cores) {
                Some(MachineRuleFailure::BusyLoad {
                    load_1m: check.load_1m,
                    cores: check.cores,
                })
            } else {
                None
            }
        }
        MachineWhen::OnBattery => match power {
            LocalPowerState::OnBattery => None,
            LocalPowerState::OnPower => Some(MachineRuleFailure::LocalOnPower),
            LocalPowerState::Unknown => Some(MachineRuleFailure::BatteryUnknown),
        },
    }
}

/// Evaluate whether `spec` can take `request` right now, and every reason it cannot.
pub fn evaluate_machine(
    spec: &MachineSpec,
    outcome: &MachineCheckOutcome,
    power: LocalPowerState,
    request: &MachineRequest,
) -> MachineAvailability {
    let mut failures = Vec::new();
    if let Some(allowed) = &request.allowed_machines
        && !allowed
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&spec.name))
    {
        failures.push(MachineRuleFailure::NotAllowed);
    }
    if !spec.use_for.allows(request.work) {
        failures.push(MachineRuleFailure::UseMismatch {
            required: request.work,
            configured: spec.use_for,
        });
    }
    let free_cores = match outcome {
        MachineCheckOutcome::Ready(check) => {
            if !check.known_host {
                failures.push(MachineRuleFailure::UnknownHostKey {
                    detail: "host key was not verified against known_hosts".to_owned(),
                });
            }
            if let Some(when_failure) = evaluate_when_rule(spec.when, check, power) {
                failures.push(when_failure);
            }
            let missing: Vec<String> = request
                .required_tools
                .iter()
                .filter(|tool| !check.has_tool(tool))
                .cloned()
                .collect();
            if !missing.is_empty() {
                failures.push(MachineRuleFailure::MissingTools(missing));
            }
            for remote in &request.required_remotes {
                if !check.reaches_remote(remote) {
                    failures.push(MachineRuleFailure::RemoteUnreachable(remote.clone()));
                }
            }
            check.free_cores()
        }
        MachineCheckOutcome::Offline { detail, .. } => {
            failures.push(MachineRuleFailure::Offline {
                detail: detail.clone(),
            });
            0.0
        }
        MachineCheckOutcome::UnknownHostKey { detail, .. } => {
            failures.push(MachineRuleFailure::UnknownHostKey {
                detail: detail.clone(),
            });
            0.0
        }
        MachineCheckOutcome::ParseError { detail, .. } => {
            failures.push(MachineRuleFailure::ParseError {
                detail: detail.clone(),
            });
            0.0
        }
        MachineCheckOutcome::Unchecked => {
            failures.push(MachineRuleFailure::Unchecked);
            0.0
        }
    };

    MachineAvailability {
        name: spec.name.clone(),
        usable: failures.is_empty(),
        failures,
        free_cores,
    }
}

/// Format a 1-minute load average cleanly (`15` for `15.0`, `0.4` for `0.42`).
pub fn format_load(load: f64) -> String {
    let rounded = (load * 10.0).round() / 10.0;
    if (rounded - rounded.trunc()).abs() < 0.05 && rounded >= 1.0 {
        format!("{:.0}", rounded)
    } else {
        format!("{rounded:.1}")
    }
}

pub fn format_cores(cores: u32) -> String {
    if cores == 1 {
        "1 core".to_owned()
    } else {
        format!("{cores} cores")
    }
}

/// Format RAM in whole GiB when >= 1 GiB (e.g. `16 GB`, `62 GB`), or MiB below.
pub fn format_memory(bytes: u64) -> String {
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

/// Format disk capacity: `1.2 TB` at >= 1 TiB, `410 GB` at >= 1 GiB, `512 MB` below.
pub fn format_storage(bytes: u64) -> String {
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

    fn sample_check() -> MachineCheck {
        MachineCheck {
            os: "Ubuntu 24.04".to_owned(),
            uname: "Linux 6.8.0".to_owned(),
            cores: 16,
            memory_bytes: 62 * 1024 * 1024 * 1024,
            disk_free_bytes: 410 * 1024 * 1024 * 1024,
            load_1m: 0.4,
            gpu: None,
            active_plans: 0,
            tools: vec![
                MachineTool {
                    name: "git".to_owned(),
                    found: true,
                    version: Some("2.49".to_owned()),
                },
                MachineTool {
                    name: "cargo".to_owned(),
                    found: true,
                    version: Some("1.95".to_owned()),
                },
                MachineTool {
                    name: "rsync".to_owned(),
                    found: true,
                    version: None,
                },
                MachineTool {
                    name: "ast-grep".to_owned(),
                    found: false,
                    version: None,
                },
            ],
            remotes: vec![RemoteReachability {
                target: "github.com".to_owned(),
                reachable: false,
            }],
            has_sudo: false,
            known_host: true,
            elapsed_ms: 1800,
        }
    }

    #[test]
    fn machines_toml_round_trips_spec_format() {
        let input = r#"
[[machine]]
name = "build-box"
host = "build-box"
folder = "~/snout-work"
use = "build"
when = "idle"

[[machine]]
name = "gpu-1"
host = "ops@gpu-1.lan:2222"
folder = "/srv/snout-work"
use = "both"
when = "on-battery"
"#;
        let parsed: MachinesFile = toml::from_str(input).unwrap();
        parsed.validate().unwrap();
        assert_eq!(parsed.machines.len(), 2);
        assert_eq!(parsed.machines[0].name, "build-box");
        assert_eq!(parsed.machines[0].use_for, MachineUse::Build);
        assert_eq!(parsed.machines[0].when, MachineWhen::Idle);
        assert_eq!(parsed.machines[1].use_for, MachineUse::Both);
        assert_eq!(parsed.machines[1].when, MachineWhen::OnBattery);
        assert_eq!(
            parsed.machines[1].host_target().unwrap(),
            ParsedHostTarget {
                destination: "ops@gpu-1.lan".to_owned(),
                port: Some(2222),
            }
        );

        let printed = toml::to_string_pretty(&parsed).unwrap();
        let reparsed: MachinesFile = toml::from_str(&printed).unwrap();
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn machines_toml_rejects_unknown_fields_and_invalid_entries() {
        // Unknown key (such as an SSH key or typo) must fail strictly.
        let with_key = r#"
[[machine]]
name = "build-box"
host = "build-box"
folder = "~/snout-work"
use = "build"
when = "idle"
private_key = "never-allowed"
"#;
        assert!(toml::from_str::<MachinesFile>(with_key).is_err());

        // Unknown enum variant.
        let bad_when = r#"
[[machine]]
name = "build-box"
host = "build-box"
folder = "~/snout-work"
use = "build"
when = "weekends"
"#;
        assert!(toml::from_str::<MachinesFile>(bad_when).is_err());

        // Reserved name `here`.
        let reserved = MachineSpec {
            name: "here".to_owned(),
            host: "localhost".to_owned(),
            folder: "~/snout-work".to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::Always,
        };
        assert_eq!(
            reserved.validate(),
            Err(MachineValidationError::ReservedName)
        );

        // Option injection in host.
        let injected = MachineSpec {
            name: "box".to_owned(),
            host: "-oProxyCommand=evil".to_owned(),
            folder: "~/snout-work".to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::Always,
        };
        assert!(matches!(
            injected.validate(),
            Err(MachineValidationError::InvalidHost(_))
        ));

        // Shell syntax never reaches ssh or a login shell.
        for host in [
            "box;reboot",
            "box$(id)",
            "`id`@box",
            "ops@box|cat",
            "box&",
            "o'ps@box",
            "box>x",
        ] {
            assert!(
                matches!(
                    parse_host_target(host),
                    Err(MachineValidationError::InvalidHost(_))
                ),
                "{host}"
            );
        }
        for host in [
            "build-box",
            "ops@gpu-1.lan:2222",
            "[fe80::1%eth0]:22",
            "a_b.c",
        ] {
            assert!(parse_host_target(host).is_ok(), "{host}");
        }

        // Invalid port.
        let bad_port = MachineSpec {
            name: "box".to_owned(),
            host: "ops@box:0".to_owned(),
            folder: "~/snout-work".to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::Always,
        };
        assert!(matches!(
            bad_port.validate(),
            Err(MachineValidationError::InvalidPort(_))
        ));

        // Duplicate names (case-insensitive).
        let dup = MachinesFile {
            machines: vec![
                MachineSpec {
                    name: "build-box".to_owned(),
                    host: "build-box".to_owned(),
                    folder: "~/snout-work".to_owned(),
                    use_for: MachineUse::Build,
                    when: MachineWhen::Always,
                },
                MachineSpec {
                    name: "Build-Box".to_owned(),
                    host: "other".to_owned(),
                    folder: "~/snout-work".to_owned(),
                    use_for: MachineUse::Run,
                    when: MachineWhen::Idle,
                },
            ],
        };
        assert!(matches!(
            dup.validate(),
            Err(MachineValidationError::DuplicateName(_))
        ));
    }

    #[test]
    fn summaries_and_rule_failure_cards_match_the_board() {
        let check = sample_check();
        assert_eq!(check.list_summary(), "16 cores · 62 GB · 410 GB free");
        assert_eq!(
            check.detail_summary(),
            "Ubuntu 24.04 · 16 cores · 62 GB · 410 GB free · load 0.4 of 16"
        );

        let busy = MachineRuleFailure::BusyLoad {
            load_1m: 15.0,
            cores: 16,
        };
        assert_eq!(busy.short_status(), "busy · load 15 of 16");
        assert_eq!(
            busy.card_lines("build-box"),
            vec![
                "build-box is busy, load 15 of 16,",
                "and its rule is when idle.",
            ]
        );
        assert_eq!(busy.notice_clause("build-box"), "build-box is busy");

        let on_power = MachineRuleFailure::LocalOnPower;
        assert_eq!(on_power.short_status(), "on power");
        assert_eq!(
            on_power.card_lines("build-box"),
            vec![
                "This computer is on power,",
                "and build-box's rule is when this computer is on battery.",
            ]
        );

        let offline = MachineRuleFailure::Offline {
            detail: "connection refused".to_owned(),
        };
        assert_eq!(offline.short_status(), "offline");
        assert_eq!(offline.notice_clause("mini"), "mini is offline");
    }

    #[test]
    fn evaluate_machine_checks_allowed_use_when_tools_and_remotes() {
        let spec = MachineSpec {
            name: "build-box".to_owned(),
            host: "build-box".to_owned(),
            folder: "~/snout-work".to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::Idle,
        };
        let mut check = sample_check();
        let ok = evaluate_machine(
            &spec,
            &MachineCheckOutcome::Ready(check.clone()),
            LocalPowerState::OnPower,
            &MachineRequest {
                work: WorkKind::Build,
                allowed_machines: Some(vec!["build-box".to_owned()]),
                required_tools: vec!["git".to_owned(), "cargo".to_owned()],
                required_remotes: Vec::new(),
            },
        );
        assert!(ok.usable);
        assert!(ok.failures.is_empty());

        // High load + missing tool + unreachable remote + wrong work kind.
        check.load_1m = 15.0;
        check.cores = 15;
        let blocked = evaluate_machine(
            &spec,
            &MachineCheckOutcome::Ready(check),
            LocalPowerState::OnPower,
            &MachineRequest {
                work: WorkKind::Run,
                allowed_machines: Some(vec!["gpu-1".to_owned()]),
                required_tools: vec!["ast-grep".to_owned()],
                required_remotes: vec!["github.com".to_owned()],
            },
        );
        assert!(!blocked.usable);
        assert!(blocked.failures.contains(&MachineRuleFailure::NotAllowed));
        assert!(blocked.failures.contains(&MachineRuleFailure::UseMismatch {
            required: WorkKind::Run,
            configured: MachineUse::Build,
        }));
        assert!(blocked.failures.contains(&MachineRuleFailure::BusyLoad {
            load_1m: 15.0,
            cores: 15,
        }));
        assert!(
            blocked
                .failures
                .contains(&MachineRuleFailure::MissingTools(vec![
                    "ast-grep".to_owned()
                ]))
        );
        assert!(
            blocked
                .failures
                .contains(&MachineRuleFailure::RemoteUnreachable(
                    "github.com".to_owned()
                ))
        );
    }

    #[test]
    fn derive_machine_name_strips_user_and_port() {
        assert_eq!(derive_machine_name("build-box"), "build-box");
        assert_eq!(derive_machine_name("mambisi@build-box"), "build-box");
        assert_eq!(derive_machine_name("ops@gpu-1.lan:2222"), "gpu-1.lan");
        assert_eq!(derive_machine_name("ops@[::1]:2222"), "1");
    }
}
