//! `session_events`: the append-only per-session event log (§2.7).

use mx_proto::SessionEvent;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::codec::{from_json, to_json};
use crate::error::{Result, StoreError};
use crate::tx::{Queries, WriteTx};

/// One stored session event.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEventRow {
    pub session_id: String,
    /// 0-based position in the session's log.
    pub idx: u64,
    /// Idempotency key, unique per session.
    pub event_id: String,
    /// Milliseconds since the epoch.
    pub ts: i64,
    /// Set when a rollback reverted this event.
    pub reverted_at: Option<i64>,
    pub event: SessionEvent,
}

impl SessionEventRow {
    /// A row that is not (yet) stored, e.g. for tests or replay.
    pub fn new(
        session_id: impl Into<String>,
        idx: u64,
        event_id: impl Into<String>,
        ts: i64,
        event: SessionEvent,
    ) -> Self {
        SessionEventRow {
            session_id: session_id.into(),
            idx,
            event_id: event_id.into(),
            ts,
            reverted_at: None,
            event,
        }
    }
}

const COLS: &str = "session_id, idx, event_id, type, payload, ts, reverted_at";

struct Raw {
    session_id: String,
    idx: i64,
    event_id: String,
    kind: String,
    payload: String,
    ts: i64,
    reverted_at: Option<i64>,
}

fn raw(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        session_id: r.get(0)?,
        idx: r.get(1)?,
        event_id: r.get(2)?,
        kind: r.get(3)?,
        payload: r.get(4)?,
        ts: r.get(5)?,
        reverted_at: r.get(6)?,
    })
}

impl Raw {
    fn into_row(self) -> Result<SessionEventRow> {
        let context = || format!("session_events({}, {})", self.session_id, self.idx);
        let payload: serde_json::Value = from_json(&context(), &self.payload)?;
        let event = SessionEvent::from_parts(&self.kind, payload)
            .map_err(|e| StoreError::json(context(), e))?;
        Ok(SessionEventRow {
            session_id: self.session_id,
            idx: self.idx as u64,
            event_id: self.event_id,
            ts: self.ts,
            reverted_at: self.reverted_at,
            event,
        })
    }
}

