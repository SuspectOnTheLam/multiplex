//! Supervision of the `mx-agent` sidecar (§3): spawn, bootstrap/ready,
//! JSON-RPC in both directions over stdio, restart budget (3 per 60 s with
//! exponential backoff), then `AGENT_UNAVAILABLE`.
//!
//! Incoming notifications and requests are handed to the daemon as
//! [`SidecarEvent`]s on one channel, in the order the sidecar wrote them.
//! The daemon answers requests with [`Sidecar::respond`].

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use mx_proto::local::SidecarHealth;
use mx_proto::rpc::{CancelRequestParams, FrameDecoder};
use mx_proto::sidecar::{LogLevel, SidecarBoot, SidecarReady};
use mx_proto::{ErrorObject, ErrorReason, Id, Message};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{OnceCell, mpsc, oneshot};

use crate::error::{ApiError, ApiResult};
use crate::logging::RotatingFile;
use crate::shellenv::ShellEnv;

/// Restarts allowed per [`RESTART_WINDOW`].
pub const RESTART_BUDGET: usize = 3;
pub const RESTART_WINDOW: Duration = Duration::from_secs(60);
/// How long the sidecar may take to print its ready line.
pub const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Default time limit of a daemon → sidecar request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Something the sidecar sent, or a change of its process.
#[derive(Debug)]
pub enum SidecarEvent {
    Notification {
        generation: u64,
        method: String,
        params: Value,
    },
    Request {
        generation: u64,
        id: Id,
        method: String,
        params: Value,
    },
    /// `$/cancelRequest {id}` for a request the sidecar sent us.
    Cancel { generation: u64, id: Id },
    /// The process exited (or its stdout closed).
    Down { generation: u64, error: String },
}

/// The modification time of a binary (None when unreadable).
fn binary_mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Where `mx-agent` is: `MX_AGENT_PATH`, else next to the daemon executable
/// (or in an app bundle's `Contents/Helpers`), else the repo's `sidecar/dist`.
pub fn resolve_agent_path() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("MX_AGENT_PATH") {
        let p = PathBuf::from(p);
        return if p.is_file() {
            Ok(p)
        } else {
            Err(format!("MX_AGENT_PATH {} does not exist", p.display()))
        };
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("mx-agent"));
        candidates.push(dir.join("../Helpers/mx-agent"));
    }
    candidates.push(PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../sidecar/dist/mx-agent"
    )));
    candidates.into_iter().find(|p| p.is_file()).ok_or_else(|| {
        "mx-agent not found (set MX_AGENT_PATH, or put it next to multiplexd)".to_owned()
    })
}

/// One running sidecar process.
pub struct Conn {
    pub generation: u64,
    pub ready: SidecarReady,
    writer: mpsc::UnboundedSender<Option<Vec<u8>>>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, ErrorObject>>>>,
    next_id: AtomicI64,
    alive: AtomicBool,
    /// `session.ended` notifications read so far, per sessionId. Counted by
    /// the reader as each line arrives (before anything after it), so a
    /// session can tell whether its previous query has really finished
    /// before it starts another one (frames carry no query id).
    ended: Mutex<HashMap<String, u64>>,
    ended_notify: tokio::sync::Notify,
}

impl Conn {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// How many queries of `session_id` this sidecar process has reported
    /// ended (`session.ended`).
    pub fn ended_count(&self, session_id: &str) -> u64 {
        self.ended
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .copied()
            .unwrap_or(0)
    }

