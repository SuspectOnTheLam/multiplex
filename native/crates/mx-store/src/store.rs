//! The [`Store`]: one writer connection on a dedicated thread (fed closures
//! over a channel) plus a small pool of read-only connections.
//!
//! - Sync API: [`Store::write`] and [`Store::read`] block the calling thread.
//!   Do not call them from inside a tokio task; use the async forms.
//! - Async API: [`Store::write_async`] awaits a oneshot reply from the writer
//!   thread (no runtime thread is blocked); [`Store::read_async`] runs on
//!   tokio's blocking pool (`spawn_blocking`), so it needs a tokio runtime.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::Duration;

use mx_proto::Settings;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::error::{Result, StoreError};
use crate::migrations;
use crate::settings::default_settings;
use crate::tx::{Reader, WriteTx};

/// `busy_timeout` of every connection.
pub const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);
/// `journal_size_limit` (64 MiB).
pub const JOURNAL_SIZE_LIMIT: i64 = 67_108_864;
/// Oldest SQLite the store accepts (RETURNING, UPSERT, json functions).
pub const MIN_SQLITE_VERSION: i32 = 3_035_000;

/// How to open a [`Store`].
#[derive(Debug, Clone)]
pub struct StoreOptions {
    /// Read-only connections in the pool (at least 1).
    pub readers: usize,
    /// Values for settings keys that were never written.
    pub default_settings: Settings,
}

impl Default for StoreOptions {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_owned());
        StoreOptions {
            readers: 4,
            default_settings: default_settings(&home),
        }
    }
}

type Job = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

struct Pool {
    conns: Mutex<Vec<Connection>>,
    available: Condvar,
}

impl Pool {
    fn checkout(&self) -> PooledConn<'_> {
        let mut conns = self.conns.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(conn) = conns.pop() {
                return PooledConn {
                    pool: self,
                    conn: Some(conn),
                };
            }
            conns = self
                .available
                .wait(conns)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct PooledConn<'p> {
    pool: &'p Pool,
    conn: Option<Connection>,
}

impl Drop for PooledConn<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.pool
                .conns
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(conn);
            self.pool.available.notify_one();
        }
    }
}

struct Inner {
    path: PathBuf,
    jobs: Mutex<Option<mpsc::Sender<Job>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
    writer_id: ThreadId,
    readers: Pool,
    defaults: Arc<Settings>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Closing the channel ends the writer loop; then wait for it so the
        // connection (and its WAL) is closed cleanly.
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

/// The daemon's database. Cheap to clone; all clones share one writer.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.inner.path)
            .finish()
    }
}

/// Applies the connection settings of §2.7.
fn configure(conn: &Connection, read_only: bool) -> Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "journal_size_limit", JOURNAL_SIZE_LIMIT)?;
    if read_only {
        conn.pragma_update(None, "query_only", true)?;
    }
    Ok(())
}

fn check_sqlite_version() -> Result<()> {
    if rusqlite::version_number() < MIN_SQLITE_VERSION {
        return Err(StoreError::SqliteTooOld {
            found: rusqlite::version().to_owned(),
            required: "3.35.0".to_owned(),
        });
    }
    Ok(())
}

/// Opens the writer connection: WAL, pragmas, newer-DB check, migrations.
pub(crate) fn open_writer(path: &Path) -> Result<Connection> {
    check_sqlite_version()?;
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // Refuse before touching anything else.
    migrations::check_not_newer(&conn)?;
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::InvalidState(format!(
            "could not enable WAL (journal_mode = {mode})"
        )));
    }
    configure(&conn, false)?;
    migrations::migrate_up(&mut conn)?;
    Ok(conn)
}

fn open_reader(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    configure(&conn, true)?;
    Ok(conn)
}

