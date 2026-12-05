//! `artifact_publications`: which workspace file was published as which
//! cloud artifact (M4, owner: cloud). Not part of `state`.

use rusqlite::{OptionalExtension, Row, params};

use crate::error::Result;
use crate::tx::{Queries, WriteTx};

/// One published workspace file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactPublication {
    pub workspace_id: String,
    /// Workspace-relative path (inside `.multiplex/`).
    pub path: String,
    pub artifact_id: String,
    pub version: u32,
    /// `"private" | "org" | "public"`.
    pub visibility: String,
    pub url: String,
    pub updated_at: i64,
}

const COLS: &str = "workspace_id, path, artifact_id, version, visibility, url, updated_at";

fn row(r: &Row<'_>) -> rusqlite::Result<ArtifactPublication> {
    Ok(ArtifactPublication {
        workspace_id: r.get(0)?,
        path: r.get(1)?,
        artifact_id: r.get(2)?,
        version: r.get::<_, i64>(3)?.clamp(0, u32::MAX as i64) as u32,
        visibility: r.get(4)?,
        url: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

pub fn get(
    q: &impl Queries,
    workspace_id: &str,
    path: &str,
) -> Result<Option<ArtifactPublication>> {
    Ok(q.conn()
        .query_row(
            &format!(
                "SELECT {COLS} FROM artifact_publications WHERE workspace_id = ?1 AND path = ?2"
            ),
            params![workspace_id, path],
            row,
        )
        .optional()?)
}

/// The publication of an artifact id, if this device published it.
pub fn find_by_artifact(
    q: &impl Queries,
    artifact_id: &str,
) -> Result<Option<ArtifactPublication>> {
    Ok(q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM artifact_publications WHERE artifact_id = ?1"),
            [artifact_id],
            row,
        )
        .optional()?)
}

/// Every publication of a workspace (`None` = all), newest first.
pub fn list(q: &impl Queries, workspace_id: Option<&str>) -> Result<Vec<ArtifactPublication>> {
    let conn = q.conn();
    let rows = match workspace_id {
        Some(w) => {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {COLS} FROM artifact_publications WHERE workspace_id = ?1
                 ORDER BY updated_at DESC, path"
            ))?;
            stmt.query_map([w], row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        }
        None => {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {COLS} FROM artifact_publications ORDER BY updated_at DESC, path"
            ))?;
            stmt.query_map([], row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        }
    };
    Ok(rows)
}

/// Inserts or replaces the publication of `(workspace_id, path)`.
pub fn upsert(w: &mut WriteTx<'_>, p: &ArtifactPublication) -> Result<()> {
    w.tx.execute(
        "INSERT INTO artifact_publications (workspace_id, path, artifact_id, version, visibility,
            url, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (workspace_id, path) DO UPDATE SET artifact_id = excluded.artifact_id,
            version = excluded.version, visibility = excluded.visibility, url = excluded.url,
            updated_at = excluded.updated_at",
        params![
            p.workspace_id,
            p.path,
            p.artifact_id,
            p.version as i64,
            p.visibility,
            p.url,
            p.updated_at
        ],
    )?;
    Ok(())
}

/// Forgets every publication of an artifact (after unpublish). Returns
/// how many rows were removed.
pub fn delete_by_artifact(w: &mut WriteTx<'_>, artifact_id: &str) -> Result<usize> {
    Ok(w.tx.execute(
        "DELETE FROM artifact_publications WHERE artifact_id = ?1",
        [artifact_id],
    )?)
}

/// Forgets one workspace file's publication.
pub fn delete(w: &mut WriteTx<'_>, workspace_id: &str, path: &str) -> Result<usize> {
    Ok(w.tx.execute(
        "DELETE FROM artifact_publications WHERE workspace_id = ?1 AND path = ?2",
        params![workspace_id, path],
    )?)
}
