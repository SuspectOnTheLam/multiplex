//! `team_shares`: local workspaces shared with the org (M4, owner: team).
//! Not part of `state`. Rows cascade with their workspace.

use rusqlite::{OptionalExtension, Row, params};

use crate::error::Result;
use crate::tx::{Queries, WriteTx};

/// A shared local workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamShare {
    pub workspace_id: String,
    pub share_id: String,
    pub org_id: String,
    /// `"org" | "users"`.
    pub access: String,
    /// When the last transcript snapshot was uploaded (ms).
    pub snapshot_at: Option<i64>,
}

const COLS: &str = "workspace_id, share_id, org_id, access, snapshot_at";

fn row(r: &Row<'_>) -> rusqlite::Result<TeamShare> {
    Ok(TeamShare {
        workspace_id: r.get(0)?,
        share_id: r.get(1)?,
        org_id: r.get(2)?,
        access: r.get(3)?,
        snapshot_at: r.get(4)?,
    })
}

pub fn get(q: &impl Queries, workspace_id: &str) -> Result<Option<TeamShare>> {
    Ok(q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM team_shares WHERE workspace_id = ?1"),
            [workspace_id],
            row,
        )
        .optional()?)
}

pub fn find_by_share(q: &impl Queries, share_id: &str) -> Result<Option<TeamShare>> {
    Ok(q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM team_shares WHERE share_id = ?1"),
            [share_id],
            row,
        )
        .optional()?)
}

/// Every share (`org_id` = `None`: of every org).
pub fn list(q: &impl Queries, org_id: Option<&str>) -> Result<Vec<TeamShare>> {
    let conn = q.conn();
    let rows = match org_id {
        Some(o) => {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {COLS} FROM team_shares WHERE org_id = ?1 ORDER BY workspace_id"
            ))?;
            stmt.query_map([o], row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        }
        None => {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {COLS} FROM team_shares ORDER BY workspace_id"
            ))?;
            stmt.query_map([], row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        }
    };
    Ok(rows)
}

/// Inserts or replaces a workspace's share.
pub fn upsert(w: &mut WriteTx<'_>, s: &TeamShare) -> Result<()> {
    w.get_workspace(&s.workspace_id)?;
    w.tx.execute(
        "INSERT INTO team_shares (workspace_id, share_id, org_id, access, snapshot_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (workspace_id) DO UPDATE SET share_id = excluded.share_id,
            org_id = excluded.org_id, access = excluded.access, snapshot_at = excluded.snapshot_at",
        params![
            s.workspace_id,
            s.share_id,
            s.org_id,
            s.access,
            s.snapshot_at
        ],
    )?;
    Ok(())
}

/// Records the last snapshot upload. Returns false when not shared.
pub fn set_snapshot_at(w: &mut WriteTx<'_>, workspace_id: &str, at: i64) -> Result<bool> {
    Ok(w.tx.execute(
        "UPDATE team_shares SET snapshot_at = ?2 WHERE workspace_id = ?1",
        params![workspace_id, at],
    )? > 0)
}

/// Removes a workspace's share. Returns false when it was not shared.
pub fn delete(w: &mut WriteTx<'_>, workspace_id: &str) -> Result<bool> {
    Ok(w.tx.execute(
        "DELETE FROM team_shares WHERE workspace_id = ?1",
        [workspace_id],
    )? > 0)
}
