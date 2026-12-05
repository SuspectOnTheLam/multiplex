//! One PTY: the process, its threads, flow control and the mirror.
//!
//! Threads per PTY (plain std threads, so no async runtime is required):
//!
//! - **reader**: pulls bytes from the master into `Flow::pending`. It stops
//!   pulling while flow control says so, which back-pressures the program
//!   through the kernel's tty buffer.
//! - **pump**: every `batch_interval` (or sooner when a lot is pending) turns
//!   `pending` into one chunk: mirror update, log write, broadcast with the
//!   next `seq`. It also decides when the PTY is finished and emits `Exit`.
//! - **waiter**: `waitpid` on the shell, recording its exit status.
//! - **writer**: writes queued input to the master, so a program that does
//!   not read its input never blocks a caller.
//!
//! Locks: `flow` guards the byte pipeline, `out` guards the mirror and
//! everything that must change together with `seq` (events are sent while
//! holding it). The only nesting is `out` → `flow`.
//!
//! Flow control only applies while someone watches: with no broadcast
//! receiver left, outstanding bytes are forgotten and the reader resumes.
//! A receiver's drop wakes nobody, so a paused reader re-checks every
//! [`PAUSE_POLL`].

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use portable_pty::{CommandBuilder, MasterPty, PtySize};
use tokio::sync::{broadcast, watch};

use crate::error::{PtyError, Result};
use crate::mirror::{MAX_COLS, MAX_ROWS, Mirror, sanitize_title};
use crate::observer::ObserverSlot;
use crate::sys;
use crate::types::{Attachment, MAX_SNAPSHOT_HISTORY, PtyConfig, PtyEvent, PtyInfo, SpawnOptions};

/// Pending output is flushed immediately once it reaches this size.
pub(crate) const FLUSH_BYTES: usize = 128 * 1024;
/// The reader stops pulling when this much output waits for the pump.
pub(crate) const MAX_PENDING: usize = 1024 * 1024;
/// After the shell exits, wait this long without output before hanging up
/// processes that still hold the terminal (background jobs).
const DRAIN_QUIET: Duration = Duration::from_millis(200);
/// After that hangup, report the exit at the latest this much later.
const DRAIN_MAX: Duration = Duration::from_secs(2);
/// Environment variables with this prefix are never passed on (§2.8).
const INTERNAL_ENV_PREFIX: &str = "MULTIPLEX_INTERNAL_";
const DEFAULT_TERM: &str = "xterm-256color";
const DEFAULT_LANG: &str = "en_US.UTF-8";
const MAX_DEFAULT_TITLE_CHARS: usize = 60;
/// While paused, how often to check whether the last viewer went away.
const PAUSE_POLL: Duration = Duration::from_millis(250);

pub(crate) static SPAWN_LOCK: Mutex<()> = Mutex::new(());
const OPENPTY_ATTEMPTS: u32 = 5;

/// `openpty` with a few retries: it fails transiently under load.
fn open_pty(cols: u16, rows: u16) -> Result<portable_pty::PtyPair> {
    let size = PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    };
    let mut attempt = 1;
    loop {
        match portable_pty::native_pty_system().openpty(size) {
            Ok(pair) => return Ok(pair),
            Err(e) if attempt >= OPENPTY_ATTEMPTS => {
                return Err(PtyError::Spawn(format!("openpty: {e:#}")));
            }
            Err(e) => {
                log::debug!("openpty attempt {attempt} failed: {e:#}");
                std::thread::sleep(Duration::from_millis(5 * u64::from(attempt)));
                attempt += 1;
            }
        }
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn validate_size(cols: u16, rows: u16) -> Result<()> {
    if cols == 0 || rows == 0 || cols > MAX_COLS || rows > MAX_ROWS {
        return Err(PtyError::InvalidSize { cols, rows });
    }
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The byte pipeline between the reader and the pump.
#[derive(Debug)]
struct Flow {
    pending: Vec<u8>,
    pending_since: Option<Instant>,
    /// Bytes taken by the pump and not emitted yet.
    in_flight: u64,
    /// Bytes delivered to subscribers and not acked yet. Forgotten when the
    /// last subscriber goes away.
    unacked: u64,
    /// The reader hit EOF (every holder of the terminal closed it).
    eof: bool,
    /// Exit status of the shell, once reaped.
    exit: Option<i32>,
    /// Last moment we saw output (or were paused) after exit; drives the
    /// drain timers.
    drain_ref: Instant,
    hangup_at: Option<Instant>,
    /// A close was requested: flow control is off, leftovers get SIGKILL.
    closing: bool,
    /// `Exit` was emitted. Output read afterwards is discarded.
    finished: bool,
}

/// Appends output to a log file; disables itself on the first error.
struct LogSink {
    path: PathBuf,
    file: BufWriter<File>,
}

impl LogSink {
    /// Creates the log without following symlinks below `root` (the
    /// worktree); see [`crate::logfile`].
    fn open(path: &Path, root: &Path) -> Result<Self> {
        let file = crate::logfile::create_log_file(path, root)?;
        Ok(LogSink {
            path: path.to_path_buf(),
            file: BufWriter::new(file),
        })
    }

    fn write(&mut self, bytes: &[u8]) -> bool {
        match self.file.write_all(bytes).and_then(|()| self.file.flush()) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("pty log {}: {e}; logging stopped", self.path.display());
                false
            }
        }
    }
}

