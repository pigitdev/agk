//! Shipping (RFC-131): the `ship` tool's work on this machine and at the
//! remote, and the watch that takes a pushed branch to its merge.

mod answers;
mod commit;
mod forge;
mod gate;
mod keys;
mod prompts;
mod push;
mod ships;
mod store;
mod watch;

pub(crate) use commit::{CommitAsked, commit};
pub(crate) use forge::Gh;
pub(crate) use gate::gate;
pub(crate) use push::{Outgoing, PushAsked, push};
pub(crate) use ships::{Pushed, Ships};
pub(crate) use watch::{ShipHost, ShipSession};

#[cfg(all(test, target_os = "linux"))]
mod fixture;
#[cfg(all(test, target_os = "linux"))]
mod watch_tests;
