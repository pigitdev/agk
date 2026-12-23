//! Agenkitty's host framework layer.
//!
//! Portable contracts live in `agenkitty-core`. This crate adds local runtime
//! wiring, project instruction discovery, event rendering, provider setup, and
//! a small CLI that can drive `agk::server::AgentSession`.
//!
//! Orchestration and production host infrastructure are intentionally kept out
//! of this crate and provided by downstream hosts.
//!
//! The workspace denies unsafe code by default. The process sandbox's
//! platform calls carry block-local exceptions and `// SAFETY:` notes.

pub use agenkitty_core::*;

#[cfg(not(target_arch = "wasm32"))]
mod acp;
#[cfg(not(target_arch = "wasm32"))]
pub mod args;
#[cfg(not(target_arch = "wasm32"))]
mod attachments;
#[cfg(not(target_arch = "wasm32"))]
pub mod config;
#[cfg(not(target_arch = "wasm32"))]
pub mod events;
#[cfg(not(target_arch = "wasm32"))]
pub mod machines;
#[cfg(not(target_arch = "wasm32"))]
pub mod memory;
#[cfg(not(target_arch = "wasm32"))]
pub mod plan;
#[cfg(not(target_arch = "wasm32"))]
pub mod policy;
#[cfg(not(target_arch = "wasm32"))]
pub mod project;
#[cfg(not(target_arch = "wasm32"))]
pub mod recipes;
#[cfg(not(target_arch = "wasm32"))]
pub mod sandbox_api;
#[cfg(not(target_arch = "wasm32"))]
pub mod sessions;
#[cfg(not(target_arch = "wasm32"))]
mod settings;
#[cfg(not(target_arch = "wasm32"))]
mod shipping;
#[cfg(not(target_arch = "wasm32"))]
pub mod skills;
#[cfg(not(target_arch = "wasm32"))]
pub mod supervisor;
#[cfg(not(target_arch = "wasm32"))]
pub mod tools;
#[cfg(not(target_arch = "wasm32"))]
mod trust_file;

#[cfg(not(target_arch = "wasm32"))]
pub use supervisor::{
    AgentRunOptions, AgentRunReport, FrameworkRunner, LiveRun, QwenProviderConfig, RunHandle,
};