/// Mirror, broadcast and everything that must change together with `seq`.
struct Output {
    mirror: Mirror,
    seq: u64,
    log: Option<LogSink>,
    exit_code: Option<i32>,
    ended_at: Option<i64>,
    title: String,
}

/// Owner of the map a PTY removes itself from once a requested close ends.
pub(crate) type Registry = Mutex<std::collections::HashMap<String, Arc<PtyInner>>>;

pub(crate) struct PtyInner {
    pub(crate) id: String,
    pub(crate) workspace_id: String,
    command: Option<String>,
    cwd: PathBuf,
    pid: libc::pid_t,
    created_at: i64,
    explicit_title: Option<String>,
    default_title: String,
    max_unacked: u64,
    batch_interval: Duration,
    snapshot_history: usize,
    flow: Mutex<Flow>,
    flow_cv: Condvar,
    out: Mutex<Output>,
    /// Events go out while holding `out`, so `seq` order is send order.
    /// Outside the lock it only answers "is anyone watching?".
    tx: broadcast::Sender<PtyEvent>,
    input: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    exit_tx: watch::Sender<Option<i32>>,
    close_started: AtomicBool,
    registry: Weak<Registry>,
    observer: ObserverSlot,
}

impl std::fmt::Debug for PtyInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyInner")
            .field("id", &self.id)
            .field("workspace_id", &self.workspace_id)
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

fn default_title(command: Option<&str>, shell: &Path) -> String {
    if let Some(cmd) = command {
        let first = cmd.lines().map(str::trim).find(|l| !l.is_empty());
        if let Some(line) = first {
            let mut title: String = line.chars().take(MAX_DEFAULT_TITLE_CHARS).collect();
            if line.chars().count() > MAX_DEFAULT_TITLE_CHARS {
                title.push('…');
            }
            return sanitize_title(&title);
        }
    }
    shell
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "shell".to_string())
}

fn build_command(config: &PtyConfig, opts: &SpawnOptions, shell: &Path) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(shell);
    if config.login_shell {
        cmd.arg("-l");
    }
    if let Some(command) = &opts.command {
        cmd.arg("-c");
        cmd.arg(command);
    }
    if opts.inherit_env {
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with(INTERNAL_ENV_PREFIX) {
                cmd.env_remove(&key);
            }
        }
    } else {
        cmd.env_clear();
    }
    for (key, value) in &opts.env {
        cmd.env(key, value);
    }
    if cmd.get_env("TERM").is_none() {
        cmd.env("TERM", DEFAULT_TERM);
    }
    if ["LANG", "LC_ALL", "LC_CTYPE"]
        .iter()
        .all(|k| cmd.get_env(k).is_none())
    {
        cmd.env("LANG", DEFAULT_LANG);
    }
    cmd.cwd(&opts.cwd);
    cmd
}

fn spawn_thread<F>(name: String, f: F) -> Result<()>
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name(name)
        .spawn(f)
        .map(|_| ())
        .map_err(PtyError::Io)
}

