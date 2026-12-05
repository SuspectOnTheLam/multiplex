//! Read and write handles over one SQLite transaction.
//!
//! - [`Reader`]: a read-only snapshot from the reader pool.
//! - [`WriteTx`]: the single writer's `BEGIN IMMEDIATE` transaction. It bumps
//!   the global revision at most once per transaction ([`WriteTx::revision`]).
//!
//! Both implement [`Queries`], which holds every read method.

use mx_proto::local::StateGetResult;
use mx_proto::{ChatItem, Repo, Session, Settings, Workspace};
use rusqlite::{Connection, Transaction};

use crate::checkpoints::{self, Checkpoint, CheckpointPhase};
use crate::error::Result;
use crate::events::{self, SessionEventRow};
use crate::interactions::{self, InteractionRecord};
use crate::queue::{self, QueuePosition, QueuedMessage};
use crate::repos;
use crate::revision::{self, StateChanges};
use crate::sessions::{self, SessionRecord};
use crate::settings;
use crate::workspaces::{self, WorkspaceRecord};

/// A read-only snapshot (one deferred transaction on a pooled connection).
pub struct Reader<'c> {
    pub(crate) conn: &'c Connection,
    pub(crate) defaults: &'c Settings,
}

impl Queries for Reader<'_> {
    fn conn(&self) -> &Connection {
        self.conn
    }
    fn defaults(&self) -> &Settings {
        self.defaults
    }
}

/// The writer's transaction. Committed when the closure passed to
/// [`crate::Store::write`] returns `Ok`, rolled back otherwise.
pub struct WriteTx<'c> {
    pub(crate) tx: Transaction<'c>,
    pub(crate) defaults: &'c Settings,
    revision: Option<u64>,
    now: i64,
}

impl Queries for WriteTx<'_> {
    fn conn(&self) -> &Connection {
        &self.tx
    }
    fn defaults(&self) -> &Settings {
        self.defaults
    }
}

impl<'c> WriteTx<'c> {
    pub(crate) fn new(tx: Transaction<'c>, defaults: &'c Settings) -> Self {
        WriteTx {
            tx,
            defaults,
            revision: None,
            now: crate::now_ms(),
        }
    }

    /// Wraps an arbitrary transaction (tests and tools).
    pub fn from_transaction(tx: Transaction<'c>, defaults: &'c Settings) -> Self {
        Self::new(tx, defaults)
    }

    pub(crate) fn commit(self) -> Result<()> {
        self.tx.commit()?;
        Ok(())
    }

    /// The transaction's timestamp (ms since the epoch), used for
    /// `createdAt`/`updatedAt` of everything written in it.
    pub fn now(&self) -> i64 {
        self.now
    }

    /// The revision of this transaction's entity writes. The first call bumps
    /// the global revision; later calls return the same value.
    pub fn revision(&mut self) -> Result<u64> {
        if let Some(r) = self.revision {
            return Ok(r);
        }
        let r: i64 = self.tx.query_row(
            "UPDATE state_revision SET revision = revision + 1 WHERE id = 1 RETURNING revision",
            [],
            |row| row.get(0),
        )?;
        let r = r as u64;
        self.revision = Some(r);
        Ok(r)
    }

    /// Records a deletion at this transaction's revision.
    pub(crate) fn tombstone(&mut self, entity: &'static str, id: &str) -> Result<()> {
        let rev = self.revision()? as i64;
        self.tx.execute(
            "INSERT INTO tombstones (entity, id, revision) VALUES (?1, ?2, ?3)
             ON CONFLICT (entity, id) DO UPDATE SET revision = excluded.revision",
            rusqlite::params![entity, id, rev],
        )?;
        Ok(())
    }

    /// Removes a tombstone when an entity with the same id is (re)created.
    pub(crate) fn clear_tombstone(&mut self, entity: &'static str, id: &str) -> Result<()> {
        self.tx.execute(
            "DELETE FROM tombstones WHERE entity = ?1 AND id = ?2",
            rusqlite::params![entity, id],
        )?;
        Ok(())
    }
}

/// Every read. Implemented by [`Reader`] and [`WriteTx`].
pub trait Queries {
    /// The underlying connection, for ad-hoc queries.
    fn conn(&self) -> &Connection;
    /// Defaults for settings keys that were never written.
    fn defaults(&self) -> &Settings;

    // ---- revision / sync -------------------------------------------------

    /// The current global revision.
    fn current_revision(&self) -> Result<u64> {
        revision::current(self.conn())
    }

