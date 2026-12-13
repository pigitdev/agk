//! Native terminal client for AGK's ACP sessions.

#![cfg(not(target_arch = "wasm32"))]

mod accounts;
mod acp;
mod app;
mod bindings;
mod composer;
mod kitty;
mod launcher;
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
pub use theme::Theme;