    /// Waits until `session_id` has `at_least` ended queries. False on
    /// timeout; true right away once the process is gone (its queries are
    /// gone with it).
    pub async fn wait_ended(&self, session_id: &str, at_least: u64, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.ended_notify.notified();
            if self.ended_count(session_id) >= at_least || !self.is_alive() {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.ended_count(session_id) >= at_least || !self.is_alive();
            }
        }
    }

    fn note_ended(&self, session_id: &str) {
        *self
            .ended
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(session_id.to_owned())
            .or_insert(0) += 1;
        self.ended_notify.notify_waiters();
    }

    fn write(&self, frame: Vec<u8>) -> bool {
        self.writer.send(Some(frame)).is_ok()
    }

    /// Sends a request and waits for its answer.
    pub async fn request<P: Serialize>(
        &self,
        method: &str,
        params: &P,
        timeout: Duration,
    ) -> ApiResult<Value> {
        if !self.is_alive() {
            return Err(ApiError::agent_unavailable(
                "the agent sidecar is not running",
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let frame = mx_proto::encode_request(&Id::Number(id), method, params)?;
        if !self.write(frame) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(ApiError::agent_unavailable(
                "the agent sidecar is not running",
            ));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(ApiError(e)),
            Ok(Err(_)) => Err(ApiError::agent_unavailable(
                "the agent sidecar exited before answering",
            )),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                let cancel = CancelRequestParams { id: Id::Number(id) };
                if let Ok(frame) =
                    mx_proto::encode_notification(mx_proto::rpc::CANCEL_REQUEST, &cancel)
                {
                    self.write(frame);
                }
                Err(ApiError::agent_unavailable(format!(
                    "the agent sidecar did not answer {method} within {timeout:?}"
                )))
            }
        }
    }

    fn fail_pending(&self, why: &str) {
        let pending: Vec<_> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        for (_, tx) in pending {
            let _ = tx.send(Err(ErrorObject::app(ErrorReason::AgentUnavailable, why)));
        }
    }

    fn close_stdin(&self) {
        let _ = self.writer.send(None);
    }
}

struct Inner {
    env: Arc<OnceCell<ShellEnv>>,
    events: mpsc::UnboundedSender<SidecarEvent>,
    log: Option<RotatingFile>,
    conn: Mutex<Option<Arc<Conn>>>,
    start_lock: tokio::sync::Mutex<()>,
    /// Start attempts after the first, within the restart window.
    restarts: Mutex<VecDeque<Instant>>,
    started_once: AtomicBool,
    consecutive_failures: AtomicU32,
    generation: AtomicU64,
    last_error: Mutex<Option<String>>,
    shutting_down: AtomicBool,
    /// The binary the running sidecar was started from, with its mtime then
    /// (M3 F8: an updated `mx-agent` replaces the running one).
    launched: Mutex<Option<(PathBuf, Option<std::time::SystemTime>)>>,
}

/// Handle to the supervised sidecar. Cheap to clone.
#[derive(Clone)]
pub struct Sidecar {
    inner: Arc<Inner>,
}

impl Sidecar {
    pub fn new(
        env: Arc<OnceCell<ShellEnv>>,
        events: mpsc::UnboundedSender<SidecarEvent>,
        log: Option<RotatingFile>,
    ) -> Self {
        Sidecar {
            inner: Arc::new(Inner {
                env,
                events,
                log,
                conn: Mutex::new(None),
                start_lock: tokio::sync::Mutex::new(()),
                restarts: Mutex::new(VecDeque::new()),
                started_once: AtomicBool::new(false),
                consecutive_failures: AtomicU32::new(0),
                generation: AtomicU64::new(0),
                last_error: Mutex::new(None),
                shutting_down: AtomicBool::new(false),
                launched: Mutex::new(None),
            }),
        }
    }

