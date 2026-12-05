//! `turn_usage`: token usage and cost per turn (M3, owner: chat). Feeds
//! `usage.stats`.

use mx_proto::m3::TokenUsage;
use rusqlite::{OptionalExtension, Row, params};

use crate::error::Result;
use crate::tx::{Queries, WriteTx};

/// One turn's usage.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnUsageRow {
    pub session_id: String,
    pub turn_id: String,
    pub workspace_id: String,
    /// When the turn ended (ms).
    pub ts: i64,
    pub model: Option<String>,
    pub tokens: TokenUsage,
    pub cost_usd: f64,
}

const COLS: &str = "session_id, turn_id, workspace_id, ts, model, input, output, cache_read, cache_write, cost_usd";

fn row(r: &Row<'_>) -> rusqlite::Result<TurnUsageRow> {
    let n = |i: usize| -> rusqlite::Result<u64> { Ok(r.get::<_, i64>(i)?.max(0) as u64) };
    Ok(TurnUsageRow {
        session_id: r.get(0)?,
        turn_id: r.get(1)?,
        workspace_id: r.get(2)?,
        ts: r.get(3)?,
        model: r.get(4)?,
        tokens: TokenUsage {
            input: n(5)?,
            output: n(6)?,
            cache_read: n(7)?,
            cache_write: n(8)?,
        },
        cost_usd: r.get(9)?,
    })
}

/// Rows with `ts >= since`, oldest first.
pub fn list_since(q: &impl Queries, since: i64) -> Result<Vec<TurnUsageRow>> {
    let mut stmt = q.conn().prepare_cached(&format!(
        "SELECT {COLS} FROM turn_usage WHERE ts >= ?1 ORDER BY ts, session_id, turn_id"
    ))?;
    Ok(stmt
        .query_map([since], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn find(q: &impl Queries, session_id: &str, turn_id: &str) -> Result<Option<TurnUsageRow>> {
    Ok(q.conn()
        .query_row(
            &format!("SELECT {COLS} FROM turn_usage WHERE session_id = ?1 AND turn_id = ?2"),
            [session_id, turn_id],
            row,
        )
        .optional()?)
}

/// Inserts or replaces a row.
pub fn upsert(w: &mut WriteTx<'_>, u: &TurnUsageRow) -> Result<()> {
    let i = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    w.tx.execute(
        &format!(
            "INSERT INTO turn_usage ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT (session_id, turn_id) DO UPDATE SET workspace_id = excluded.workspace_id,
                 ts = excluded.ts, model = excluded.model, input = excluded.input,
                 output = excluded.output, cache_read = excluded.cache_read,
                 cache_write = excluded.cache_write, cost_usd = excluded.cost_usd"
        ),
        params![
            u.session_id,
            u.turn_id,
            u.workspace_id,
            u.ts,
            u.model,
            i(u.tokens.input),
            i(u.tokens.output),
            i(u.tokens.cache_read),
            i(u.tokens.cache_write),
            u.cost_usd
        ],
    )?;
    Ok(())
}

pub fn delete_session(w: &mut WriteTx<'_>, session_id: &str) -> Result<()> {
    w.tx.execute("DELETE FROM turn_usage WHERE session_id = ?1", [session_id])?;
    Ok(())
}
