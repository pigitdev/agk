//! Shared test support: capture emitted `snout.trace` event names.
//!
//! This installs a thread-local subscriber that
//! collects those names so flow/parallel tests can assert the trace tree.
//!
//! Shared across integration-test binaries; not every binary uses every
//! helper, so dead-code is expected here.
#![allow(dead_code)]

mod trace;

#[allow(unused_imports)]
pub use trace::{TraceCapture, block_on, capture};