fn panic_message(p: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

fn run_write<T, F>(conn: &mut Connection, defaults: &Settings, f: F) -> Result<T>
where
    F: FnOnce(&mut WriteTx<'_>) -> Result<T>,
{
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut w = WriteTx::new(tx, defaults);
    match catch_unwind(AssertUnwindSafe(|| f(&mut w))) {
        Ok(Ok(v)) => {
            w.commit()?;
            Ok(v)
        }
        // Dropping `w` rolls the transaction back.
        Ok(Err(e)) => Err(e),
        Err(p) => Err(StoreError::Panicked(panic_message(p))),
    }
}

impl Store {
    /// Opens (creating if needed) the database at `path` with default options.
    pub fn open(path: impl AsRef<Path>) -> Result<Store> {
        Self::open_with(path, StoreOptions::default())
    }

    /// Opens the database: refuses a newer schema ([`StoreError::DbTooNew`]),
    /// enables WAL, applies pending migrations, starts the writer thread and
    /// opens the reader pool.
    pub fn open_with(path: impl AsRef<Path>, options: StoreOptions) -> Result<Store> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir)?;
        }
        let writer_conn = open_writer(&path)?;
        let readers = (0..options.readers.max(1))
            .map(|_| open_reader(&path))
            .collect::<Result<Vec<_>>>()?;
        let (tx, rx) = mpsc::channel::<Job>();
        let handle = thread::Builder::new()
            .name("mx-store-writer".to_owned())
            .spawn(move || {
                let mut conn = writer_conn;
                for job in rx {
                    job(&mut conn);
                }
                // Checkpoint the WAL on a clean shutdown; failures are harmless.
                let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
            })?;
        let writer_id = handle.thread().id();
        Ok(Store {
            inner: Arc::new(Inner {
                path,
                jobs: Mutex::new(Some(tx)),
                writer: Mutex::new(Some(handle)),
                writer_id,
                readers: Pool {
                    conns: Mutex::new(readers),
                    available: Condvar::new(),
                },
                defaults: Arc::new(options.default_settings),
            }),
        })
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// The defaults used for unset settings keys.
    pub fn default_settings(&self) -> &Settings {
        &self.inner.defaults
    }

    fn submit(&self, job: Job) -> Result<()> {
        if thread::current().id() == self.inner.writer_id {
            return Err(StoreError::NestedWrite);
        }
        let sender = self
            .inner
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or(StoreError::WriterGone)?;
        sender.send(job).map_err(|_| StoreError::WriterGone)
    }

    /// Runs `f` in one write transaction on the writer thread and waits for
    /// it. Commits when `f` returns `Ok`, rolls back otherwise (also when it
    /// panics).
    pub fn write<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut WriteTx<'_>) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let (reply, rx) = mpsc::sync_channel(1);
        let defaults = Arc::clone(&self.inner.defaults);
        self.submit(Box::new(move |conn| {
            let _ = reply.send(run_write(conn, &defaults, f));
        }))?;
        rx.recv().map_err(|_| StoreError::WriterGone)?
    }

    /// Async form of [`Store::write`]: awaits the writer thread's reply
    /// without blocking the runtime.
    pub async fn write_async<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut WriteTx<'_>) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let (reply, rx) = tokio::sync::oneshot::channel();
        let defaults = Arc::clone(&self.inner.defaults);
        self.submit(Box::new(move |conn| {
            let _ = reply.send(run_write(conn, &defaults, f));
        }))?;
        rx.await.map_err(|_| StoreError::WriterGone)?
    }

    /// Runs `f` on a pooled read-only connection inside one read transaction
    /// (a consistent snapshot). Blocks while every reader is busy.
    pub fn read<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Reader<'_>) -> Result<T>,
    {
        let mut pooled = self.inner.readers.checkout();
        let conn = pooled.conn.as_mut().expect("checked-out connection");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let out = {
            let reader = Reader {
                conn: &tx,
                defaults: &self.inner.defaults,
            };
            f(&reader)
        };
        // Read-only: ending the transaction either way is fine.
        tx.rollback()?;
        out
    }

    /// Async form of [`Store::read`], run on tokio's blocking pool.
    pub async fn read_async<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Reader<'_>) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.read(f))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }
}
