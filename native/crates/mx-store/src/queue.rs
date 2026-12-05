//! `message_queue`: follow-up messages waiting for an idle session (§2.5, §2.8).
//!
//! States: `queued` → `sending` → `sent`, `queued` → `cancelled`, and
//! `sending` → `queued` (a send failed and the message goes back in line).
//! Every change bumps the session's revision because `queuedCount` changes.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::codec::{enum_str, from_json, parse_enum, to_json};
use crate::error::{Result, StoreError};
use crate::tx::{Queries, WriteTx};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QueueState {
    Queued,
    Sending,
    Sent,
    Cancelled,
}

impl QueueState {
    /// Whether `self → to` is allowed.
    pub fn can_become(self, to: QueueState) -> bool {
        use QueueState::*;
        matches!(
            (self, to),
            (Queued, Sending) | (Queued, Cancelled) | (Sending, Sent) | (Sending, Queued)
        )
    }
}

/// One queued follow-up message.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedMessage {
    /// The message id (also the `user_message` event's `messageId` once sent).
    pub id: String,
    pub session_id: String,
    /// Monotonic per session; lower runs first.
    pub position: i64,
    pub text: String,
    pub attachments: Vec<String>,
    /// `session.send`'s `clientMessageId`, unique per session.
    pub client_message_id: Option<String>,
    pub state: QueueState,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A message to enqueue.
#[derive(Debug, Clone, Default)]
pub struct NewQueuedMessage {
    /// `None` generates a UUIDv7.
    pub id: Option<String>,
    pub session_id: String,
    pub text: String,
    pub attachments: Vec<String>,
    pub client_message_id: Option<String>,
}

/// The 1-based place of a `queued` message in its session's line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuePosition {
    pub id: String,
    pub position: u32,
}

const COLS: &str =
    "id, session_id, position, text, attachments, client_message_id, state, created_at, updated_at";

struct Raw {
    id: String,
    session_id: String,
    position: i64,
    text: String,
    attachments: String,
    client_message_id: Option<String>,
    state: String,
    created_at: i64,
    updated_at: i64,
}

