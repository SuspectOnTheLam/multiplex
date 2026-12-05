//! Numbered schema migrations (`migrations/NNNN_name.sql` with a matching
//! `NNNN_name.down.sql`), tracked in `PRAGMA user_version`.

use rusqlite::{Connection, TransactionBehavior};

use crate::error::{Result, StoreError};

/// One schema step.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// 1-based; `user_version` equals the version of the last applied step.
    pub version: u32,
    pub name: &'static str,
    pub up: &'static str,
    pub down: &'static str,
}

/// Every migration, in order. Versions are contiguous from 1.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "core",
        up: include_str!("../migrations/0001_core.sql"),
        down: include_str!("../migrations/0001_core.down.sql"),
    },
    Migration {
        version: 2,
        name: "session_runtime",
        up: include_str!("../migrations/0002_session_runtime.sql"),
        down: include_str!("../migrations/0002_session_runtime.down.sql"),
    },
    Migration {
        version: 3,
        name: "m2",
        up: include_str!("../migrations/0003_m2.sql"),
        down: include_str!("../migrations/0003_m2.down.sql"),
    },
    Migration {
        version: 4,
        name: "m3",
        up: include_str!("../migrations/0004_m3.sql"),
        down: include_str!("../migrations/0004_m3.down.sql"),
    },
    Migration {
        version: 5,
        name: "m4",
        up: include_str!("../migrations/0005_m4.sql"),
        down: include_str!("../migrations/0005_m4.down.sql"),
    },
];

/// The schema version this build writes.
pub const LATEST_VERSION: u32 = MIGRATIONS.len() as u32;

/// The database's `user_version`.
pub fn user_version(conn: &Connection) -> Result<u32> {
    let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    u32::try_from(v).map_err(|_| StoreError::Corrupt(format!("user_version {v} out of range")))
}

/// Refuses a database written by a newer app.
pub fn check_not_newer(conn: &Connection) -> Result<u32> {
    let found = user_version(conn)?;
    if found > LATEST_VERSION {
        return Err(StoreError::DbTooNew {
            found,
            supported: LATEST_VERSION,
        });
    }
    Ok(found)
}

/// Applies every pending migration. Returns the versions applied.
pub fn migrate_up(conn: &mut Connection) -> Result<Vec<u32>> {
    migrate_to(conn, LATEST_VERSION)
}

/// Moves the schema to `target`, applying up or down steps. Returns the
/// versions applied (up) or reverted (down), in the order they ran. See
/// [`migrate_with`] for how each step runs.
pub fn migrate_to(conn: &mut Connection, target: u32) -> Result<Vec<u32>> {
    migrate_with(conn, MIGRATIONS, target)
}

/// [`migrate_to`] over an explicit migration list (versions contiguous from
/// 1). Used by tests and tools; the app uses [`MIGRATIONS`].
///
/// Foreign-key enforcement is switched off for the whole run, outside any
/// transaction (`PRAGMA foreign_keys` is a no-op inside one). A step may
/// therefore rebuild a parent table (create new, copy, drop old, rename)
/// without `ON DELETE CASCADE` wiping its children. Each step runs in its own
/// `BEGIN IMMEDIATE` transaction together with its `user_version` update,
/// and `PRAGMA foreign_key_check` must come back clean before it commits;
/// otherwise the step rolls back with [`StoreError::MigrationForeignKeys`].
/// The connection's previous `foreign_keys` setting is restored afterwards,
/// also on failure. Must be called outside a transaction.
pub fn migrate_with(
    conn: &mut Connection,
    migrations: &[Migration],
    target: u32,
) -> Result<Vec<u32>> {
    let latest = migrations.last().map_or(0, |m| m.version);
    let current = user_version(conn)?;
    if current > latest {
        return Err(StoreError::DbTooNew {
            found: current,
            supported: latest,
        });
    }
    if target > latest {
        return Err(StoreError::InvalidState(format!(
            "no migration {target}; latest is {latest}"
        )));
    }
    if target == current {
        return Ok(Vec::new());
    }
    if !conn.is_autocommit() {
        return Err(StoreError::InvalidState(
            "migrations must run outside a transaction".into(),
        ));
    }
    let fk_was_on = foreign_keys_enabled(conn)?;
    if fk_was_on {
        set_foreign_keys(conn, false)?;
    }
    let result = run_steps(conn, migrations, current, target);
    if fk_was_on {
        // Restore even when a step failed; report the step's error first.
        let restored = set_foreign_keys(conn, true);
        let ran = result?;
        restored?;
        Ok(ran)
    } else {
        result
    }
}

