//! Durable, branchable **agent conversation sessions** (roadmap W7) — host-only.
//!
//! A session is the transcript an agent loop runs on. It is **single-writer by
//! construction**: the runtime that owns a run is the only writer; a sub-agent or
//! a parallel branch gets its *own* session, linked by reference. So this is a
//! **forest of single-writer append-only logs**, not a collaborative document —
//! no CRDT, no collab store. (Co-editing a shared *artifact* is a separate
//! concern, reached through a tool; it never backs the session.)
//!
//! The model, validated against open-source agents (OpenAI Codex, pi):
//! - a **thread** is an append-only log of [`Record`]s, totally ordered by `seq`;
//! - a **fork** is a *new* thread with a [`ParentLink`] (parent + split seq) — not
//!   a copy, not an in-place mutation; the parent is never touched;
//! - **resume / undo** fall out of the log (replay; move a leaf back);
//! - **compaction** appends a [`RecordKind::Checkpoint`] whose payload summarizes
//!   everything before it — [`Session::active_context`] starts from the last
//!   checkpoint, while [`Session::history`] keeps the full log (the checkpoint
//!   *replaces* in the active context, it does not *duplicate* prior history).
//!
//! Two [`SessionStore`] impls always ship: [`MemorySessionStore`] (tests/dev)
//! and
//! [`JsonlSessionStore`] (a cat-able JSONL log per thread + a meta sidecar;
//! `children`/`last_seq` scan files). The `sqlite-session` feature additionally
//! provides `SqliteSessionStore` for applications that choose SQLite.
//! `delete_thread` refuses to orphan a fork (returns
//! [`SessionError::HasChildren`]); delete the children first.
//!
//! [`ExternalizingSessionStore`] wraps any of them to keep large tool outputs
//! **out-of-line** (anti-bloat rule #2): a record over a size threshold is
//! written to a [`BlobStore`] (content-addressed, so identical payloads dedup)
//! and the log keeps only a small reference, rehydrated transparently on read.
//!
//! ```no_run
//! # async fn demo() -> snout::server::session::SessionResult<()> {
//! use std::sync::Arc;
//! use snout::server::session::{MemorySessionStore, Session, SessionStore};
//!
//! let store: Arc<dyn SessionStore> = Arc::new(MemorySessionStore::new());
//! let chat = Session::create(store.clone(), None).await?;
//! chat.append_message(serde_json::json!({"role": "user", "text": "hi"})).await?;
//! chat.append_message(serde_json::json!({"role": "assistant", "text": "hello"})).await?;
//!
//! // Fork from after the first message — a new branch; the original is untouched.
//! let branch = chat.fork(1).await?;
//! branch.append_message(serde_json::json!({"role": "user", "text": "different"})).await?;
//! assert_eq!(chat.history().await?.len(), 2);    // unchanged
//! assert_eq!(branch.history().await?.len(), 2);  // [msg0 from parent] + [its own]
//! # Ok(()) }
//! ```

mod blob;
mod jsonl;
mod memory;
#[cfg(feature = "sqlite-session")]
mod sqlite;
mod store;

pub use blob::{
    BlobStore, DEFAULT_BLOB_THRESHOLD, ExternalizingSessionStore, FsBlobStore, MemoryBlobStore,
};
pub use jsonl::JsonlSessionStore;
pub use memory::MemorySessionStore;
#[cfg(feature = "sqlite-session")]
pub use sqlite::SqliteSessionStore;
pub use store::{
    ParentLink, Record, RecordKind, Session, SessionError, SessionFuture, SessionResult,
    SessionStore, ThreadId, ThreadMeta,
};
pub(crate) use store::{backend, now_ms};