    /// The running connection, if any.
    pub fn current(&self) -> Option<Arc<Conn>> {
        self.inner
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|c| c.is_alive())
    }

    /// Health for `hello`. Waits up to `wait` for the first start (or a
    /// start in progress) to finish.
    pub async fn health(&self, wait: Duration) -> SidecarHealth {
        let deadline = Instant::now() + wait;
        while self.current().is_none()
            && self
                .inner
                .last_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if self.current().is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            let _ = tokio::time::timeout(left, self.inner.start_lock.lock()).await;
        }
        match self.current() {
            Some(c) => SidecarHealth {
                ok: true,
                sdk_version: Some(c.ready.sdk_version.clone()),
                error: None,
            },
            None => SidecarHealth {
                ok: false,
                sdk_version: None,
                error: Some(
                    self.inner
                        .last_error
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                        .unwrap_or_else(|| "the agent sidecar is not running".to_owned()),
                ),
            },
        }
    }

    fn budget_left(&self) -> bool {
        let mut r = self
            .inner
            .restarts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        while r
            .front()
            .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
        {
            r.pop_front();
        }
        r.len() < RESTART_BUDGET
    }

    /// The running sidecar, starting it if needed (within the restart budget).
    pub async fn ensure(&self) -> ApiResult<Arc<Conn>> {
        if let Some(c) = self.current() {
            return Ok(c);
        }
        let _guard = self.inner.start_lock.lock().await;
        if let Some(c) = self.current() {
            return Ok(c);
        }
        if self.inner.shutting_down.load(Ordering::SeqCst) {
            return Err(ApiError::agent_unavailable("multiplexd is shutting down"));
        }
        if self.inner.started_once.swap(true, Ordering::SeqCst) {
            if !self.budget_left() {
                let msg = format!(
                    "the agent sidecar was restarted {RESTART_BUDGET} times within {}s; giving up for now",
                    RESTART_WINDOW.as_secs()
                );
                *self
                    .inner
                    .last_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
                return Err(ApiError::agent_unavailable(msg));
            }
            self.inner
                .restarts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(Instant::now());
            let failures = self.inner.consecutive_failures.load(Ordering::SeqCst);
            let backoff =
                Duration::from_millis(250u64 << failures.min(5)).min(Duration::from_secs(8));
            tokio::time::sleep(backoff).await;
        }
        match self.spawn().await {
            Ok(conn) => {
                self.inner.consecutive_failures.store(0, Ordering::SeqCst);
                *self
                    .inner
                    .last_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
                *self.inner.conn.lock().unwrap_or_else(|e| e.into_inner()) = Some(conn.clone());
                tracing::info!(
                    "agent sidecar ready (version {}, SDK {})",
                    conn.ready.version,
                    conn.ready.sdk_version
                );
                Ok(conn)
            }
            Err(e) => {
                self.inner
                    .consecutive_failures
                    .fetch_add(1, Ordering::SeqCst);
                tracing::error!("agent sidecar failed to start: {e}");
                *self
                    .inner
                    .last_error
                    .lock()
                    .unwrap_or_else(|e2| e2.into_inner()) = Some(e.clone());
                Err(ApiError::agent_unavailable(e))
            }
        }
    }

    /// Keeps trying to bring the sidecar up while the budget allows.
    pub fn restart_in_background(&self) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                if me.inner.shutting_down.load(Ordering::SeqCst) {
                    return;
                }
                match me.ensure().await {
                    Ok(_) => return,
                    Err(_) if !me.budget_left() => return,
                    Err(_) => continue,
                }
            }
        });
    }

    /// A request to the sidecar (started on demand).
    pub async fn request<P: Serialize>(
        &self,
        method: &str,
        params: &P,
        timeout: Duration,
    ) -> ApiResult<Value> {
        let conn = self.ensure().await?;
        conn.request(method, params, timeout).await
    }

    /// A request to the sidecar only if it runs as `generation`.
    pub async fn request_on<P: Serialize>(
        &self,
        generation: u64,
        method: &str,
        params: &P,
        timeout: Duration,
    ) -> ApiResult<Value> {
        match self.current() {
            Some(c) if c.generation == generation => c.request(method, params, timeout).await,
            _ => Err(ApiError::agent_unavailable(
                "the agent sidecar restarted; the session must be started again",
            )),
        }
    }

    /// Answers a request the sidecar sent.
    pub fn respond(&self, generation: u64, id: Id, result: Result<Value, ErrorObject>) {
        let Some(conn) = self.current().filter(|c| c.generation == generation) else {
            return;
        };
        let frame = match result {
            Ok(v) => mx_proto::encode_result(&id, &v),
            Err(e) => mx_proto::encode_error(Some(&id), &e),
        };
        match frame {
            Ok(f) => {
                conn.write(f);
            }
            Err(e) => tracing::error!("could not encode a response to the sidecar: {e}"),
        }
    }

    /// Asks the sidecar to exit (`shutdown`), closes its stdin and waits a
    /// little for it to go.
    pub async fn shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let Some(conn) = self.current() else { return };
        let _ = conn
            .request("shutdown", &serde_json::json!({}), Duration::from_secs(3))
            .await;
        conn.close_stdin();
        let deadline = Instant::now() + Duration::from_secs(3);
        while conn.is_alive() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Whether the `mx-agent` binary the daemon would start now differs from
    /// the one the running sidecar was started from (a different path, or the
    /// same path with a new mtime).
    pub fn binary_changed(&self) -> bool {
        if self.current().is_none() {
            return false;
        }
        let launched = self
            .inner
            .launched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (Some((path, mtime)), Ok(now)) = (launched, resolve_agent_path()) else {
            return false;
        };
        now != path || binary_mtime(&now) != mtime
    }

    /// Stops the running sidecar so the next [`ensure`](Self::ensure) starts
    /// the binary on disk. Queries still open end with it; callers stop the
    /// sessions' queries first.
    pub async fn restart_now(&self) {
        let Some(conn) = self.current() else { return };
        tracing::info!("restarting the agent sidecar: mx-agent changed on disk");
        let _ = conn
            .request("shutdown", &serde_json::json!({}), Duration::from_secs(3))
            .await;
        conn.close_stdin();
        let deadline = Instant::now() + Duration::from_secs(3);
        while conn.is_alive() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut cur = self.inner.conn.lock().unwrap_or_else(|e| e.into_inner());
        if cur
            .as_ref()
            .is_some_and(|c| c.generation == conn.generation)
        {
            *cur = None;
        }
    }

    async fn spawn(&self) -> Result<Arc<Conn>, String> {
        let path = resolve_agent_path()?;
        *self
            .inner
            .launched
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((path.clone(), binary_mtime(&path)));
        let env = self
            .inner
            .env
            .get_or_init(ShellEnv::capture)
            .await
            .child_env();
        let mut child = Command::new(&path)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", path.display()))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");

        // stderr → logs/sidecar.log
        let log = self.inner.log.clone();
        tokio::spawn(async move {
            let mut stderr = stderr;
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Some(mut l) = log.clone() {
                            use std::io::Write;
                            let _ = l.write_all(&buf[..n]);
                        }
                    }
                }
            }
        });

        let level = std::env::var("MX_AGENT_LOG_LEVEL")
            .ok()
            .and_then(|s| serde_json::from_value::<LogLevel>(Value::String(s)).ok())
            .unwrap_or_default();
        let claude_path = std::env::var("MX_CLAUDE_PATH")
            .ok()
            .filter(|s| !s.is_empty());
        // M3 agent: Settings › Claude executable path wins when set.
        let claude_path = crate::m3::agent::sidecar_claude_path().or(claude_path);
        let mut boot =
            serde_json::to_vec(&SidecarBoot::new(level, claude_path)).map_err(|e| e.to_string())?;
        boot.push(b'\n');
        stdin
            .write_all(&boot)
            .await
            .map_err(|e| format!("could not write the bootstrap line: {e}"))?;

        let mut dec = FrameDecoder::new();
        let ready_line =
            tokio::time::timeout(READY_TIMEOUT, read_first_line(&mut stdout, &mut dec))
                .await
                .map_err(|_| {
                    format!("mx-agent printed no ready line within {READY_TIMEOUT:?}")
                })??;
        let raw: Value = serde_json::from_slice(&ready_line)
            .map_err(|e| format!("mx-agent ready line is not JSON: {e}"))?;
        if raw.get("ready") != Some(&Value::Bool(true)) {
            let err = raw
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            let _ = child.start_kill();
            return Err(format!("mx-agent refused to start: {err}"));
        }
        let ready: SidecarReady = serde_json::from_value(raw)
            .map_err(|e| format!("mx-agent ready line is malformed: {e}"))?;
        if !mx_proto::protocol_compatible(&ready.protocol, mx_proto::PROTOCOL_SIDECAR) {
            let _ = child.start_kill();
            return Err(format!(
                "mx-agent speaks {}, multiplexd needs {}",
                ready.protocol,
                mx_proto::PROTOCOL_SIDECAR
            ));
        }

        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (wtx, mut wrx) = mpsc::unbounded_channel::<Option<Vec<u8>>>();
        let conn = Arc::new(Conn {
            generation,
            ready,
            writer: wtx,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(0),
            alive: AtomicBool::new(true),
            ended: Mutex::new(HashMap::new()),
            ended_notify: tokio::sync::Notify::new(),
        });

        // Writer: frames → stdin; `None` closes stdin.
        tokio::spawn(async move {
            while let Some(Some(frame)) = wrx.recv().await {
                if stdin.write_all(&frame).await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
        });

        let weak = Arc::downgrade(&self.inner);
        let events = self.inner.events.clone();
        tokio::spawn(read_loop(weak, conn.clone(), child, stdout, dec, events));
        Ok(conn)
    }
}