    /// Entities changed or deleted after `since` (for `state` deltas and sync).
    fn changes_since(&self, since: u64) -> Result<StateChanges> {
        revision::changes_since(self.conn(), self.defaults(), since)
    }

    /// Everything `state.get` returns.
    fn state_snapshot(&self) -> Result<StateGetResult> {
        revision::snapshot(self.conn(), self.defaults())
    }

    // ---- settings ----------------------------------------------------------

    /// User settings: stored keys over the defaults.
    fn get_settings(&self) -> Result<Settings> {
        settings::get(self.conn(), self.defaults())
    }
    /// The raw JSON of an internal settings key (`cache.*`).
    fn get_internal(&self, key: &str) -> Result<Option<String>> {
        settings::get_internal(self.conn(), key)
    }

    // ---- repos -------------------------------------------------------------

    fn get_repo(&self, id: &str) -> Result<Repo> {
        repos::get(self.conn(), id)
    }
    fn find_repo(&self, id: &str) -> Result<Option<Repo>> {
        repos::find(self.conn(), id)
    }
    /// The repo whose main checkout is `path`.
    fn find_repo_by_path(&self, path: &str) -> Result<Option<Repo>> {
        repos::find_by_path(self.conn(), path)
    }
    /// All repos, oldest first.
    fn list_repos(&self) -> Result<Vec<Repo>> {
        repos::list(self.conn())
    }

    // ---- workspaces --------------------------------------------------------

    fn get_workspace(&self, id: &str) -> Result<Workspace> {
        Ok(workspaces::get(self.conn(), id)?.workspace)
    }
    fn find_workspace(&self, id: &str) -> Result<Option<Workspace>> {
        Ok(workspaces::find(self.conn(), id)?.map(|r| r.workspace))
    }
    /// The workspace plus store-only columns (`lifecycle_step`, `archived_at`).
    fn get_workspace_record(&self, id: &str) -> Result<WorkspaceRecord> {
        workspaces::get(self.conn(), id)
    }
    /// Workspaces of one repo (or all), oldest first.
    fn list_workspaces(&self, repo_id: Option<&str>) -> Result<Vec<Workspace>> {
        Ok(workspaces::list(self.conn(), repo_id)?
            .into_iter()
            .map(|r| r.workspace)
            .collect())
    }
    fn list_workspace_records(&self, repo_id: Option<&str>) -> Result<Vec<WorkspaceRecord>> {
        workspaces::list(self.conn(), repo_id)
    }
    /// Archived workspaces whose `archived_at` is before `ts` (checkpoint retention).
    fn list_workspaces_archived_before(&self, ts: i64) -> Result<Vec<WorkspaceRecord>> {
        workspaces::archived_before(self.conn(), ts)
    }

    // ---- sessions ----------------------------------------------------------

    fn get_session(&self, id: &str) -> Result<Session> {
        Ok(sessions::get(self.conn(), id)?.session)
    }
    fn find_session(&self, id: &str) -> Result<Option<Session>> {
        Ok(sessions::find(self.conn(), id)?.map(|r| r.session))
    }
    /// The session plus store-only columns (`resume_at`, `queue_paused`).
    fn get_session_record(&self, id: &str) -> Result<SessionRecord> {
        sessions::get(self.conn(), id)
    }
    /// Sessions of one workspace (or all), oldest first.
    fn list_sessions(&self, workspace_id: Option<&str>) -> Result<Vec<Session>> {
        Ok(sessions::list(self.conn(), workspace_id)?
            .into_iter()
            .map(|r| r.session)
            .collect())
    }

    // ---- session events / chat items ---------------------------------------

