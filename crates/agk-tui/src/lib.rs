//! Native terminal client for AGK's ACP sessions.

#![cfg(not(target_arch = "wasm32"))]

mod accounts;
mod acp;
mod app;
mod composer;
mod composer_rows;
mod highlight;
mod kitty;
mod launcher;
mod markdown;
mod surface;
mod terminal;
mod transcript;
mod upstream;

pub use accounts::{Account, AccountAccess};
pub use app::{Options, run};
pub use launcher::{Interface, choose_interface};
