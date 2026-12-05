//! `snippets`: local text snippets (M3, owner: chat).

use mx_proto::m3::chat::Snippet;
use rusqlite::{OptionalExtension, Row, params};

use crate::error::{Result, map_unique};
use crate::tx::{Queries, WriteTx};

const COLS: &str = "id, name, keyword, body, created_at, updated_at";

fn row(r: &Row<'_>) -> rusqlite::Result<Snippet> {
    Ok(Snippet {
        id: r.get(0)?,
        name: r.get(1)?,
        keyword: r.get(2)?,
        body: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
        // M4 foundation: local snippets (org ones come from the cloud cache).
        source: None,
        org_id: None,
    })
}

/// Every snippet, by name.
pub fn list(q: &impl Queries) -> Result<Vec<Snippet>> {
    let mut stmt = q.conn().prepare_cached(&format!(
        "SELECT {COLS} FROM snippets ORDER BY name COLLATE NOCASE, id"
    ))?;
    Ok(stmt
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn find(q: &impl Queries, id: &str) -> Result<Option<Snippet>> {
    Ok(q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM snippets WHERE id = ?1"),
            [id],
            row,
        )
        .optional()?)
}

/// Inserts or replaces a snippet (`id` None = new). A duplicate keyword is
/// a `Conflict`.
pub fn save(
    w: &mut WriteTx<'_>,
    id: Option<&str>,
    name: &str,
    keyword: Option<&str>,
    body: &str,
) -> Result<Snippet> {
    let now = w.now();
    let id = id.map(str::to_owned).unwrap_or_else(crate::new_id);
    w.tx.execute(
        "INSERT INTO snippets (id, name, keyword, body, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT (id) DO UPDATE SET name = excluded.name, keyword = excluded.keyword,
             body = excluded.body, updated_at = excluded.updated_at",
        params![id, name, keyword, body, now],
    )
    .map_err(|e| map_unique(e, || format!("a snippet with keyword {keyword:?} exists")))?;
    find(w, &id)?.ok_or_else(|| super::not_found("snippet", &id))
}

pub fn delete(w: &mut WriteTx<'_>, id: &str) -> Result<()> {
    let n = w.tx.execute("DELETE FROM snippets WHERE id = ?1", [id])?;
    if n == 0 {
        return Err(super::not_found("snippet", id));
    }
    Ok(())
}
