//! Native terminal client for AGK's ACP sessions.

#![cfg(not(target_arch = "wasm32"))]

mod accounts;
mod acp;
mod app;
mod composer;
mod kitty;
mod launcher;
mod surface;
mod terminal;
mod text;
mod transcript;

pub use accounts::{Account, AccountAccess};
pub use app::{Options, run, run_with_config_observer};
pub use launcher::{Interface, choose_interface};