impl PtyInner {
    /// Opens a PTY, starts the process and the threads.
    pub(crate) fn spawn(
        config: &PtyConfig,
        opts: SpawnOptions,
        registry: Weak<Registry>,
        observer: ObserverSlot,
    ) -> Result<Arc<PtyInner>> {
        validate_size(opts.cols, opts.rows)?;
        if !opts.cwd.is_dir() {
            return Err(PtyError::InvalidCwd(opts.cwd.clone()));
        }
        let log = match &opts.log_path {
            Some(path) => Some(LogSink::open(path, &opts.cwd)?),
            None => None,
        };
        let shell = opts.shell.clone().unwrap_or_else(|| config.shell.clone());

        let (pair, child) = {
            // macOS `openpty` is not safe to call from several threads at
            // once (it fails with odd errors under contention), and the
            // fds it returns only become close-on-exec a moment later, so
            // a concurrent spawn could inherit them. Serialize both.
            let _guard = lock(&SPAWN_LOCK);
            let pair = open_pty(opts.cols, opts.rows)?;
            let child = pair
                .slave
                .spawn_command(build_command(config, &opts, &shell))
                .map_err(|e| PtyError::Spawn(format!("{}: {e:#}", shell.display())))?;
            (pair, child)
        };
        // Our copy of the slave must go, or the reader never sees EOF.
        drop(pair.slave);
        let pid = child
            .process_id()
            .and_then(|p| libc::pid_t::try_from(p).ok())
            .ok_or_else(|| PtyError::Spawn("child has no pid".into()))?;
        // We reap the child ourselves (waitpid) to get signal numbers;
        // dropping a std Child neither waits nor kills.
        drop(child);

        let abort = |e: PtyError| -> PtyError {
            sys::kill_group(pid, libc::SIGKILL);
            sys::wait_exit_code(pid);
            e
        };
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| abort(PtyError::Spawn(format!("clone reader: {e:#}"))))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| abort(PtyError::Spawn(format!("take writer: {e:#}"))))?;

        let explicit_title = opts
            .title
            .as_deref()
            .map(sanitize_title)
            .filter(|t| !t.is_empty());
        let default_title = default_title(opts.command.as_deref(), &shell);
        let title = explicit_title
            .clone()
            .unwrap_or_else(|| default_title.clone());
        let (tx, _) = broadcast::channel(config.event_capacity.max(16));
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
        let (exit_tx, _) = watch::channel(None);

        let inner = Arc::new(PtyInner {
            id: uuid::Uuid::now_v7().to_string(),
            workspace_id: opts.workspace_id,
            command: opts.command,
            cwd: opts.cwd,
            pid,
            created_at: now_ms(),
            explicit_title,
            default_title,
            max_unacked: config.max_unacked.max(1),
            batch_interval: config.batch_interval,
            snapshot_history: opts
                .scrollback_lines
                .map(|l| l.min(MAX_SNAPSHOT_HISTORY))
                .unwrap_or(config.snapshot_scrollback_lines),
            flow: Mutex::new(Flow {
                pending: Vec::new(),
                pending_since: None,
                in_flight: 0,
                unacked: 0,
                eof: false,
                exit: None,
                drain_ref: Instant::now(),
                hangup_at: None,
                closing: false,
                finished: false,
            }),
            flow_cv: Condvar::new(),
            out: Mutex::new(Output {
                mirror: Mirror::new(
                    opts.cols,
                    opts.rows,
                    opts.scrollback_lines.unwrap_or(config.scrollback_lines),
                ),
                seq: 0,
                log,
                exit_code: None,
                ended_at: None,
                title,
            }),
            tx,
            input: Mutex::new(Some(input_tx)),
            master: Mutex::new(Some(pair.master)),
            exit_tx,
            close_started: AtomicBool::new(false),
            registry,
            observer,
        });

        let short: String = inner.id.chars().rev().take(6).collect();
        let read_buffer = config.read_buffer_bytes.max(1024);
        let started = (|| {
            let me = Arc::clone(&inner);
            spawn_thread(format!("mx-pty-wait-{short}"), move || me.waiter_loop())?;
            let me = Arc::clone(&inner);
            spawn_thread(format!("mx-pty-read-{short}"), move || {
                me.reader_loop(reader, read_buffer)
            })?;
            let me = Arc::clone(&inner);
            spawn_thread(format!("mx-pty-pump-{short}"), move || me.pump_loop())?;
            spawn_thread(format!("mx-pty-write-{short}"), move || {
                writer_loop(input_rx, writer)
            })
        })();
        if let Err(e) = started {
            // Whatever threads did start wind down once the process is gone.
            sys::kill_group(pid, libc::SIGKILL);
            return Err(e);
        }
        Ok(inner)
    }

    fn watched(&self) -> bool {
        self.tx.receiver_count() > 0
    }

    /// Bytes nobody can ack any more do not count: once the last receiver
    /// is gone, forget them.
    fn forget_if_unwatched(&self, f: &mut Flow) {
        if f.unacked > 0 && !self.watched() {
            f.unacked = 0;
        }
    }

    /// Whether the reader must stop pulling from the master. Pending bytes
    /// count toward the limit: they are about to become unacked. Without a
    /// receiver only the pump's own backlog can pause the reader.
    fn paused(&self, f: &Flow) -> bool {
        if f.finished {
            return false;
        }
        let pending = f.pending.len() as u64;
        if pending >= MAX_PENDING as u64 {
            return true;
        }
        if f.closing || !self.watched() {
            return false;
        }
        let outstanding = f
            .unacked
            .saturating_add(f.in_flight)
            .saturating_add(pending);
        outstanding >= self.max_unacked
    }

    // ----------------------------------------------------------------------
    // Threads

    fn waiter_loop(self: Arc<Self>) {
        let code = sys::wait_exit_code(self.pid);
        let mut f = lock(&self.flow);
        f.exit = Some(code);
        f.drain_ref = Instant::now();
        self.flow_cv.notify_all();
    }

    fn reader_loop(self: Arc<Self>, mut reader: Box<dyn Read + Send>, buf_size: usize) {
        let mut buf = vec![0u8; buf_size];
        loop {
            {
                let mut f = lock(&self.flow);
                loop {
                    self.forget_if_unwatched(&mut f);
                    if !self.paused(&f) {
                        break;
                    }
                    // Acks notify; a departing receiver does not, hence
                    // the timeout.
                    f = self.wait_for(f, PAUSE_POLL);
                }
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut f = lock(&self.flow);
                    if f.finished {
                        continue;
                    }
                    let now = Instant::now();
                    f.pending.extend_from_slice(&buf[..n]);
                    f.pending_since.get_or_insert(now);
                    f.drain_ref = now;
                    self.flow_cv.notify_all();
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let mut f = lock(&self.flow);
        f.eof = true;
        self.flow_cv.notify_all();
    }

    fn pump_loop(self: Arc<Self>) {
        loop {
            match self.next_step() {
                Step::Emit(chunk) => self.emit(chunk),
                Step::Hangup => self.signal(libc::SIGHUP),
                Step::Finish(code) => {
                    self.finish(code);
                    return;
                }
            }
        }
    }

    fn next_step(&self) -> Step {
        let mut f = lock(&self.flow);
        loop {
            self.forget_if_unwatched(&mut f);
            let now = Instant::now();
            if let Some(since) = f.pending_since {
                let due = since + self.batch_interval;
                if now >= due
                    || f.pending.len() >= FLUSH_BYTES
                    || f.eof
                    || f.exit.is_some()
                    || f.closing
                    || self.paused(&f)
                {
                    f.pending_since = None;
                    let chunk = std::mem::take(&mut f.pending);
                    f.in_flight = chunk.len() as u64;
                    // The reader may be waiting for `pending` to shrink.
                    self.flow_cv.notify_all();
                    return Step::Emit(chunk);
                }
                f = self.wait_for(f, due - now);
                continue;
            }
            if let Some(code) = f.exit {
                if f.eof {
                    return Step::Finish(code);
                }
                if self.paused(&f) {
                    // Output is still coming; the client decides the pace
                    // (or leaves, which the poll notices).
                    f.drain_ref = now;
                    f = self.wait_for(f, PAUSE_POLL);
                    continue;
                }
                match f.hangup_at {
                    None => {
                        let quiet = now.saturating_duration_since(f.drain_ref);
                        if quiet >= DRAIN_QUIET {
                            f.hangup_at = Some(now);
                            return Step::Hangup;
                        }
                        f = self.wait_for(f, DRAIN_QUIET - quiet);
                    }
                    Some(at) => {
                        let waited = now.saturating_duration_since(at);
                        if waited >= DRAIN_MAX {
                            return Step::Finish(code);
                        }
                        f = self.wait_for(f, DRAIN_MAX - waited);
                    }
                }
                continue;
            }
            f = self.flow_cv.wait(f).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn wait_for<'a>(&self, f: MutexGuard<'a, Flow>, dur: Duration) -> MutexGuard<'a, Flow> {
        self.flow_cv
            .wait_timeout(f, dur)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    fn effective_title(&self, osc: Option<&str>) -> String {
        self.explicit_title
            .clone()
            .or_else(|| osc.map(str::to_string))
            .unwrap_or_else(|| self.default_title.clone())
    }

    fn emit(&self, chunk: Vec<u8>) {
        if chunk.is_empty() {
            return;
        }
        let observer = self.observer.get();
        let observed = observer.as_ref().map(|_| chunk.clone());
        let mut new_title = None;
        let mut o = lock(&self.out);
        o.mirror.process(&chunk);
        if let Some(log) = o.log.as_mut()
            && !log.write(&chunk)
        {
            o.log = None;
        }
        o.seq += 1;
        let seq = o.seq;
        // Count the bytes before sending: a fast subscriber may ack them
        // before `send` returns. Bytes nobody receives cannot be acked, so
        // they do not count.
        {
            let mut f = lock(&self.flow);
            f.in_flight = 0;
            if self.watched() {
                f.unacked = f.unacked.saturating_add(chunk.len() as u64);
            } else {
                f.unacked = 0;
            }
            self.flow_cv.notify_all();
        }
        let _ = self.tx.send(PtyEvent::Data {
            seq,
            bytes: chunk.into(),
        });
        if let Some(change) = o.mirror.take_title_change() {
            let title = self.effective_title(change.as_deref());
            if title != o.title {
                o.title = title.clone();
                new_title = Some(title.clone());
                let _ = self.tx.send(PtyEvent::Title { title });
            }
        }
        drop(o);
        if let Some(observer) = observer {
            if let Some(bytes) = observed {
                observer.output(&self.id, &bytes);
            }
            if let Some(title) = new_title {
                observer.title(&self.id, &title);
            }
        }
    }

    fn finish(&self, code: i32) {
        let leftovers = {
            let f = lock(&self.flow);
            f.closing && !f.eof
        };
        if leftovers {
            // Someone ignored SIGHUP and still holds the terminal.
            self.signal(libc::SIGKILL);
        }
        {
            let mut o = lock(&self.out);
            if let Some(mut log) = o.log.take() {
                let _ = log.file.flush();
            }
            o.exit_code = Some(code);
            o.ended_at = Some(now_ms());
            let _ = self.tx.send(PtyEvent::Exit { code });
        }
        {
            let mut f = lock(&self.flow);
            f.finished = true;
            f.pending.clear();
            self.flow_cv.notify_all();
        }
        // Ends the writer thread and closes our master fds.
        lock(&self.input).take();
        lock(&self.master).take();
        if let Some(observer) = self.observer.get() {
            observer.exited(&self.id, &self.workspace_id, code);
        }
        if self.close_started.load(Ordering::SeqCst) {
            self.unregister();
        }
        self.exit_tx.send_replace(Some(code));
    }

    fn unregister(&self) {
        let removed = match self.registry.upgrade() {
            Some(registry) => {
                let mut map = lock(&registry);
                if map.get(&self.id).is_some_and(|p| std::ptr::eq(&**p, self)) {
                    map.remove(&self.id);
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        if removed && let Some(observer) = self.observer.get() {
            observer.removed(&self.id, &self.workspace_id);
        }
    }

    // ----------------------------------------------------------------------
    // Signals and close

    /// Signals the shell's process group and the terminal's foreground
    /// process group. No-op once the exit was reported (the pid may be
    /// reused by then).
    fn signal(&self, sig: libc::c_int) {
        if lock(&self.flow).finished {
            return;
        }
        let foreground = lock(&self.master)
            .as_ref()
            .and_then(|m| m.process_group_leader());
        if !sys::kill_group(self.pid, sig) && lock(&self.flow).exit.is_none() {
            sys::kill_pid(self.pid, sig);
        }
        if let Some(fg) = foreground
            && fg != self.pid
        {
            sys::kill_group(fg, sig);
        }
    }

    /// Starts a graceful close: SIGHUP + SIGTERM now, SIGKILL after `grace`.
    /// The PTY leaves the registry when its exit is reported. Idempotent.
    pub(crate) fn begin_close(self: &Arc<Self>, grace: Duration) {
        if self.close_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let finished = {
            let mut f = lock(&self.flow);
            f.closing = true;
            self.flow_cv.notify_all();
            f.finished
        };
        if finished {
            self.unregister();
            return;
        }
        self.terminate_inner(grace);
    }

    /// Ends the processes like a close (SIGHUP + SIGTERM, SIGKILL after
    /// `grace`) but keeps the PTY listed with its output until closed.
    pub(crate) fn terminate(self: &Arc<Self>, grace: Duration) {
        let finished = {
            let mut f = lock(&self.flow);
            f.closing = true;
            self.flow_cv.notify_all();
            f.finished
        };
        if !finished {
            self.terminate_inner(grace);
        }
    }

    fn terminate_inner(self: &Arc<Self>, grace: Duration) {
        self.signal(libc::SIGHUP);
        self.signal(libc::SIGTERM);
        // A stopped job (^Z) only sees SIGTERM once continued.
        self.signal(libc::SIGCONT);
        let me = Arc::clone(self);
        let escalate = move || {
            let deadline = Instant::now() + grace;
            let mut f = lock(&me.flow);
            while f.exit.is_none() && !f.finished {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                f = me.wait_for(f, deadline - now);
            }
            let exited = f.exit.is_some();
            drop(f);
            if !exited {
                me.signal(libc::SIGKILL);
            }
        };
        if std::thread::Builder::new()
            .name("mx-pty-close".into())
            .spawn(escalate)
            .is_err()
        {
            self.signal(libc::SIGKILL);
        }
    }

    /// SIGKILL to everything on the terminal, now.
    pub(crate) fn kill_now(&self) {
        {
            let mut f = lock(&self.flow);
            f.closing = true;
            self.flow_cv.notify_all();
        }
        self.signal(libc::SIGKILL);
    }

    // ----------------------------------------------------------------------
    // Operations

    pub(crate) fn exit_watch(&self) -> watch::Receiver<Option<i32>> {
        self.exit_tx.subscribe()
    }

    pub(crate) fn exit_code(&self) -> Option<i32> {
        *self.exit_tx.borrow()
    }

    pub(crate) fn write(&self, data: Vec<u8>) -> Result<()> {
        let input = lock(&self.input);
        match input.as_ref() {
            Some(tx) if !data.is_empty() => tx
                .send(data)
                .map_err(|_| PtyError::NotRunning(self.id.clone())),
            Some(_) => Ok(()),
            None => Err(PtyError::NotRunning(self.id.clone())),
        }
    }

    pub(crate) fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        validate_size(cols, rows)?;
        // Mirror first, so output produced after SIGWINCH lands in a mirror
        // of the right size.
        lock(&self.out).mirror.resize(cols, rows);
        if let Some(master) = lock(&self.master).as_ref() {
            master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| PtyError::Io(std::io::Error::other(format!("{e:#}"))))?;
        }
        Ok(())
    }

    pub(crate) fn ack(&self, bytes: u64) {
        let mut f = lock(&self.flow);
        f.unacked = f.unacked.saturating_sub(bytes);
        self.flow_cv.notify_all();
    }

    pub(crate) fn reset_unacked(&self) {
        let mut f = lock(&self.flow);
        f.unacked = 0;
        self.flow_cv.notify_all();
    }

    pub(crate) fn attach(&self) -> Attachment {
        let mut o = lock(&self.out);
        let snapshot = o.mirror.snapshot(self.snapshot_history);
        let events = self.tx.subscribe();
        let (cols, rows) = o.mirror.size();
        let attachment = Attachment {
            pty_id: self.id.clone(),
            snapshot,
            seq: o.seq,
            cols,
            rows,
            title: o.title.clone(),
            exit_code: o.exit_code,
            events,
        };
        // A (re)attaching client starts from the snapshot: whatever earlier
        // viewers left unacked will never be acked.
        self.reset_unacked();
        drop(o);
        attachment
    }

    pub(crate) fn subscribe(&self) -> (u64, broadcast::Receiver<PtyEvent>) {
        let o = lock(&self.out);
        (o.seq, self.tx.subscribe())
    }

    pub(crate) fn snapshot(&self) -> Vec<u8> {
        lock(&self.out).mirror.snapshot(self.snapshot_history)
    }

    pub(crate) fn screen_text(&self) -> String {
        lock(&self.out).mirror.screen_text()
    }

    pub(crate) fn tail_text(&self, lines: usize) -> String {
        lock(&self.out).mirror.tail_text(lines)
    }

    /// Logical lines held (scrollback + screen), and the last `lines` of
    /// them as plain text.
    pub(crate) fn output_text(&self, lines: usize) -> (String, usize) {
        let mut o = lock(&self.out);
        let total = o.mirror.line_count();
        (o.mirror.tail_text(lines), total)
    }

    /// Forgets the mirror's scrollback (the screen stays).
    pub(crate) fn clear_scrollback(&self) {
        lock(&self.out).mirror.clear_scrollback();
    }

    /// The terminal's foreground process group (`tcgetpgrp`), while running.
    pub(crate) fn foreground_pgrp(&self) -> Option<i32> {
        if lock(&self.flow).finished {
            return None;
        }
        lock(&self.master)
            .as_ref()
            .and_then(|m| m.process_group_leader())
    }

    pub(crate) fn info(&self) -> PtyInfo {
        let (title, cols, rows, seq, exit_code, ended_at) = {
            let o = lock(&self.out);
            let (cols, rows) = o.mirror.size();
            (o.title.clone(), cols, rows, o.seq, o.exit_code, o.ended_at)
        };
        let (unacked, paused) = {
            let mut f = lock(&self.flow);
            self.forget_if_unwatched(&mut f);
            (f.unacked, self.paused(&f))
        };
        PtyInfo {
            pty_id: self.id.clone(),
            workspace_id: self.workspace_id.clone(),
            title,
            running: exit_code.is_none(),
            exit_code,
            pid: self.pid,
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            cols,
            rows,
            created_at: self.created_at,
            ended_at,
            seq,
            unacked,
            paused,
        }
    }
}

enum Step {
    Emit(Vec<u8>),
    Hangup,
    Finish(i32),
}

fn writer_loop(rx: mpsc::Receiver<Vec<u8>>, mut writer: Box<dyn Write + Send>) {
    for data in rx {
        if writer
            .write_all(&data)
            .and_then(|()| writer.flush())
            .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_titles() {
        let zsh = Path::new("/bin/zsh");
        assert_eq!(default_title(None, zsh), "zsh");
        assert_eq!(default_title(Some("npm run dev"), zsh), "npm run dev");
        assert_eq!(default_title(Some("\n  \n  make\nmore"), zsh), "make");
        assert_eq!(default_title(Some("   "), zsh), "zsh");
        let long = "x".repeat(100);
        let t = default_title(Some(&long), zsh);
        assert_eq!(t.chars().count(), MAX_DEFAULT_TITLE_CHARS + 1);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn sizes() {
        assert!(validate_size(80, 24).is_ok());
        assert!(validate_size(MAX_COLS, MAX_ROWS).is_ok());
        assert!(validate_size(0, 24).is_err());
        assert!(validate_size(80, 0).is_err());
        assert!(validate_size(MAX_COLS + 1, 24).is_err());
        assert!(validate_size(80, MAX_ROWS + 1).is_err());
    }

    #[test]
    fn exit_status_decoding() {
        // Exit code 3: status word 0x0300.
        assert_eq!(sys::decode_status(3 << 8), 3);
        // Killed by SIGKILL (9): status word 9.
        assert_eq!(sys::decode_status(9), 137);
        assert_eq!(sys::decode_status(0), 0);
    }
}
