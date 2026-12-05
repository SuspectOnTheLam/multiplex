//! SQLite helpers over bb's existing schema (hot paths H1/H2/H7).
//!
//! Target seam: `@bb/db` (`createConnection`, `packages/db/src/connection.ts`)
//! with the schema, migrations and transaction visibility unchanged. The
//! plan (mx-store lineage) is one writer connection on its own thread plus
//! a read-only reader pool, starting with `appendDaemonEventsInTransaction`,
//! timeline window selection and pruning; the long tail stays in drizzle.
//! Plugin databases keep better-sqlite3 (plugin API).
//!
//! JS API today:
//! - `dbSqliteVersion(): string`
//! - `class NativeDb`: `NativeDb.open(path, { readers? })`,
//!   `executeBatch(sql)`, `run(sql, params?) -> changes`,
//!   `queryJson(sql, params?) -> string` (JSON array of row objects, read
//!   from the reader pool), `readerCount`, `close()`
//!
//! Pragmas: only `busy_timeout` is set. Journal mode, cache size and mmap
//! stay whatever bb configured on the file.

use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

pub fn sqlite_version() -> &'static str {
    rusqlite::version()
}

pub struct DbPool {
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next: AtomicUsize,
}

fn to_sql_value(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Integer(i64::from(*b)),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Value::Integer(i),
            None => Value::Real(n.as_f64().unwrap_or(f64::NAN)),
        },
        serde_json::Value::String(s) => Value::Text(s.clone()),
        other => Value::Text(other.to_string()),
    }
}

fn to_json_value(value: ValueRef<'_>) -> serde_json::Value {
    match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => serde_json::Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        ValueRef::Text(t) => serde_json::Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => {
            serde_json::Value::Array(b.iter().map(|x| serde_json::Value::from(*x)).collect())
        }
    }
}

fn query_rows(
    conn: &Connection,
    sql: &str,
    params: &[serde_json::Value],
) -> rusqlite::Result<serde_json::Value> {
    let mut stmt = conn.prepare_cached(sql)?;
    let names: Vec<String> = stmt.column_names().map(str::to_string).collect();
    let mut rows = stmt.query(params_from_iter(params.iter().map(to_sql_value)))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut object = serde_json::Map::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            object.insert(name.clone(), to_json_value(row.get_ref(index)?));
        }
        out.push(serde_json::Value::Object(object));
    }
    Ok(serde_json::Value::Array(out))
}

impl DbPool {
    /// Opens `path` with one read-write connection and `readers` read-only
    /// ones. In-memory databases (`:memory:`) get no readers: reads use the
    /// writer.
    pub fn open(path: &str, readers: usize) -> rusqlite::Result<Self> {
        let writer = Connection::open(path)?;
        writer.busy_timeout(BUSY_TIMEOUT)?;
        let memory = path == ":memory:" || path.is_empty();
        let mut pool = Vec::new();
        if !memory {
            for _ in 0..readers {
                let reader = Connection::open_with_flags(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                        | OpenFlags::SQLITE_OPEN_NO_MUTEX
                        | OpenFlags::SQLITE_OPEN_URI,
                )?;
                reader.busy_timeout(BUSY_TIMEOUT)?;
                pool.push(Mutex::new(reader));
            }
        }
        Ok(DbPool {
            writer: Mutex::new(writer),
            readers: pool,
            next: AtomicUsize::new(0),
        })
    }

    pub fn reader_count(&self) -> usize {
        self.readers.len()
    }

    pub fn execute_batch(&self, sql: &str) -> rusqlite::Result<()> {
        self.writer.lock().expect("writer lock").execute_batch(sql)
    }

    pub fn run(&self, sql: &str, params: &[serde_json::Value]) -> rusqlite::Result<usize> {
        let conn = self.writer.lock().expect("writer lock");
        let mut stmt = conn.prepare_cached(sql)?;
        stmt.execute(params_from_iter(params.iter().map(to_sql_value)))
    }