pub(crate) fn list(
    conn: &Connection,
    session_id: &str,
    include_reverted: bool,
    after_idx: Option<u64>,
) -> Result<Vec<SessionEventRow>> {
    let sql = format!(
        "SELECT {COLS} FROM session_events
         WHERE session_id = ?1 AND (?2 OR reverted_at IS NULL) AND idx > ?3
         ORDER BY idx"
    );
    let after = after_idx.map(|i| i as i64).unwrap_or(-1);
    let mut stmt = conn.prepare_cached(&sql)?;
    let raws = stmt
        .query_map(params![session_id, include_reverted, after], raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(Raw::into_row).collect()
}

pub(crate) fn get_by_event_id(
    conn: &Connection,
    session_id: &str,
    event_id: &str,
) -> Result<Option<SessionEventRow>> {
    let sql = format!("SELECT {COLS} FROM session_events WHERE session_id = ?1 AND event_id = ?2");
    conn.query_row(&sql, params![session_id, event_id], raw)
        .optional()?
        .map(Raw::into_row)
        .transpose()
}

pub(crate) fn find_turn_start(
    conn: &Connection,
    session_id: &str,
    turn_id: &str,
) -> Result<Option<u64>> {
    let idx: Option<i64> = conn
        .query_row(
            "SELECT idx FROM session_events
             WHERE session_id = ?1 AND type = 'turn_started' AND reverted_at IS NULL
               AND json_extract(payload, '$.turnId') = ?2
             ORDER BY idx DESC LIMIT 1",
            params![session_id, turn_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(idx.map(|i| i as u64))
}

/// Where rolling back `turn_id` starts: the first of the non-reverted
/// `user_message` events that directly precede its `turn_started` (the
/// prompt that started the turn, see §2.8), or the `turn_started` itself
/// when no `user_message` precedes it. Reverted rows in between are skipped.
/// `None` when the turn has no non-reverted `turn_started`.
pub(crate) fn turn_revert_start(
    conn: &Connection,
    session_id: &str,
    turn_id: &str,
) -> Result<Option<u64>> {
    let Some(start) = find_turn_start(conn, session_id, turn_id)? else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT idx, type FROM session_events
         WHERE session_id = ?1 AND idx < ?2 AND reverted_at IS NULL
         ORDER BY idx DESC",
    )?;
    let mut rows = stmt.query(params![session_id, start as i64])?;
    let mut from = start;
    while let Some(r) = rows.next()? {
        let kind: String = r.get(1)?;
        if kind != "user_message" {
            break;
        }
        from = r.get::<_, i64>(0)? as u64;
    }
    Ok(Some(from))
}

pub(crate) fn last_assistant_uuid(conn: &Connection, session_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT json_extract(payload, '$.message.uuid') FROM session_events
             WHERE session_id = ?1 AND type = 'sdk' AND reverted_at IS NULL
               AND json_extract(payload, '$.message.type') = 'assistant'
               AND json_extract(payload, '$.message.parent_tool_use_id') IS NULL
               AND json_extract(payload, '$.message.uuid') IS NOT NULL
             ORDER BY idx DESC LIMIT 1",
            [session_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

pub(crate) fn last_result_message(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<serde_json::Value>> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM session_events
             WHERE session_id = ?1 AND type = 'sdk'
               AND json_extract(payload, '$.message.type') = 'result'
             ORDER BY idx DESC LIMIT 1",
            [session_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let context = format!("session_events({session_id}, last result)");
    let mut value: serde_json::Value = from_json(&context, &payload)?;
    Ok(value.get_mut("message").map(serde_json::Value::take))
}

impl WriteTx<'_> {
    /// Appends an event. Idempotent on `(session_id, event_id)`: returns the
    /// stored row when inserted, `None` when that event id already exists.
    pub fn append_event(
        &mut self,
        session_id: &str,
        event_id: &str,
        event: &SessionEvent,
        ts: i64,
    ) -> Result<Option<SessionEventRow>> {
        let (kind, payload) = event.to_parts();
        let payload = to_json("session event", &payload)?;
        let idx: Option<i64> = self
            .tx
            .query_row(
                "INSERT INTO session_events (session_id, idx, event_id, type, payload, ts)
                 SELECT ?1, COALESCE(MAX(idx) + 1, 0), ?2, ?3, ?4, ?5
                   FROM session_events WHERE session_id = ?1
                 ON CONFLICT (session_id, event_id) DO NOTHING
                 RETURNING idx",
                params![session_id, event_id, kind, payload, ts],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| match &e {
                rusqlite::Error::SqliteFailure(f, _)
                    if f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY =>
                {
                    StoreError::not_found("session", session_id)
                }
                _ => StoreError::Sqlite(e),
            })?;
        Ok(idx.map(|idx| SessionEventRow {
            session_id: session_id.to_owned(),
            idx: idx as u64,
            event_id: event_id.to_owned(),
            ts,
            reverted_at: None,
            event: event.clone(),
        }))
    }

    /// Appends an event with a fresh UUIDv7 event id and the transaction's
    /// timestamp.
    pub fn append_new_event(
        &mut self,
        session_id: &str,
        event: &SessionEvent,
    ) -> Result<SessionEventRow> {
        let id = crate::new_id();
        let ts = self.now();
        self.append_event(session_id, &id, event, ts)?
            .ok_or_else(|| StoreError::Conflict(format!("event id {id} already exists")))
    }

    /// Marks every non-reverted event with `idx >= from_idx` as reverted at
    /// `at`. Returns how many rows changed.
    pub fn revert_events_from(
        &mut self,
        session_id: &str,
        from_idx: u64,
        at: i64,
    ) -> Result<usize> {
        Ok(self.tx.execute(
            "UPDATE session_events SET reverted_at = ?3
             WHERE session_id = ?1 AND idx >= ?2 AND reverted_at IS NULL",
            params![session_id, from_idx as i64, at],
        )?)
    }

    /// Rollback step 3: reverts `turn_id` and everything after it, starting
    /// with the prompt that started the turn: the `user_message` events
    /// directly before its `turn_started` (see
    /// [`Queries::turn_revert_start`]). The agent resumes at the previous
    /// turn's last assistant message and never saw that prompt, so it must
    /// not stay in the chat. For a turn the CLI started on its own, the
    /// earlier `user_message` events named in its `turn_started.messageIds`
    /// (unconsumed steers, which sit inside the previous turn) are reverted
    /// too. Returns the first reverted `idx` of the turn's span.
    pub fn revert_turn(&mut self, session_id: &str, turn_id: &str, at: i64) -> Result<u64> {
        let idx = self
            .turn_revert_start(session_id, turn_id)?
            .ok_or_else(|| StoreError::not_found("turn", turn_id))?;
        let start = find_turn_start(&self.tx, session_id, turn_id)?
            .ok_or_else(|| StoreError::not_found("turn", turn_id))?;
        self.tx.execute(
            "UPDATE session_events SET reverted_at = ?3
             WHERE session_id = ?1 AND idx < ?4 AND reverted_at IS NULL
               AND type = 'user_message'
               AND json_extract(payload, '$.messageId') IN (
                 SELECT value FROM json_each((
                   SELECT json_extract(payload, '$.messageIds') FROM session_events
                    WHERE session_id = ?1 AND idx = ?2)))",
            params![session_id, start as i64, at, idx as i64],
        )?;
        self.revert_events_from(session_id, idx, at)?;
        Ok(idx)
    }
}
