//! Snout's host runtime for providers, agents, tools, and typed flows.
//!
//! [`shared`] and [`client`] expose the contracts used to exchange responses
//! and stream events. The host-only runtime is in `server` and emits redacted
//! events through `tracing`. The host owns authentication and transport.

#![forbid(unsafe_code)]

pub mod client;
pub mod shared;

#[cfg(not(target_arch = "wasm32"))]
pub mod server;

/// The curated host-side authoring prelude (`use snout::prelude::*`).
#[cfg(not(target_arch = "wasm32"))]
pub mod prelude;

/// Re-exported so apps can derive `JsonSchema` on structured-output types
/// without depending on `schemars` directly.
#[cfg(not(target_arch = "wasm32"))]
pub use schemars;

/// Re-exported for the `#[ai_flow]` macro's generated `FlowHandler` impl, whose
/// `run_json` names `serde_json::Value`. Not part of the public API.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use serde_json;

/// Authoring macros (RFC-093 §D14): `#[ai_tool]` derives an `AiTool` from a
/// typed async fn; `#[ai_flow]` turns a flow body into a `FlowHandler`
/// constructor with its manifest declared in the attribute. Server-only — the
/// generated code references the host runtime.
#[cfg(not(target_arch = "wasm32"))]
pub use snout_macros::{ai_flow, ai_tool};
