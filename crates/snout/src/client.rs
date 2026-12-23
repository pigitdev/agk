//! Client-side surface (RFC-093 §D9, §D10).
//!
//! What a browser/client touches: the typed flow-call contract and the public
//! stream-event vocabulary. The host transport forwards redacted
//! [`FlowStreamEvent`]s to its clients.
//!
//! This module compiles on every target. Its substance (the typed call helper
//! and the stream consumer) lands in Phase 3; for now it re-exposes the
//! client-safe stream vocabulary from [`crate::shared`].

pub use crate::shared::{FlowStreamEvent, StreamMode};