async fn read_first_line(
    stdout: &mut ChildStdout,
    dec: &mut FrameDecoder,
) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        if let Some(line) = dec.next_line() {
            return line.map_err(|e| e.to_string());
        }
        match stdout.read(&mut buf).await {
            Ok(0) => return Err("mx-agent exited before it was ready".to_owned()),
            Ok(n) => dec.push(&buf[..n]),
            Err(e) => return Err(format!("could not read from mx-agent: {e}")),
        }
    }
}

async fn read_loop(
    inner: Weak<Inner>,
    conn: Arc<Conn>,
    mut child: Child,
    mut stdout: ChildStdout,
    mut dec: FrameDecoder,
    events: mpsc::UnboundedSender<SidecarEvent>,
) {
    let generation = conn.generation;
    let mut buf = vec![0u8; 64 * 1024];
    'outer: loop {
        while let Some(line) = dec.next_line() {
            match line {
                Ok(line) => handle_line(&conn, &events, &line),
                Err(e) => tracing::warn!("sidecar frame dropped: {e}"),
            }
        }
        match stdout.read(&mut buf).await {
            Ok(0) | Err(_) => break 'outer,
            Ok(n) => dec.push(&buf[..n]),
        }
    }
    conn.alive.store(false, Ordering::SeqCst);
    conn.ended_notify.notify_waiters();
    conn.fail_pending("the agent sidecar exited");
    let status = match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
        Ok(Ok(s)) => format!("{s}"),
        _ => {
            let _ = child.start_kill();
            "killed".to_owned()
        }
    };
    let error = format!("the agent sidecar exited ({status})");
    let shutting_down = match inner.upgrade() {
        Some(i) => {
            *i.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.clone());
            i.shutting_down.load(Ordering::SeqCst)
        }
        None => true,
    };
    if shutting_down {
        tracing::info!("{error}");
    } else {
        tracing::error!("{error}");
    }
    let _ = events.send(SidecarEvent::Down { generation, error });
    if !shutting_down && let Some(inner) = inner.upgrade() {
        Sidecar { inner }.restart_in_background();
    }
}

