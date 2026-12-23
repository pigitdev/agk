//! Native terminal client for Snout's ACP sessions.

#![cfg(not(target_arch = "wasm32"))]

mod accounts;
mod acp;
mod app;
mod bindings;
mod clipboard;
mod composer;
mod launcher;
mod machines;
mod mark;
mod selection;
mod surface;
mod terminal;
mod text;
mod theme;
mod transcript;
mod ui;

pub use accounts::{
    Account, AccountAccess, AccountDraft, AccountStore, Endpoint, KeyCheck, KeyChecker, KeyTarget,
    Preset, ProviderKind,
};
pub use app::models::{ModelActivity, ModelHistory};
pub use app::workflows::{StatusField, StatusLinePreferences};
pub use app::{
    AppearancePreferences, CommandHistory, CommandHistoryStore, CommandUse, Options, PromptHistory,
    PromptHistoryStore, run, run_with_appearance, run_with_config_observer, run_with_key_store,
    run_with_model_history, run_with_preferences,
};
pub use launcher::{Interface, choose_interface, choose_interface_with_theme};
pub use machines::{
    DEFAULT_MACHINE_FOLDER, LOCAL_MACHINE_NAME, LocalMachine, LocalPower, Machine,
    MachineCheckReport, MachineCheckResult, MachineChecker, MachineDraft, MachineRemoteReport,
    MachineRuleIssue, MachineStore, MachineToolReport, MachineUse, MachineWhen, SshHostOption,
    check_when_rule, complete_ssh_host, derive_machine_name,
};
pub use surface::reduce_motion;
pub use theme::Theme;
