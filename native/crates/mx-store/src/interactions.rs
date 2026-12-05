//! `interactions`: permission prompts, questions and plan reviews (§2.4, §2.8).
//!
//! Creating or resolving an interaction also appends the matching session
//! event (`interaction` / `interaction_resolved`) in the same transaction, so
//! the table and the event log never disagree. The first resolution wins;
//! later ones fail with [`StoreError::AlreadyResolved`].

use mx_proto::{
    Decision, Interaction, InteractionResolution, InteractionStatus, ResolvedBy, SessionEvent,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::codec::{enum_str, from_json, parse_enum, to_json};
use crate::error::{Result, StoreError};
use crate::events::SessionEventRow;
use crate::tx::{Queries, WriteTx};

/// `by.clientKind` of resolutions the daemon makes on its own (restart,
/// interrupt, plan auto-reject). Such resolutions give the interaction the
/// status `cancelled`.
pub const DAEMON_CLIENT_KIND: &str = "daemon";
/// `by.name` of resolutions the daemon makes on its own.
pub const DAEMON_NAME: &str = "Multiplex";
/// The message of interactions denied at daemon start (§2.8).
pub const RESTART_MESSAGE: &str = "Multiplex restarted";
/// The message of interactions denied by an interrupt (§2.8).
pub const INTERRUPT_MESSAGE: &str = "Stopped by the user.";

/// Who resolves interactions automatically.
pub fn daemon_resolver() -> ResolvedBy {
    ResolvedBy {
        client_kind: DAEMON_CLIENT_KIND.to_owned(),
        name: DAEMON_NAME.to_owned(),
    }
}

/// The status an interaction gets from a resolution: `cancelled` when the
/// daemon resolved it on its own, `resolved` otherwise.
pub fn status_for(resolution: &InteractionResolution) -> InteractionStatus {
    if resolution.by.client_kind == DAEMON_CLIENT_KIND {
        InteractionStatus::Cancelled
    } else {
        InteractionStatus::Resolved
    }
}

/// The event id used for an interaction's `interaction` event.
pub fn created_event_id(interaction_id: &str) -> String {
    format!("interaction:{interaction_id}")
}

/// The event id used for an interaction's `interaction_resolved` event.
pub fn resolved_event_id(interaction_id: &str) -> String {
    format!("interaction_resolved:{interaction_id}")
}

/// One stored interaction.
#[derive(Debug, Clone, PartialEq)]
pub struct InteractionRecord {
    pub id: String,
    pub session_id: String,
    pub interaction: Interaction,
    pub status: InteractionStatus,
    pub resolution: Option<InteractionResolution>,
    pub created_at: i64,
    pub resolved_at: Option<i64>,
}

const COLS: &str = "id, session_id, payload, status, resolution, created_at, resolved_at";

struct Raw {
    id: String,
    session_id: String,
    payload: String,
    status: String,
    resolution: Option<String>,
    created_at: i64,
    resolved_at: Option<i64>,
}

fn raw(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: r.get(0)?,
        session_id: r.get(1)?,
        payload: r.get(2)?,
        status: r.get(3)?,
        resolution: r.get(4)?,
        created_at: r.get(5)?,
        resolved_at: r.get(6)?,
    })
}

impl Raw {
    fn into_record(self) -> Result<InteractionRecord> {
        Ok(InteractionRecord {
            interaction: from_json("interactions.payload", &self.payload)?,
            status: parse_enum("interactions.status", &self.status)?,
            resolution: self
                .resolution
                .as_deref()
                .map(|s| from_json("interactions.resolution", s))
                .transpose()?,
            id: self.id,
            session_id: self.session_id,
            created_at: self.created_at,
            resolved_at: self.resolved_at,
        })
    }
}

fn find(conn: &Connection, id: &str) -> Result<Option<InteractionRecord>> {
    let sql = format!("SELECT {COLS} FROM interactions WHERE id = ?1");
    conn.query_row(&sql, [id], raw)
        .optional()?
        .map(Raw::into_record)
        .transpose()
}

pub(crate) fn get(conn: &Connection, id: &str) -> Result<InteractionRecord> {
    find(conn, id)?.ok_or_else(|| StoreError::not_found("interaction", id))
}

