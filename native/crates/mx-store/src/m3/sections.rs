//! `sections`: user-defined sidebar sections (M3, owner: shell). Part of
//! `state`: writes bump the global revision and deletes leave tombstones.

use mx_proto::m3::Section;
use rusqlite::{OptionalExtension, Row, params};

use crate::error::Result;
use crate::tx::{Queries, WriteTx};

const COLS: &str = "id, name, sort_order, created_at, updated_at";

fn row(r: &Row<'_>) -> rusqlite::Result<Section> {
    Ok(Section {
        id: r.get(0)?,
        name: r.get(1)?,
        sort_order: r.get(2)?,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
    })
}

/// Every section, in sidebar order.
pub fn list(q: &impl Queries) -> Result<Vec<Section>> {
    let mut stmt = q.conn().prepare_cached(&format!(
        "SELECT {COLS} FROM sections ORDER BY sort_order, created_at, id"
    ))?;
    Ok(stmt
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn find(q: &impl Queries, id: &str) -> Result<Option<Section>> {
    Ok(q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM sections WHERE id = ?1"),
            [id],
            row,
        )
        .optional()?)
}

pub fn get(q: &impl Queries, id: &str) -> Result<Section> {
    find(q, id)?.ok_or_else(|| super::not_found("section", id))
}

/// Sections written after `since` (for `state` deltas).
pub(crate) fn changed_since(conn: &rusqlite::Connection, since: u64) -> Result<Vec<Section>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLS} FROM sections WHERE revision > ?1 ORDER BY sort_order, created_at, id"
    ))?;
    Ok(stmt
        .query_map([since as i64], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Every section (for `state.get`).
pub(crate) fn list_conn(conn: &rusqlite::Connection) -> Result<Vec<Section>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {COLS} FROM sections ORDER BY sort_order, created_at, id"
    ))?;
    Ok(stmt
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Creates a section at the end of the order.
pub fn create(w: &mut WriteTx<'_>, name: &str) -> Result<Section> {
    let id = crate::new_id();
    let rev = w.revision()? as i64;
    let now = w.now();
    let next: i64 = w.tx.query_row(
        "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM sections",
        [],
        |r| r.get(0),
    )?;
    w.tx.execute(
        "INSERT INTO sections (id, name, sort_order, created_at, updated_at, revision)
         VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
        params![id, name, next, now, rev],
    )?;
    w.clear_tombstone("section", &id)?;
    get(w, &id)
}

/// Renames a section.
pub fn rename(w: &mut WriteTx<'_>, id: &str, name: &str) -> Result<Section> {
    let rev = w.revision()? as i64;
    let now = w.now();
    let n = w.tx.execute(
        "UPDATE sections SET name = ?2, updated_at = ?3, revision = ?4 WHERE id = ?1",
        params![id, name, now, rev],
    )?;
    if n == 0 {
        return Err(super::not_found("section", id));
    }
    get(w, id)
}

/// Sets the order: `ids` first, in that order; unlisted sections keep their
/// relative order after them.
pub fn reorder(w: &mut WriteTx<'_>, ids: &[String]) -> Result<()> {
    let mut all = list(w)?;
    all.sort_by_key(|s| ids.iter().position(|i| *i == s.id).unwrap_or(usize::MAX));
    let rev = w.revision()? as i64;
    let now = w.now();
    for (i, s) in all.iter().enumerate() {
        if s.sort_order != i as i64 {
            w.tx.execute(
                "UPDATE sections SET sort_order = ?2, updated_at = ?3, revision = ?4 WHERE id = ?1",
                params![s.id, i as i64, now, rev],
            )?;
        }
    }
    Ok(())
}

/// Deletes a section; its workspaces lose `sectionId` (and are touched so
/// clients see it).
pub fn delete(w: &mut WriteTx<'_>, id: &str) -> Result<()> {
    get(w, id)?;
    let rev = w.revision()? as i64;
    let now = w.now();
    w.tx.execute(
        "UPDATE workspaces SET section_id = NULL, revision = ?2, updated_at = ?3
         WHERE section_id = ?1",
        params![id, rev, now],
    )?;
    w.tombstone("section", id)?;
    w.tx.execute("DELETE FROM sections WHERE id = ?1", [id])?;
    Ok(())
}