    /// Events of a session in `idx` order. Reverted events are included only
    /// when `include_reverted`.
    fn list_events(
        &self,
        session_id: &str,
        include_reverted: bool,
    ) -> Result<Vec<SessionEventRow>> {
        events::list(self.conn(), session_id, include_reverted, None)
    }
    /// Non-reverted events with `idx > after_idx`.
    fn events_after(&self, session_id: &str, after_idx: u64) -> Result<Vec<SessionEventRow>> {
        events::list(self.conn(), session_id, false, Some(after_idx))
    }
    fn get_event(&self, session_id: &str, event_id: &str) -> Result<Option<SessionEventRow>> {
        events::get_by_event_id(self.conn(), session_id, event_id)
    }
    /// `idx` of the non-reverted `turn_started` of `turn_id`.
    fn find_turn_start(&self, session_id: &str, turn_id: &str) -> Result<Option<u64>> {
        events::find_turn_start(self.conn(), session_id, turn_id)
    }
    /// The first `idx` a rollback of `turn_id` reverts: the `user_message`
    /// events directly before its `turn_started` (its prompt), else the
    /// `turn_started` itself.
    fn turn_revert_start(&self, session_id: &str, turn_id: &str) -> Result<Option<u64>> {
        events::turn_revert_start(self.conn(), session_id, turn_id)
    }
    /// The uuid of the last non-reverted top-level SDK assistant message
    /// (`resumeSessionAt` after a rollback).
    fn last_assistant_uuid(&self, session_id: &str) -> Result<Option<String>> {
        events::last_assistant_uuid(self.conn(), session_id)
    }
    /// The last SDK `result` message stored for the session, reverted or
    /// not: the final cumulative cost of the agent's last run, which the CLI
    /// may carry over into a resumed run.
    fn last_result_message(&self, session_id: &str) -> Result<Option<serde_json::Value>> {
        events::last_result_message(self.conn(), session_id)
    }
    /// The session's chat items (§2.4) as `session.items` serves them: the
    /// items derived from its non-reverted events, followed by one `user`
    /// item (`delivery: "queued"`) per message still waiting in the queue
    /// (see [`crate::items::with_queue`]). Tool summaries are relative to the
    /// workspace path.
    fn session_items(&self, session_id: &str) -> Result<Vec<ChatItem>> {
        let derived = self.session_event_items(session_id)?;
        let queue = queue::list_active(self.conn(), session_id)?;
        Ok(crate::items::with_queue(derived, &queue))
    }
    /// Only the items derived from the session's non-reverted events (what an
    /// [`crate::items::ItemsBuilder`] fed the same rows holds).
    fn session_event_items(&self, session_id: &str) -> Result<Vec<ChatItem>> {
        let rec = sessions::get(self.conn(), session_id)?;
        let ws = workspaces::get(self.conn(), &rec.session.workspace_id)?;
        let rows = events::list(self.conn(), session_id, false, None)?;
        Ok(crate::items::items_from_events(&rows, &ws.workspace.path))
    }

    // ---- queue -------------------------------------------------------------

    fn get_queued(&self, id: &str) -> Result<QueuedMessage> {
        queue::get(self.conn(), id)
    }
    /// The next `queued` message (lowest position), ignoring `queue_paused`.
    fn next_queued(&self, session_id: &str) -> Result<Option<QueuedMessage>> {
        queue::next(self.conn(), session_id)
    }
    /// `queued` and `sending` messages, in order.
    fn list_queue(&self, session_id: &str) -> Result<Vec<QueuedMessage>> {
        queue::list_active(self.conn(), session_id)
    }
    /// The full text of a tool's result in the session's stored SDK
    /// messages (text blocks joined, images left out), or `None`.
    fn tool_output(&self, session_id: &str, tool_use_id: &str) -> Result<Option<String>> {
        let events = events::list(self.conn(), session_id, false, None)?;
        Ok(crate::items::tool_output(&events, tool_use_id))
    }
    /// 1-based places of the `queued` messages.
    fn queue_positions(&self, session_id: &str) -> Result<Vec<QueuePosition>> {
        queue::positions(self.conn(), session_id)
    }
    fn find_queued_by_client_id(
        &self,
        session_id: &str,
        client_message_id: &str,
    ) -> Result<Option<QueuedMessage>> {
        queue::find_by_client_id(self.conn(), session_id, client_message_id)
    }

    // ---- interactions -------------------------------------------------------

    fn get_interaction(&self, id: &str) -> Result<InteractionRecord> {
        interactions::get(self.conn(), id)
    }
    /// Pending interactions of one session (or all), oldest first.
    fn list_pending_interactions(
        &self,
        session_id: Option<&str>,
    ) -> Result<Vec<InteractionRecord>> {
        interactions::list(self.conn(), session_id, true)
    }
    fn list_interactions(&self, session_id: &str) -> Result<Vec<InteractionRecord>> {
        interactions::list(self.conn(), Some(session_id), false)
    }

    // ---- checkpoints --------------------------------------------------------

    fn list_checkpoints(&self, session_id: &str) -> Result<Vec<Checkpoint>> {
        checkpoints::list(self.conn(), session_id)
    }
    fn get_checkpoint(
        &self,
        session_id: &str,
        turn_id: &str,
        phase: CheckpointPhase,
    ) -> Result<Option<Checkpoint>> {
        checkpoints::get(self.conn(), session_id, turn_id, phase)
    }
    /// Checkpoints of every session of a workspace (retention).
    fn list_workspace_checkpoints(&self, workspace_id: &str) -> Result<Vec<Checkpoint>> {
        checkpoints::list_for_workspace(self.conn(), workspace_id)
    }
}
