//! Personal SSH machines registry, `~/.ssh/config` reader, read-only SSH check
//! runner and parser, local computer probe, and planner availability API.

pub mod check;
pub mod local;
pub mod planner;
pub mod registry;
pub mod ssh;
pub mod ssh_config;
pub mod work;

pub use check::{
    CheckRequest, DEFAULT_PROBE_TOOLS, build_check_script, check_machine, parse_check_output,
};
pub use local::{LocalMachineInfo, PowerReader, SystemPowerReader, probe_local_machine};
pub use planner::MachineInventory;
pub use registry::{
    load as load_registry, parse as parse_registry, serialize as serialize_registry,
    update as update_registry,
};
pub use ssh::{
    LOCAL_SSH_ENV, SshCommandOutput, SshErrorKind, SshRunner, SystemSshRunner, classify_ssh_error,
};
pub use ssh_config::{
    SshHostEntry, load_ssh_config, parse_ssh_config, resolve_display_address, ssh_config_path,
};
