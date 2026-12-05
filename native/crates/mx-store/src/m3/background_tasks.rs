//! `background_tasks`: SDK background tasks per session (M3, owner: chat).
//! The running count feeds `Session.backgroundTasks`.

use mx_proto::m3::chat::BackgroundTask;
use rusqlite::{OptionalExtension, Row, params};

use super::{enum_parse, enum_text};
use crate::error::Result;
use crate::tx::{Queries, WriteTx};

const COLS: &str = "id, kind, description, state, started_at, ended_at, tool_use_id, output_file";

fn row(r: &Row<'_>) -> rusqlite::Result<(BackgroundTask, String, String)> {
    Ok((
        BackgroundTask {
            id: r.get(0)?,
            kind: mx_proto::m3::chat::BackgroundTaskKind::Other,
            description: r.get(2)?,
            state: mx_proto::m3::chat::BackgroundTaskState::Running,
            started_at: r.get(4)?,
            ended_at: r.get(5)?,
            tool_use_id: r.get(6)?,
            output_file: r.get(7)?,
        },
        r.get(1)?,
        r.get(3)?,
    ))
}

fn finish(raw: (BackgroundTask, String, String)) -> Result<BackgroundTask> {
    let (mut t, kind, state) = raw;
    t.kind = enum_parse("background_tasks.kind", &kind)?;
    t.state = enum_parse("background_tasks.state", &state)?;
    Ok(t)
}

/// A session's tasks, oldest first.
pub fn list(q: &impl Queries, session_id: &str) -> Result<Vec<BackgroundTask>> {
    let mut stmt = q.conn().prepare_cached(&format!(
        "SELECT {COLS} FROM background_tasks WHERE session_id = ?1 ORDER BY started_at, id"
    ))?;
    let raws = stmt
        .query_map([session_id], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(finish).collect()
}

pub fn find(q: &impl Queries, session_id: &str, id: &str) -> Result<Option<BackgroundTask>> {
    q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM background_tasks WHERE session_id = ?1 AND id = ?2"),
            [session_id, id],
            row,
        )
        .optional()?
        .map(finish)
        .transpose()
}

/// Inserts or replaces a task.
pub fn upsert(w: &mut WriteTx<'_>, session_id: &str, t: &BackgroundTask) -> Result<()> {
    w.tx.execute(
        "INSERT INTO background_tasks (session_id, id, kind, description, state, started_at,
             ended_at, tool_use_id, output_file)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (session_id, id) DO UPDATE SET kind = excluded.kind,
             description = excluded.description, state = excluded.state,
             started_at = excluded.started_at, ended_at = excluded.ended_at,
             tool_use_id = excluded.tool_use_id, output_file = excluded.output_file",
        params![
            session_id,
            t.id,
            enum_text(&t.kind),
            t.description,
            enum_text(&t.state),
            t.started_at,
            t.ended_at,
            t.tool_use_id,
            t.output_file
        ],
    )?;
    Ok(())
}

pub fn delete(w: &mut WriteTx<'_>, session_id: &str, id: &str) -> Result<()> {
    w.tx.execute(
        "DELETE FROM background_tasks WHERE session_id = ?1 AND id = ?2",
        [session_id, id],
    )?;
    Ok(())
}