fn run_steps(
    conn: &mut Connection,
    migrations: &[Migration],
    current: u32,
    target: u32,
) -> Result<Vec<u32>> {
    let mut ran = Vec::new();
    if target >= current {
        for m in migrations
            .iter()
            .filter(|m| m.version > current && m.version <= target)
        {
            run_step(conn, m, m.up, m.version)?;
            ran.push(m.version);
        }
    } else {
        for m in migrations
            .iter()
            .rev()
            .filter(|m| m.version <= current && m.version > target)
        {
            run_step(conn, m, m.down, m.version - 1)?;
            ran.push(m.version);
        }
    }
    Ok(ran)
}

fn foreign_keys_enabled(conn: &Connection) -> Result<bool> {
    Ok(conn.pragma_query_value(None, "foreign_keys", |r| r.get::<_, i64>(0))? != 0)
}

/// Sets `PRAGMA foreign_keys` and checks that it took effect.
fn set_foreign_keys(conn: &Connection, on: bool) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", on)?;
    if foreign_keys_enabled(conn)? != on {
        return Err(StoreError::InvalidState(format!(
            "could not set foreign_keys = {on}"
        )));
    }
    Ok(())
}

/// At most this many violations are described in the error.
const MAX_REPORTED_VIOLATIONS: usize = 5;

fn run_step(conn: &mut Connection, m: &Migration, sql: &str, new_version: u32) -> Result<()> {
    let wrap = |source| StoreError::Migration {
        version: m.version,
        name: m.name,
        source,
    };
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(wrap)?;
    tx.execute_batch(sql).map_err(wrap)?;
    let violations = foreign_key_violations(&tx).map_err(wrap)?;
    if !violations.is_empty() {
        // Dropping `tx` rolls the step back.
        return Err(StoreError::MigrationForeignKeys {
            version: m.version,
            name: m.name,
            count: violations.len(),
            sample: violations
                .into_iter()
                .take(MAX_REPORTED_VIOLATIONS)
                .collect::<Vec<_>>()
                .join("; "),
        });
    }
    tx.pragma_update(None, "user_version", new_version)
        .map_err(wrap)?;
    tx.commit().map_err(wrap)?;
    Ok(())
}

/// `PRAGMA foreign_key_check`, one line per violating row.
fn foreign_key_violations(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    stmt.query_map([], |r| {
        let table: String = r.get(0)?;
        let rowid: Option<i64> = r.get(1)?;
        let parent: String = r.get(2)?;
        Ok(match rowid {
            Some(id) => format!("{table} rowid {id} -> {parent}"),
            None => format!("{table} -> {parent}"),
        })
    })?
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_contiguous() {
        for (i, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(m.version as usize, i + 1);
            assert!(!m.up.trim().is_empty());
            assert!(!m.down.trim().is_empty());
        }
    }

    #[test]
    fn up_down_in_memory() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        assert_eq!(migrate_up(&mut conn).unwrap(), vec![1, 2, 3, 4, 5]);
        assert_eq!(user_version(&conn).unwrap(), LATEST_VERSION);
        assert!(migrate_up(&mut conn).unwrap().is_empty());
        assert_eq!(migrate_to(&mut conn, 0).unwrap(), vec![5, 4, 3, 2, 1]);
        assert_eq!(user_version(&conn).unwrap(), 0);
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
    }
}
