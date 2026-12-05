//! SQLite persistence for multiplexd (`docs/protocols.md` §2.7).
//!
//! - [`Store`]: one writer connection on a dedicated thread plus a reader
//!   pool, WAL, numbered migrations ([`migrations`]) and a newer-DB refusal.
//! - [`WriteTx`] / [`Reader`]: transaction handles. Every read lives on the
//!   [`Queries`] trait, which both implement; writes are `WriteTx` methods.
//! - Entities: repos, workspaces, sessions and settings bump the global
//!   revision; deletions leave tombstones; [`Queries::changes_since`] returns
//!   the `state` delta.
//! - Session runtime: the append-only event log ([`events`]), the follow-up
//!   queue ([`queue`]), interactions with first-wins resolution
//!   ([`interactions`]) and turn checkpoints ([`checkpoints`]).
//! - [`items`]: chat items as a pure function of session events, plus an
//!   incremental builder.
//! - [`m3`]: the M3 tables (sections, env vars, review comments, snippets,
//!   MCP servers, background tasks, turn usage, paired devices).
//! - [`m4`]: the M4 tables (projects, artifact publications, team shares).
//!
//! ```no_run
//! use mx_store::{Queries, Store, repos::NewRepo};
//! # fn main() -> mx_store::Result<()> {
//! let store = Store::open("/tmp/multiplex.db")?;
//! let repo = store.write(|w| {
//!     w.create_repo(NewRepo {
//!         name: "app".into(),
//!         path: "/src/app".into(),
//!         default_branch: "main".into(),
//!         ..Default::default()
//!     })
//! })?;
//! let state = store.read(|r| r.state_snapshot())?;
//! assert_eq!(state.repos[0].id, repo.id);
//! # Ok(()) }
//! ```

pub mod checkpoints;
mod codec;
pub mod error;
pub mod events;
pub mod interactions;
pub mod items;
pub mod m3;
pub mod m4;
pub mod migrations;
pub mod queue;
pub mod repos;
pub mod revision;
pub mod sessions;
pub mod settings;
mod store;
mod tx;
pub mod workspaces;

pub use checkpoints::{Checkpoint, CheckpointPhase, NewCheckpoint};
pub use error::{Result, StoreError};
pub use events::SessionEventRow;
pub use interactions::InteractionRecord;
pub use items::{
    ItemsBuilder, ItemsDelta, apply_delta, items_from_events, page_items, queue_delta, queued_item,
    with_queue,
};
pub use queue::{NewQueuedMessage, QueuePosition, QueueState, QueuedMessage};
pub use repos::{NewRepo, RepoUpdate};
pub use revision::StateChanges;
pub use sessions::{NewSession, SessionPatch, SessionRecord};
pub use settings::default_settings;
pub use store::{BUSY_TIMEOUT, JOURNAL_SIZE_LIMIT, MIN_SQLITE_VERSION, Store, StoreOptions};
pub use tx::{Queries, Reader, WriteTx};
pub use workspaces::{NewWorkspace, WorkspacePatch, WorkspaceRecord};

/// A new UUIDv7 id (time-ordered), as used for every entity id.
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