fn handle_line(conn: &Conn, events: &mpsc::UnboundedSender<SidecarEvent>, line: &[u8]) {
    let generation = conn.generation;
    match mx_proto::decode_frame(line) {
        Ok(Message::Response(r)) => {
            if let Some(Id::Number(n)) = r.id {
                let tx = conn
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&n);
                if let Some(tx) = tx {
                    let _ = tx.send(r.outcome);
                }
            }
        }
        Ok(Message::Request(r)) => {
            let _ = events.send(SidecarEvent::Request {
                generation,
                id: r.id,
                method: r.method,
                params: r.params.unwrap_or_else(|| serde_json::json!({})),
            });
        }
        Ok(Message::Notification(n)) if n.method == mx_proto::rpc::CANCEL_REQUEST => {
            if let Ok(p) = n.parse_params::<CancelRequestParams>() {
                let _ = events.send(SidecarEvent::Cancel {
                    generation,
                    id: p.id,
                });
            }
        }
        Ok(Message::Notification(n)) => {
            if n.method == "session.ended"
                && let Some(sid) = n
                    .params
                    .as_ref()
                    .and_then(|p| p.get("sessionId"))
                    .and_then(Value::as_str)
            {
                conn.note_ended(sid);
            }
            let _ = events.send(SidecarEvent::Notification {
                generation,
                method: n.method,
                params: n.params.unwrap_or_else(|| serde_json::json!({})),
            });
        }
        Err(e) => {
            tracing::warn!("bad frame from the sidecar: {e}");
            if e.id().is_some()
                && let Ok(frame) = mx_proto::encode_error(e.id(), &e.to_error_object())
            {
                conn.write(frame);
            }
        }
    }
}
