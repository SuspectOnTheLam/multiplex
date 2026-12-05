//! `projects` + `project_repos`: multi-repo projects (M4, owner: lifecycle).
//! Part of `state`: writes bump the global revision and deletes leave
//! tombstones (entity `project`).

use mx_proto::m4::Project;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::error::{Result, StoreError, map_unique};
use crate::tx::{Queries, WriteTx};

const COLS: &str = "id, name, created_at, updated_at";

struct Raw {
    id: String,
    name: String,
    created_at: i64,
    updated_at: i64,
}

fn raw(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: r.get(0)?,
        name: r.get(1)?,
        created_at: r.get(2)?,
        updated_at: r.get(3)?,
    })
}

fn repo_ids(conn: &Connection, id: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT repo_id FROM project_repos WHERE project_id = ?1 ORDER BY sort_order, repo_id",
    )?;
    Ok(stmt
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

fn hydrate(conn: &Connection, raws: Vec<Raw>) -> Result<Vec<Project>> {
    raws.into_iter()
        .map(|r| {
            Ok(Project {
                repo_ids: repo_ids(conn, &r.id)?,
                id: r.id,
                name: r.name,
                created_at: r.created_at,
                updated_at: r.updated_at,
            })
        })
        .collect()
}

fn query(conn: &Connection, sql_where: &str, p: impl rusqlite::Params) -> Result<Vec<Project>> {
    let mut stmt = conn.prepare_cached(&format!("SELECT {COLS} FROM projects {sql_where}"))?;
    let raws = stmt
        .query_map(p, raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    hydrate(conn, raws)
}

/// Every project, by name.
pub fn list(q: &impl Queries) -> Result<Vec<Project>> {
    list_conn(q.conn())
}

pub fn find(q: &impl Queries, id: &str) -> Result<Option<Project>> {
    let conn = q.conn();
    let r = conn
        .query_row(
            &format!("SELECT {COLS} FROM projects WHERE id = ?1"),
            [id],
            raw,
        )
        .optional()?;
    Ok(match r {
        Some(r) => hydrate(conn, vec![r])?.pop(),
        None => None,
    })
}

pub fn get(q: &impl Queries, id: &str) -> Result<Project> {
    find(q, id)?.ok_or_else(|| StoreError::not_found("project", id))
}

/// The project with this name (case-insensitive), if any.
pub fn find_by_name(q: &impl Queries, name: &str) -> Result<Option<Project>> {
    let id: Option<String> = q
        .conn()
        .query_row(
            "SELECT id FROM projects WHERE name = ?1 COLLATE NOCASE",
            [name],
            |r| r.get(0),
        )
        .optional()?;
    match id {
        Some(id) => find(q, &id),
        None => Ok(None),
    }
}

/// Projects written after `since` (for `state` deltas).
pub(crate) fn changed_since(conn: &Connection, since: u64) -> Result<Vec<Project>> {
    query(
        conn,
        "WHERE revision > ?1 ORDER BY name COLLATE NOCASE, id",
        [since as i64],
    )
}

/// Every project (for `state.get`).
pub(crate) fn list_conn(conn: &Connection) -> Result<Vec<Project>> {
    query(conn, "ORDER BY name COLLATE NOCASE, id", [])
}

fn write_repos(w: &mut WriteTx<'_>, id: &str, repo_ids: &[String]) -> Result<()> {
    w.tx.execute("DELETE FROM project_repos WHERE project_id = ?1", [id])?;
    for (i, repo_id) in repo_ids.iter().enumerate() {
        w.tx.execute(
            "INSERT INTO project_repos (project_id, repo_id, sort_order) VALUES (?1, ?2, ?3)",
            params![id, repo_id, i as i64],
        )?;
    }
    Ok(())
}

/// Creates a project. Validation (≥ 2 repos, name rules) is the caller's;
/// a duplicate name (case-insensitive) is `StoreError::Conflict`, an unknown
/// repo id `NotFound`.
pub fn create(w: &mut WriteTx<'_>, name: &str, repo_ids: &[String]) -> Result<Project> {
    for r in repo_ids {
        w.get_repo(r)?;
    }
    let id = crate::new_id();
    let rev = w.revision()? as i64;
    let now = w.now();
    w.tx.execute(
        "INSERT INTO projects (id, name, created_at, updated_at, revision)
         VALUES (?1, ?2, ?3, ?3, ?4)",
        params![id, name, now, rev],
    )
    .map_err(|e| map_unique(e, || format!("a project named {name:?} already exists")))?;
    write_repos(w, &id, repo_ids)?;
    w.clear_tombstone("project", &id)?;
    get(w, &id)
}

/// Renames a project and/or replaces its repos (`None` = unchanged).
pub fn update(
    w: &mut WriteTx<'_>,
    id: &str,
    name: Option<&str>,
    repo_ids: Option<&[String]>,
) -> Result<Project> {
    let cur = get(w, id)?;
    if let Some(ids) = repo_ids {
        for r in ids {
            w.get_repo(r)?;
        }
    }
    let rev = w.revision()? as i64;
    let now = w.now();
    let name = name.unwrap_or(&cur.name);
    w.tx.execute(
        "UPDATE projects SET name = ?2, updated_at = ?3, revision = ?4 WHERE id = ?1",
        params![id, name, now, rev],
    )
    .map_err(|e| map_unique(e, || format!("a project named {name:?} already exists")))?;
    if let Some(ids) = repo_ids {
        write_repos(w, id, ids)?;
    }
    get(w, id)
}

/// Deletes a project (its `project_repos` rows cascade) and tombstones it.
pub fn delete(w: &mut WriteTx<'_>, id: &str) -> Result<()> {
    get(w, id)?;
    w.tombstone("project", id)?;
    w.tx.execute("DELETE FROM project_repos WHERE project_id = ?1", [id])?;
    w.tx.execute("DELETE FROM projects WHERE id = ?1", [id])?;
    Ok(())
}

/// Ids of the (non-deleted) workspaces of a project, archived included.
pub fn workspace_ids(q: &impl Queries, id: &str) -> Result<Vec<String>> {
    let mut stmt = q.conn().prepare_cached(
        "SELECT id FROM workspaces WHERE project_id = ?1 ORDER BY created_at, id",
    )?;
    Ok(stmt
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}
