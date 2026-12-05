//! `review_comments`: diff line comments stored by the daemon (M3, owner:
//! git).

use mx_proto::m3::git::{ReviewComment, ReviewCommentState};
use rusqlite::{OptionalExtension, Row, params};

use super::{enum_parse, enum_text};
use crate::error::Result;
use crate::tx::{Queries, WriteTx};

const COLS: &str = "id, workspace_id, path, line, side, line_text, body, author, session_id,
    state, content_hash, created_at, updated_at";

fn row(r: &Row<'_>) -> rusqlite::Result<(ReviewComment, String, String, String)> {
    Ok((
        ReviewComment {
            id: r.get(0)?,
            workspace_id: r.get(1)?,
            path: r.get(2)?,
            line: r.get(3)?,
            side: Default::default(),
            line_text: r.get(5)?,
            body: r.get(6)?,
            author: mx_proto::m3::git::CommentAuthor::User,
            session_id: r.get(8)?,
            state: Default::default(),
            content_hash: r.get(10)?,
            created_at: r.get(11)?,
            updated_at: r.get(12)?,
        },
        r.get(4)?,
        r.get(7)?,
        r.get(9)?,
    ))
}

fn finish(raw: (ReviewComment, String, String, String)) -> Result<ReviewComment> {
    let (mut c, side, author, state) = raw;
    c.side = enum_parse("review_comments.side", &side)?;
    c.author = enum_parse("review_comments.author", &author)?;
    c.state = enum_parse("review_comments.state", &state)?;
    Ok(c)
}

/// A workspace's comments, oldest first.
pub fn list(q: &impl Queries, workspace_id: &str) -> Result<Vec<ReviewComment>> {
    let mut stmt = q.conn().prepare_cached(&format!(
        "SELECT {COLS} FROM review_comments WHERE workspace_id = ?1 ORDER BY created_at, id"
    ))?;
    let raws = stmt
        .query_map([workspace_id], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(finish).collect()
}

pub fn find(q: &impl Queries, id: &str) -> Result<Option<ReviewComment>> {
    q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM review_comments WHERE id = ?1"),
            [id],
            row,
        )
        .optional()?
        .map(finish)
        .transpose()
}

pub fn get(q: &impl Queries, id: &str) -> Result<ReviewComment> {
    find(q, id)?.ok_or_else(|| super::not_found("review comment", id))
}

/// Inserts a comment as given (`id`, timestamps included).
pub fn insert(w: &mut WriteTx<'_>, c: &ReviewComment) -> Result<ReviewComment> {
    w.tx.execute(
        &format!(
            "INSERT INTO review_comments ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
        ),
        params![
            c.id,
            c.workspace_id,
            c.path,
            c.line,
            enum_text(&c.side),
            c.line_text,
            c.body,
            enum_text(&c.author),
            c.session_id,
            enum_text(&c.state),
            c.content_hash,
            c.created_at,
            c.updated_at
        ],
    )?;
    get(w, &c.id)
}

pub fn update_body(w: &mut WriteTx<'_>, id: &str, body: &str) -> Result<ReviewComment> {
    let now = w.now();
    let n = w.tx.execute(
        "UPDATE review_comments SET body = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, body, now],
    )?;
    if n == 0 {
        return Err(super::not_found("review comment", id));
    }
    get(w, id)
}

/// Fails with NOT_FOUND, changing nothing, when any of `ids` is not a
/// stored comment, so a caller working from a stale list is told.
fn require_all(w: &WriteTx<'_>, ids: &[String]) -> Result<()> {
    for id in ids {
        if find(w, id)?.is_none() {
            return Err(super::not_found("review comment", id));
        }
    }
    Ok(())
}

/// Sets the state of every comment in `ids`; NOT_FOUND (and no change)
/// when one of them does not exist.
pub fn set_state(w: &mut WriteTx<'_>, ids: &[String], state: ReviewCommentState) -> Result<()> {
    require_all(w, ids)?;
    let now = w.now();
    for id in ids {
        w.tx.execute(
            "UPDATE review_comments SET state = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, state.as_str(), now],
        )?;
    }
    Ok(())
}

/// Deletes every comment in `ids`; NOT_FOUND (and no change) when one of
/// them does not exist.
pub fn delete(w: &mut WriteTx<'_>, ids: &[String]) -> Result<()> {
    require_all(w, ids)?;
    for id in ids {
        w.tx.execute("DELETE FROM review_comments WHERE id = ?1", [id])?;
    }
    Ok(())
}