    pub fn query(
        &self,
        sql: &str,
        params: &[serde_json::Value],
    ) -> rusqlite::Result<serde_json::Value> {
        if self.readers.is_empty() {
            return query_rows(&self.writer.lock().expect("writer lock"), sql, params);
        }
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        for offset in 0..self.readers.len() {
            if let Ok(conn) = self.readers[(start + offset) % self.readers.len()].try_lock() {
                return query_rows(&conn, sql, params);
            }
        }
        let conn = self.readers[start % self.readers.len()]
            .lock()
            .expect("reader lock");
        query_rows(&conn, sql, params)
    }
}

#[cfg(feature = "napi-bindings")]
mod bindings {
    use napi::bindgen_prelude::*;
    use napi_derive::napi;

    fn err(e: rusqlite::Error) -> Error {
        Error::from_reason(e.to_string())
    }

    #[napi]
    pub fn db_sqlite_version() -> String {
        super::sqlite_version().to_string()
    }

    #[napi(object)]
    pub struct NativeDbOptions {
        pub readers: Option<u32>,
    }

    #[napi]
    pub struct NativeDb {
        inner: Option<super::DbPool>,
    }

    impl NativeDb {
        fn pool(&self) -> Result<&super::DbPool> {
            self.inner
                .as_ref()
                .ok_or_else(|| Error::from_reason("NativeDb is closed"))
        }
    }

    #[napi]
    impl NativeDb {
        #[napi(factory)]
        pub fn open(path: String, options: Option<NativeDbOptions>) -> Result<Self> {
            let readers = options.and_then(|o| o.readers).unwrap_or(4) as usize;
            Ok(NativeDb {
                inner: Some(super::DbPool::open(&path, readers).map_err(err)?),
            })
        }

        #[napi(getter)]
        pub fn reader_count(&self) -> u32 {
            self.inner.as_ref().map_or(0, |p| p.reader_count() as u32)
        }

        #[napi]
        pub fn execute_batch(&self, sql: String) -> Result<()> {
            self.pool()?.execute_batch(&sql).map_err(err)
        }

        #[napi]
        pub fn run(&self, sql: String, params: Option<Vec<serde_json::Value>>) -> Result<u32> {
            self.pool()?
                .run(&sql, params.as_deref().unwrap_or_default())
                .map(|n| n as u32)
                .map_err(err)
        }

        #[napi]
        pub fn query_json(
            &self,
            sql: String,
            params: Option<Vec<serde_json::Value>>,
        ) -> Result<String> {
            let rows = self
                .pool()?
                .query(&sql, params.as_deref().unwrap_or_default())
                .map_err(err)?;
            Ok(rows.to_string())
        }

        #[napi]
        pub fn close(&mut self) {
            self.inner = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn writer_and_reader_pool_share_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let pool = DbPool::open(path.to_str().unwrap(), 2).unwrap();
        assert_eq!(pool.reader_count(), 2);
        pool.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, score REAL, data BLOB)")
            .unwrap();
        assert_eq!(
            pool.run(
                "INSERT INTO t (name, score, data) VALUES (?1, ?2, x'0102')",
                &[json!("a"), json!(1.5)]
            )
            .unwrap(),
            1
        );
        assert_eq!(
            pool.run(
                "INSERT INTO t (name, score) VALUES (?1, ?2)",
                &[json!("b"), json!(null)]
            )
            .unwrap(),
            1
        );
        for _ in 0..4 {
            let rows = pool
                .query(
                    "SELECT id, name, score, data FROM t WHERE id >= ?1 ORDER BY id",
                    &[json!(1)],
                )
                .unwrap();
            assert_eq!(
                rows,
                json!([
                    {"id": 1, "name": "a", "score": 1.5, "data": [1, 2]},
                    {"id": 2, "name": "b", "score": null, "data": null}
                ])
            );
        }
        assert!(pool.query("SELECT nope FROM t", &[]).is_err());
        assert!(!sqlite_version().is_empty());
    }

    #[test]
    fn memory_database_reads_through_writer() {
        let pool = DbPool::open(":memory:", 4).unwrap();
        assert_eq!(pool.reader_count(), 0);
        pool.execute_batch("CREATE TABLE t (v INTEGER); INSERT INTO t VALUES (7)")
            .unwrap();
        assert_eq!(
            pool.query("SELECT v FROM t", &[]).unwrap(),
            json!([{"v": 7}])
        );
    }
}
