//! Native terminal client for AGK's ACP sessions.

#![cfg(not(target_arch = "wasm32"))]

mod accounts;
mod acp;
mod app;
mod composer;
mod terminal;
mod transcript;
mod upstream;

pub use accounts::{Account, AccountAccess};
pub use app::{Options, run};