pub(crate) fn list(
    conn: &Connection,
    session_id: Option<&str>,
    pending_only: bool,
) -> Result<Vec<InteractionRecord>> {
    let sql = format!(
        "SELECT {COLS} FROM interactions
         WHERE (?1 IS NULL OR session_id = ?1) AND (NOT ?2 OR status = 'pending')
         ORDER BY created_at, rowid"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let raws = stmt
        .query_map(params![session_id, pending_only], raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(Raw::into_record).collect()
}

impl WriteTx<'_> {
    /// Persists a pending interaction and appends its `interaction` event
    /// (event id `interaction:<id>`, timestamp `at`).
    pub fn create_interaction(
        &mut self,
        session_id: &str,
        id: Option<String>,
        interaction: &Interaction,
        at: i64,
    ) -> Result<(InteractionRecord, SessionEventRow)> {
        self.get_session(session_id)?;
        let id = id.unwrap_or_else(crate::new_id);
        self.tx
            .execute(
                "INSERT INTO interactions (id, session_id, payload, status, created_at)
                 VALUES (?1, ?2, ?3, 'pending', ?4)",
                params![id, session_id, to_json("interaction", interaction)?, at],
            )
            .map_err(|e| {
                crate::error::map_unique(e, || format!("interaction {id} already exists"))
            })?;
        let event = SessionEvent::Interaction {
            interaction_id: id.clone(),
            interaction: interaction.clone(),
        };
        let row = self
            .append_event(session_id, &created_event_id(&id), &event, at)?
            .ok_or_else(|| {
                StoreError::Conflict(format!("interaction event for {id} already exists"))
            })?;
        Ok((self.get_interaction(&id)?, row))
    }

    /// `session.resolve`: the first resolution wins. Appends the
    /// `interaction_resolved` event (event id `interaction_resolved:<id>`,
    /// timestamp `resolution.at`). Later calls fail with `AlreadyResolved`
    /// carrying the winner's `by`.
    pub fn resolve_interaction(
        &mut self,
        session_id: &str,
        id: &str,
        resolution: &InteractionResolution,
    ) -> Result<(InteractionRecord, SessionEventRow)> {
        let status = status_for(resolution);
        let updated = self.tx.execute(
            "UPDATE interactions SET status = ?3, resolution = ?4, resolved_at = ?5
             WHERE id = ?1 AND session_id = ?2 AND status = 'pending'",
            params![
                id,
                session_id,
                enum_str(&status),
                to_json("resolution", resolution)?,
                resolution.at
            ],
        )?;
        if updated == 0 {
            let existing = self.get_interaction(id)?;
            if existing.session_id != session_id {
                return Err(StoreError::not_found("interaction", id));
            }
            return Err(match existing.resolution {
                Some(r) => StoreError::AlreadyResolved {
                    by: r.by.clone(),
                    resolution: Box::new(r),
                },
                None => StoreError::InvalidState(format!(
                    "interaction {id} is {}",
                    enum_str(&existing.status)
                )),
            });
        }
        let event = SessionEvent::InteractionResolved {
            interaction_id: id.to_owned(),
            resolution: resolution.clone(),
        };
        let row = self
            .append_event(session_id, &resolved_event_id(id), &event, resolution.at)?
            .ok_or_else(|| {
                StoreError::Conflict(format!("resolution event for {id} already exists"))
            })?;
        Ok((self.get_interaction(id)?, row))
    }

    /// Denies every pending interaction of one session (or of all sessions
    /// when `session_id` is `None`) on the daemon's behalf, with `message`.
    /// They become `cancelled`. Returns what was resolved, oldest first.
    pub fn cancel_pending_interactions(
        &mut self,
        session_id: Option<&str>,
        message: &str,
        at: i64,
    ) -> Result<Vec<(InteractionRecord, SessionEventRow)>> {
        let pending = self.list_pending_interactions(session_id)?;
        let mut out = Vec::with_capacity(pending.len());
        for p in pending {
            let resolution = InteractionResolution {
                decision: Decision::Deny,
                message: Some(message.to_owned()),
                answers: None,
                by: daemon_resolver(),
                at,
            };
            out.push(self.resolve_interaction(&p.session_id, &p.id, &resolution)?);
        }
        Ok(out)
    }

    /// On daemon start: every pending interaction is denied with "Multiplex
    /// restarted" (§2.8).
    pub fn deny_all_pending_on_startup(
        &mut self,
        at: i64,
    ) -> Result<Vec<(InteractionRecord, SessionEventRow)>> {
        self.cancel_pending_interactions(None, RESTART_MESSAGE, at)
    }
}
