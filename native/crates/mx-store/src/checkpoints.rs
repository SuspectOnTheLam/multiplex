//! `checkpoints`: the git refs taken at turn start and end (§2.8).

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::codec::{enum_str, parse_enum};
use crate::error::{Result, StoreError};
use crate::tx::{Queries, WriteTx};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckpointPhase {
    Start,
    End,
}

/// One recorded checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub id: String,
    pub session_id: String,
    pub turn_id: String,
    pub phase: CheckpointPhase,
    /// e.g. `refs/multiplex/checkpoints/session-<sid>-turn-<tid>-start`.
    pub ref_name: String,
    /// The checkpoint commit sha.
    pub commit: String,
    pub created_at: i64,
}

/// A checkpoint to record.
#[derive(Debug, Clone)]
pub struct NewCheckpoint {
    /// `None` generates a UUIDv7.
    pub id: Option<String>,
    pub session_id: String,
    pub turn_id: String,
    pub phase: CheckpointPhase,
    pub ref_name: String,
    pub commit: String,
}

const COLS: &str = "c.id, c.session_id, c.turn_id, c.phase, c.ref, c.\"commit\", c.created_at";

struct Raw {
    id: String,
    session_id: String,
    turn_id: String,
    phase: String,
    ref_name: String,
    commit: String,
    created_at: i64,
}

fn raw(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: r.get(0)?,
        session_id: r.get(1)?,
        turn_id: r.get(2)?,
        phase: r.get(3)?,
        ref_name: r.get(4)?,
        commit: r.get(5)?,
        created_at: r.get(6)?,
    })
}

impl Raw {
    fn into_checkpoint(self) -> Result<Checkpoint> {
        Ok(Checkpoint {
            phase: parse_enum("checkpoints.phase", &self.phase)?,
            id: self.id,
            session_id: self.session_id,
            turn_id: self.turn_id,
            ref_name: self.ref_name,
            commit: self.commit,
            created_at: self.created_at,
        })
    }
}

fn query(conn: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<Vec<Checkpoint>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let raws = stmt
        .query_map(p, raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(Raw::into_checkpoint).collect()
}

pub(crate) fn list(conn: &Connection, session_id: &str) -> Result<Vec<Checkpoint>> {
    query(
        conn,
        &format!(
            "SELECT {COLS} FROM checkpoints c WHERE c.session_id = ?1 ORDER BY c.created_at, c.rowid"
        ),
        [session_id],
    )
}

pub(crate) fn list_for_workspace(conn: &Connection, workspace_id: &str) -> Result<Vec<Checkpoint>> {
    query(
        conn,
        &format!(
            "SELECT {COLS} FROM checkpoints c JOIN sessions s ON s.id = c.session_id
             WHERE s.workspace_id = ?1 ORDER BY c.created_at, c.rowid"
        ),
        [workspace_id],
    )
}

pub(crate) fn get(
    conn: &Connection,
    session_id: &str,
    turn_id: &str,
    phase: CheckpointPhase,
) -> Result<Option<Checkpoint>> {
    let sql = format!(
        "SELECT {COLS} FROM checkpoints c WHERE c.session_id = ?1 AND c.turn_id = ?2 AND c.phase = ?3"
    );
    conn.query_row(&sql, params![session_id, turn_id, enum_str(&phase)], raw)
        .optional()?
        .map(Raw::into_checkpoint)
        .transpose()
}

impl WriteTx<'_> {
    /// Records a checkpoint. Re-recording the same (session, turn, phase)
    /// replaces its ref and commit.
    pub fn record_checkpoint(&mut self, new: NewCheckpoint) -> Result<Checkpoint> {
        self.get_session(&new.session_id)?;
        let id = new.id.unwrap_or_else(crate::new_id);
        let phase = enum_str(&new.phase);
        self.tx.execute(
            "INSERT INTO checkpoints (id, session_id, turn_id, phase, ref, \"commit\", created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (session_id, turn_id, phase)
             DO UPDATE SET ref = excluded.ref, \"commit\" = excluded.\"commit\",
                           created_at = excluded.created_at",
            params![
                id,
                new.session_id,
                new.turn_id,
                phase,
                new.ref_name,
                new.commit,
                self.now()
            ],
        )?;
        self.get_checkpoint(&new.session_id, &new.turn_id, new.phase)?
            .ok_or_else(|| StoreError::not_found("checkpoint", id))
    }

    /// Forgets the checkpoints of a session (after their refs were deleted).
    /// Returns how many rows were removed.
    pub fn delete_checkpoints(&mut self, session_id: &str) -> Result<usize> {
        Ok(self.tx.execute(
            "DELETE FROM checkpoints WHERE session_id = ?1",
            [session_id],
        )?)
    }
}