fn raw(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: r.get(0)?,
        session_id: r.get(1)?,
        position: r.get(2)?,
        text: r.get(3)?,
        attachments: r.get(4)?,
        client_message_id: r.get(5)?,
        state: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

impl Raw {
    fn into_message(self) -> Result<QueuedMessage> {
        Ok(QueuedMessage {
            attachments: from_json("message_queue.attachments", &self.attachments)?,
            state: parse_enum("message_queue.state", &self.state)?,
            id: self.id,
            session_id: self.session_id,
            position: self.position,
            text: self.text,
            client_message_id: self.client_message_id,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

fn query(
    conn: &Connection,
    sql_where: &str,
    p: impl rusqlite::Params,
) -> Result<Vec<QueuedMessage>> {
    let sql = format!("SELECT {COLS} FROM message_queue {sql_where}");
    let mut stmt = conn.prepare_cached(&sql)?;
    let raws = stmt
        .query_map(p, raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(Raw::into_message).collect()
}

fn find(conn: &Connection, id: &str) -> Result<Option<QueuedMessage>> {
    let sql = format!("SELECT {COLS} FROM message_queue WHERE id = ?1");
    conn.query_row(&sql, [id], raw)
        .optional()?
        .map(Raw::into_message)
        .transpose()
}

pub(crate) fn get(conn: &Connection, id: &str) -> Result<QueuedMessage> {
    find(conn, id)?.ok_or_else(|| StoreError::not_found("queued message", id))
}

pub(crate) fn next(conn: &Connection, session_id: &str) -> Result<Option<QueuedMessage>> {
    Ok(query(
        conn,
        "WHERE session_id = ?1 AND state = 'queued' ORDER BY position LIMIT 1",
        [session_id],
    )?
    .into_iter()
    .next())
}

pub(crate) fn list_active(conn: &Connection, session_id: &str) -> Result<Vec<QueuedMessage>> {
    query(
        conn,
        "WHERE session_id = ?1 AND state IN ('queued', 'sending') ORDER BY position",
        [session_id],
    )
}

pub(crate) fn positions(conn: &Connection, session_id: &str) -> Result<Vec<QueuePosition>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM message_queue WHERE session_id = ?1 AND state = 'queued' ORDER BY position",
    )?;
    let ids = stmt
        .query_map([session_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids
        .into_iter()
        .enumerate()
        .map(|(i, id)| QueuePosition {
            id,
            position: i as u32 + 1,
        })
        .collect())
}

pub(crate) fn find_by_client_id(
    conn: &Connection,
    session_id: &str,
    client_message_id: &str,
) -> Result<Option<QueuedMessage>> {
    Ok(query(
        conn,
        "WHERE session_id = ?1 AND client_message_id = ?2",
        params![session_id, client_message_id],
    )?
    .into_iter()
    .next())
}

impl WriteTx<'_> {
    /// Appends a message to the end of the session's queue. Idempotent on
    /// `client_message_id`: returns `(message, false)` when it already exists.
    pub fn enqueue(&mut self, new: NewQueuedMessage) -> Result<(QueuedMessage, bool)> {
        self.get_session(&new.session_id)?;
        if let Some(cid) = &new.client_message_id
            && let Some(existing) = self.find_queued_by_client_id(&new.session_id, cid)?
        {
            return Ok((existing, false));
        }
        let id = new.id.unwrap_or_else(crate::new_id);
        let now = self.now();
        let attachments = to_json("attachments", &new.attachments)?;
        self.tx
            .execute(
                "INSERT INTO message_queue (id, session_id, position, text, attachments,
                    client_message_id, state, created_at, updated_at)
                 SELECT ?1, ?2, COALESCE(MAX(position) + 1, 1), ?3, ?4, ?5, 'queued', ?6, ?6
                   FROM message_queue WHERE session_id = ?2",
                params![
                    id,
                    new.session_id,
                    new.text,
                    attachments,
                    new.client_message_id,
                    now
                ],
            )
            .map_err(|e| {
                crate::error::map_unique(e, || format!("queued message {id} already exists"))
            })?;
        self.touch_session(&new.session_id)?;
        Ok((self.get_queued(&id)?, true))
    }

    /// Moves a message to `state`. Setting the state it already has is a
    /// no-op; other transitions outside [`QueueState::can_become`] fail with
    /// `InvalidState`.
    pub fn set_queue_state(&mut self, id: &str, state: QueueState) -> Result<QueuedMessage> {
        let msg = self.get_queued(id)?;
        if msg.state == state {
            return Ok(msg);
        }
        if !msg.state.can_become(state) {
            return Err(StoreError::InvalidState(format!(
                "queued message {id} is {}; it cannot become {}",
                enum_str(&msg.state),
                enum_str(&state)
            )));
        }
        self.tx.execute(
            "UPDATE message_queue SET state = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, enum_str(&state), self.now()],
        )?;
        self.touch_session(&msg.session_id)?;
        self.get_queued(id)
    }

    /// `session.cancelQueued`: cancels a `queued` message of this session.
    pub fn cancel_queued(&mut self, session_id: &str, id: &str) -> Result<QueuedMessage> {
        let msg = self.get_queued(id)?;
        if msg.session_id != session_id {
            return Err(StoreError::not_found("queued message", id));
        }
        if msg.state != QueueState::Queued {
            return Err(StoreError::InvalidState(format!(
                "queued message {id} is already {}",
                enum_str(&msg.state)
            )));
        }
        self.set_queue_state(id, QueueState::Cancelled)
    }

    /// `session.updateQueued`: replaces the text of a message of this session
    /// that is still `queued` (`InvalidState` once it is `sending`, `sent` or
    /// `cancelled`). Bumps `updated_at`.
    pub fn update_queued_text(
        &mut self,
        session_id: &str,
        id: &str,
        text: &str,
    ) -> Result<QueuedMessage> {
        let msg = self.get_queued(id)?;
        if msg.session_id != session_id {
            return Err(StoreError::not_found("queued message", id));
        }
        if msg.state != QueueState::Queued {
            return Err(StoreError::InvalidState(format!(
                "queued message {id} is already {}",
                enum_str(&msg.state)
            )));
        }
        self.tx.execute(
            "UPDATE message_queue SET text = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, text, self.now()],
        )?;
        self.touch_session(session_id)?;
        self.get_queued(id)
    }

    /// Moves a `queued` message of this session to the front of the line
    /// (before every other `queued` message).
    pub fn move_queued_to_front(&mut self, session_id: &str, id: &str) -> Result<QueuedMessage> {
        let msg = self.get_queued(id)?;
        if msg.session_id != session_id {
            return Err(StoreError::not_found("queued message", id));
        }
        if msg.state != QueueState::Queued {
            return Err(StoreError::InvalidState(format!(
                "queued message {id} is already {}",
                enum_str(&msg.state)
            )));
        }
        let min: i64 = self.tx.query_row(
            "SELECT COALESCE(MIN(position), 1) FROM message_queue WHERE session_id = ?1",
            [session_id],
            |r| r.get(0),
        )?;
        if msg.position > min {
            self.tx.execute(
                "UPDATE message_queue SET position = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, min - 1, self.now()],
            )?;
            self.touch_session(session_id)?;
        }
        self.get_queued(id)
    }

    /// M3 `session.reorderQueued`: puts the session's `queued` messages in
    /// the given order. `ids` must name every `queued` message exactly once.
    pub fn reorder_queued(&mut self, session_id: &str, ids: &[String]) -> Result<()> {
        let queued = list_active(self.conn(), session_id)?
            .into_iter()
            .filter(|m| m.state == QueueState::Queued)
            .collect::<Vec<_>>();
        let mut want: Vec<&str> = ids.iter().map(String::as_str).collect();
        want.sort_unstable();
        want.dedup();
        let mut have: Vec<&str> = queued.iter().map(|m| m.id.as_str()).collect();
        have.sort_unstable();
        if want.len() != ids.len() || want != have {
            return Err(StoreError::InvalidState(
                "messageIds must list every queued message of the session once".to_owned(),
            ));
        }
        // The queued messages keep their slots in the line, in the new order.
        // Positions are unique per session: park them past the end first.
        let mut slots: Vec<i64> = queued.iter().map(|m| m.position).collect();
        slots.sort_unstable();
        let top: i64 = self.tx.query_row(
            "SELECT COALESCE(MAX(position), 0) FROM message_queue WHERE session_id = ?1",
            [session_id],
            |r| r.get(0),
        )?;
        let now = self.now();
        for (i, id) in ids.iter().enumerate() {
            self.tx.execute(
                "UPDATE message_queue SET position = ?2 WHERE id = ?1",
                params![id, top + 1 + i as i64],
            )?;
        }
        for (id, slot) in ids.iter().zip(slots) {
            self.tx.execute(
                "UPDATE message_queue SET position = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, slot, now],
            )?;
        }
        self.touch_session(session_id)?;
        Ok(())
    }

    /// Takes the next `queued` message and marks it `sending`, unless the
    /// session's queue is paused or a message is already `sending`.
    pub fn claim_next_queued(&mut self, session_id: &str) -> Result<Option<QueuedMessage>> {
        let rec = self.get_session_record(session_id)?;
        if rec.queue_paused {
            return Ok(None);
        }
        let sending: i64 = self.tx.query_row(
            "SELECT COUNT(*) FROM message_queue WHERE session_id = ?1 AND state = 'sending'",
            [session_id],
            |r| r.get(0),
        )?;
        if sending > 0 {
            return Ok(None);
        }
        match self.next_queued(session_id)? {
            Some(msg) => Ok(Some(self.set_queue_state(&msg.id, QueueState::Sending)?)),
            None => Ok(None),
        }
    }

    /// Cancels every `queued` message of a session (e.g. when it is stopped).
    /// Returns the cancelled messages.
    pub fn cancel_all_queued(&mut self, session_id: &str) -> Result<Vec<QueuedMessage>> {
        let queued = query(
            self.conn(),
            "WHERE session_id = ?1 AND state = 'queued' ORDER BY position",
            [session_id],
        )?;
        let mut out = Vec::with_capacity(queued.len());
        for m in queued {
            out.push(self.set_queue_state(&m.id, QueueState::Cancelled)?);
        }
        Ok(out)
    }
}
