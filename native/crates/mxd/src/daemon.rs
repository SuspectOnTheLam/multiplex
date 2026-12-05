//! The daemon: shared state, startup recovery, the sidecar event router,
//! the `state` publisher, idle exit and checkpoint retention.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mx_proto::sidecar::{
    PermissionParams, PermissionResult, SessionEndedParams, SessionMessageParams, SteerParams,
    ToolCallParams, ToolGateParams,
};
use mx_proto::{
    ErrorObject, Id, SessionEvent, SessionStatus, Settings, Topic, TurnOutcome, WorkspaceFailure,
    WorkspaceState,
};
use mx_pty::{PtyConfig, PtyManager};
use mx_store::{
    CheckpointPhase, NewCheckpoint, Queries, QueueState, SessionPatch, Store, StoreOptions,
    WorkspacePatch,
};
use serde_json::Value;
use tokio::sync::{Notify, OnceCell, mpsc, oneshot, watch};

use crate::cloud::Cloud;
use crate::error::{ApiError, ApiResult, blocking};
use crate::hub::Hub;
use crate::logging::RotatingFile;
use crate::paths::Paths;
use crate::session::{Input, SessionHandle, checkpoint_id};
use crate::shellenv::ShellEnv;
use crate::sidecar::{Sidecar, SidecarEvent};

/// Default idle exit: 10 minutes (§2.1). `MULTIPLEX_IDLE_EXIT_SECS` overrides.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(600);
/// Checkpoint refs of archived workspaces live this long (§2.8).
pub const CHECKPOINT_RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);
/// Message of turns cut short by a daemon restart.
pub const RESTARTED_MESSAGE: &str = "Multiplex restarted";

/// Everything the daemon shares between tasks.
pub struct Daemon {
    pub paths: Paths,
    pub store: Store,
    pub hub: Hub,
    pub sidecar: Sidecar,
    pub ptys: PtyManager,
    pub cloud: Cloud,
    /// M2 caches (models, files, PRs, fetches, agent status).
    pub m2: crate::m2::M2,
    /// M3 state, one part per workstream (m3-parity §4.3).
    pub m3: crate::m3::State,
    /// M4 state, one part per workstream (m4-plan §4.1).
    pub m4: crate::m4::State,
    shell_env: Arc<OnceCell<ShellEnv>>,
    sessions: Mutex<HashMap<String, SessionHandle>>,
    state_notify: Arc<Notify>,
    busy_workspaces: Mutex<HashSet<String>>,
    /// Workspaces with a debounced stats refresh scheduled.
    stats_pending: Mutex<HashSet<String>>,
    shutdown_tx: watch::Sender<bool>,
    shutting_down: AtomicBool,
    pub idle_exit_after: Duration,
    /// Incoming sidecar requests that can be cancelled (generation, id).
    incoming: Mutex<HashMap<(u64, String), oneshot::Sender<()>>>,
    /// Held while an outdated sidecar is replaced (F8).
    sidecar_replace: tokio::sync::Mutex<()>,
}

/// Released when dropped: a workspace lifecycle operation in progress.
pub struct WorkspaceGuard {
    d: Arc<Daemon>,
    id: String,
}

impl Drop for WorkspaceGuard {
    fn drop(&mut self) {
        self.d
            .busy_workspaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

impl Daemon {
    /// Opens the store, recovers from an unclean stop and starts every
    /// background task. Does not listen yet.
    pub async fn start(paths: Paths) -> ApiResult<Arc<Daemon>> {
        let home = crate::paths::home_dir();
        let store = {
            let path = paths.db();
            let options = StoreOptions {
                readers: 4,
                default_settings: mx_store::default_settings(&home.to_string_lossy()),
            };
            tokio::task::spawn_blocking(move || Store::open_with(path, options)).await??
        };
        let shell_env = Arc::new(OnceCell::new());
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let sidecar_log = RotatingFile::open(
            paths.logs().join("sidecar.log"),
            crate::logging::MAX_LOG_BYTES,
            crate::logging::KEEP_LOGS,
        )
        .ok();
        let sidecar = Sidecar::new(shell_env.clone(), events_tx, sidecar_log);
        let state_notify = Arc::new(Notify::new());
        let cloud = Cloud::new(&paths, store.clone(), state_notify.clone());
        let (shutdown_tx, _) = watch::channel(false);
        let idle_exit_after = std::env::var("MULTIPLEX_IDLE_EXIT_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(DEFAULT_IDLE_EXIT);
        let d = Arc::new(Daemon {
            paths,
            store,
            hub: Hub::new(),
            sidecar,
            ptys: PtyManager::new(PtyConfig::default()),
            cloud,
            m2: Default::default(),
            m3: Default::default(),
            m4: Default::default(),
            shell_env,
            sessions: Mutex::new(HashMap::new()),
            state_notify,
            busy_workspaces: Mutex::new(HashSet::new()),
            stats_pending: Mutex::new(HashSet::new()),
            shutdown_tx,
            shutting_down: AtomicBool::new(false),
            idle_exit_after,
            incoming: Mutex::new(HashMap::new()),
            sidecar_replace: tokio::sync::Mutex::new(()),
        });
        d.recover().await?;

        // Capture the login-shell environment, then bring the sidecar up.
        {
            let d = d.clone();
            tokio::spawn(async move {
                d.shell_env().await;
                if let Err(e) = d.sidecar.ensure().await {
                    tracing::error!("agent sidecar unavailable: {}", e.message());
                    d.sidecar.restart_in_background();
                }
            });
        }
        tokio::spawn(route_sidecar_events(d.clone(), events_rx));
        tokio::spawn(publish_state(d.clone()));
        tokio::spawn(idle_monitor(d.clone()));
        tokio::spawn(retention(d.clone()));
        tokio::spawn(crate::m2::prs::poller(d.clone()));
        crate::m3::start(&d);
        crate::m4::start(&d);
        // Relay connections (§4) are served like socket connections.
        let weak = Arc::downgrade(&d);
        d.cloud.set_relay_handler(Arc::new(move |stream| {
            if let Some(d) = weak.upgrade() {
                tokio::spawn(crate::server::serve_stream(d, stream));
            }
        }));
        d.cloud.start().await;
        Ok(d)
    }

    /// The captured login-shell environment (captured on first use).
    pub async fn shell_env(&self) -> &ShellEnv {
        self.shell_env.get_or_init(ShellEnv::capture).await
    }

    /// Something in the store changed: publish `state` deltas (coalesced).
    pub fn state_changed(&self) {
        self.state_notify.notify_one();
    }

    pub async fn settings(&self) -> ApiResult<Settings> {
        let mut s = self.store.read_async(|r| r.get_settings()).await?;
        // M4 cloud: the daemon's own reads see the org's forced values.
        crate::m4::cloud::apply_managed(self, &mut s);
        Ok(s)
    }

    pub fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Asks the daemon to stop (idle exit, SIGTERM).
    pub fn request_shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let _ = self.shutdown_tx.send(true);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// The actor of a session, spawned on first use. `NOT_FOUND` when the
    /// session does not exist.
    pub async fn session(self: &Arc<Self>, id: &str) -> ApiResult<SessionHandle> {
        if let Some(h) = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .filter(|h| !h.is_closed())
            .cloned()
        {
            return Ok(h);
        }
        let sid = id.to_owned();
        let exists = self
            .store
            .read_async(move |r| r.find_session(&sid))
            .await?
            .is_some();
        if !exists {
            return Err(ApiError::not_found(format!("session {id} not found")));
        }
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = map.get(id).filter(|h| !h.is_closed()) {
            return Ok(h.clone());
        }
        let h = SessionHandle::spawn(self.clone(), id.to_owned());
        map.insert(id.to_owned(), h.clone());
        Ok(h)
    }

    // M3 lifecycle: the actor of a session only when one is running (a
    // root move restarts live agents without waking dormant sessions).
    pub fn live_session(&self, id: &str) -> Option<SessionHandle> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .filter(|h| !h.is_closed())
            .cloned()
    }

    /// Drops a session's actor handle (its actor ends when idle).
    pub fn forget_session(&self, id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    fn live_sessions(&self) -> Vec<SessionHandle> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// Like [`claim_workspace`](Self::claim_workspace), but waits up to
    /// `wait` for a running operation to finish (a create finishing its last
    /// step right after the workspace became `ready`, for example).
    pub async fn claim_workspace_wait(
        self: &Arc<Self>,
        id: &str,
        wait: Duration,
    ) -> ApiResult<WorkspaceGuard> {
        let deadline = Instant::now() + wait;
        loop {
            match self.claim_workspace(id) {
                Ok(g) => return Ok(g),
                Err(e) if Instant::now() >= deadline => return Err(e),
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }

    /// Marks a workspace busy with a lifecycle operation; `INVALID_STATE`
    /// when one is already running.
    pub fn claim_workspace(self: &Arc<Self>, id: &str) -> ApiResult<WorkspaceGuard> {
        let mut busy = self
            .busy_workspaces
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !busy.insert(id.to_owned()) {
            return Err(ApiError::invalid_state(
                "another operation is running on this workspace",
            ));
        }
        Ok(WorkspaceGuard {
            d: self.clone(),
            id: id.to_owned(),
        })
    }

    fn any_workspace_busy(&self) -> bool {
        !self
            .busy_workspaces
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Recomputes a workspace's branch stats (vs. its target, including
    /// uncommitted changes).
    pub async fn refresh_workspace_stats(&self, workspace_id: &str) {
        // The file list (changed marks) follows the same changes.
        self.m2.workspace_changed(workspace_id);
        // M4 git: a project workspace refreshes every member (the primary's
        // stats are the workspace's).
        if crate::m4::git::member::refresh_project_stats(self, workspace_id).await {
            return;
        }
        let wid = workspace_id.to_owned();
        let Ok(ws) = self.store.read_async(move |r| r.get_workspace(&wid)).await else {
            return;
        };
        if !Path::new(&ws.path).is_dir() {
            return;
        }
        let (path, target) = (PathBuf::from(&ws.path), ws.target_branch.clone());
        let stats = match blocking(move || mx_git::diff::branch_stats(&path, &target)).await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(workspace = %ws.id, "stats unavailable: {}", e.message());
                return;
            }
        };
        if ws.stats == Some(stats) {
            return;
        }
        let wid = ws.id.clone();
        if self
            .store
            .write_async(move |w| {
                w.update_workspace(
                    &wid,
                    WorkspacePatch {
                        stats: Some(Some(stats)),
                        ..Default::default()
                    },
                )
            })
            .await
            .is_ok()
        {
            self.state_changed();
        }
    }

    /// Refreshes a workspace's stats shortly, on its own task, so clients see
    /// diff counts move while a turn is still running. Calls within the
    /// debounce window coalesce into one refresh.
    pub fn schedule_stats_refresh(self: &Arc<Self>, workspace_id: &str) {
        const DEBOUNCE: Duration = Duration::from_millis(400);
        let fresh = self
            .stats_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(workspace_id.to_owned());
        if !fresh {
            return;
        }
        let d = Arc::clone(self);
        let wid = workspace_id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(DEBOUNCE).await;
            d.stats_pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&wid);
            d.refresh_workspace_stats(&wid).await;
        });
    }

    /// Whether anything keeps the daemon from exiting when idle: clients,
    /// busy sessions, lifecycle operations, or remote control.
    pub async fn is_busy(&self) -> bool {
        if self.hub.client_count() > 0 || self.any_workspace_busy() {
            return true;
        }
        if self
            .settings()
            .await
            .map(|s| s.remote_control_enabled)
            .unwrap_or(false)
        {
            return true;
        }
        for h in self.live_sessions() {
            if h.is_busy().await {
                return true;
            }
        }
        false
    }

    /// Replaces a sidecar whose `mx-agent` binary changed on disk since it
    /// started (m3-parity F8; checked when a session starts its query). Only
    /// when no session is working: every other live session's query is
    /// stopped first (each resumes on its next turn), then the sidecar
    /// restarts. `except` is the session asking (it has no open query).
    pub async fn replace_outdated_sidecar(self: &Arc<Self>, except: &str) {
        if !self.sidecar.binary_changed() {
            return;
        }
        // One replacement at a time; a session that finds one running just
        // goes on with the current sidecar.
        let Ok(_guard) = self.sidecar_replace.try_lock() else {
            return;
        };
        if crate::session::any_working(self).await {
            tracing::info!("mx-agent changed on disk; restarting it once no session is working");
            return;
        }
        for h in self.live_sessions() {
            if h.id != except
                && let Err(e) = h.stop_agent().await
            {
                tracing::info!(
                    "not restarting the sidecar yet: a session is busy ({})",
                    e.message()
                );
                return;
            }
        }
        self.sidecar.restart_now().await;
    }

    /// Stops sessions and children before exit.
    pub async fn shutdown(self: &Arc<Self>) {
        self.request_shutdown();
        crate::m4::shutdown(self).await;
        crate::m3::shutdown(self).await;
        self.cloud.stop().await;
        self.sidecar.shutdown().await;
        let _ = tokio::time::timeout(Duration::from_secs(5), self.ptys.shutdown()).await;
    }

    // ---- startup recovery ------------------------------------------------------

    /// After an unclean stop (§2.8): every pending interaction is denied with
    /// "Multiplex restarted"; open turns are closed; `sending` messages go
    /// back in line (and those queues pause); workspaces caught mid-lifecycle
    /// become `failed` so they can be retried.
    async fn recover(&self) -> ApiResult<()> {
        let denied = self
            .store
            .write_async(|w| {
                let at = w.now();
                w.deny_all_pending_on_startup(at)
            })
            .await?;
        if !denied.is_empty() {
            tracing::info!(
                "denied {} pending interaction(s) after a restart",
                denied.len()
            );
        }
        let sessions = self.store.read_async(|r| r.list_sessions(None)).await?;
        for s in sessions {
            let sid = s.id.clone();
            let open = self
                .store
                .read_async(move |r| {
                    let events = r.list_events(&sid, false)?;
                    let mut open: Option<(String, String, i64)> = None;
                    for e in &events {
                        match &e.event {
                            SessionEvent::TurnStarted {
                                turn_id,
                                start_checkpoint,
                                ..
                            } => open = Some((turn_id.clone(), start_checkpoint.clone(), e.ts)),
                            SessionEvent::TurnEnded { turn_id, .. }
                                if open.as_ref().is_some_and(|o| &o.0 == turn_id) =>
                            {
                                open = None;
                            }
                            _ => {}
                        }
                    }
                    let sending = r
                        .list_queue(&sid)?
                        .into_iter()
                        .filter(|m| m.state == QueueState::Sending)
                        .collect::<Vec<_>>();
                    let queued = r.next_queued(&sid)?.is_some();
                    Ok((open, sending, queued))
                })
                .await?;
            let (open, sending, queued) = open;
            if let Some((turn_id, start_cp, started_ts)) = open {
                self.close_turn_after_restart(
                    &s.id,
                    &s.workspace_id,
                    &turn_id,
                    &start_cp,
                    started_ts,
                )
                .await;
            }
            let sid = s.id.clone();
            let status = s.status;
            self.store
                .write_async(move |w| {
                    for m in &sending {
                        w.set_queue_state(&m.id, QueueState::Queued)?;
                    }
                    let mut patch = SessionPatch::default();
                    if !sending.is_empty() || queued {
                        // Don't start agents on our own after a restart: the
                        // queue resumes on the next explicit send.
                        patch.queue_paused = Some(true);
                    }
                    if status != SessionStatus::Idle && status != SessionStatus::Error {
                        patch.status = Some(SessionStatus::Idle);
                    }
                    if patch.queue_paused.is_some() || patch.status.is_some() {
                        w.update_session(&sid, patch)?;
                    }
                    Ok(())
                })
                .await?;
        }
        let workspaces = self
            .store
            .read_async(|r| r.list_workspace_records(None))
            .await?;
        for rec in workspaces {
            let ws = rec.workspace;
            let phase = match ws.state {
                WorkspaceState::Initializing => {
                    crate::workspace::interrupted_phase(rec.lifecycle_step.as_deref())
                }
                WorkspaceState::SettingUp => "setup",
                WorkspaceState::Archiving => "archive",
                _ => continue,
            };
            let wid = ws.id.clone();
            // M4 lifecycle (L9): a fetch left pending ends as failed.
            let intro = crate::m3::lifecycle::create::settle_pending_fetch(ws.intro.as_ref());
            self.store
                .write_async(move |w| {
                    w.update_workspace(
                        &wid,
                        WorkspacePatch {
                            intro: intro.map(Some),
                            state: Some(WorkspaceState::Failed),
                            failure: Some(Some(WorkspaceFailure {
                                phase: phase.to_owned(),
                                code: "INTERNAL".to_owned(),
                                message: "Multiplex restarted during this step; retry it."
                                    .to_owned(),
                            })),
                            ..Default::default()
                        },
                    )
                })
                .await?;
        }
        Ok(())
    }

    async fn close_turn_after_restart(
        &self,
        session_id: &str,
        workspace_id: &str,
        turn_id: &str,
        start_cp: &str,
        started_ts: i64,
    ) {
        let wid = workspace_id.to_owned();
        let Ok(ws) = self.store.read_async(move |r| r.get_workspace(&wid)).await else {
            return;
        };
        let path = PathBuf::from(&ws.path);
        let mut end_cp = String::new();
        let mut stats = Default::default();
        if path.is_dir() {
            let id = checkpoint_id(session_id, turn_id, CheckpointPhase::End);
            let (p, i) = (path.clone(), id.clone());
            if let Ok(cp) = blocking(move || mx_git::checkpoint::save(&p, &i)).await {
                let new = NewCheckpoint {
                    id: None,
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    phase: CheckpointPhase::End,
                    ref_name: cp.ref_name,
                    commit: cp.commit,
                };
                let _ = self
                    .store
                    .write_async(move |w| w.record_checkpoint(new))
                    .await;
                end_cp = id;
                if !start_cp.is_empty() {
                    let (p, a, b) = (path.clone(), start_cp.to_owned(), end_cp.clone());
                    stats = blocking(move || mx_git::checkpoint::diff_stats(&p, &a, &b))
                        .await
                        .unwrap_or_default();
                }
            }
        }
        let ev = SessionEvent::TurnEnded {
            turn_id: turn_id.to_owned(),
            outcome: TurnOutcome::Interrupted,
            end_checkpoint: end_cp,
            stats,
            duration_ms: (crate::now_ms() - started_ts).max(0) as u64,
            cost_usd: None,
            error: Some(RESTARTED_MESSAGE.to_owned()),
            files: None,
            files_truncated: false,
        };
        let sid = session_id.to_owned();
        if let Err(e) = self
            .store
            .write_async(move |w| w.append_new_event(&sid, &ev))
            .await
        {
            tracing::error!(session = %session_id, "could not close a turn after restart: {e}");
        }
    }
}

// ---- sidecar → sessions --------------------------------------------------------

/// Routes sidecar notifications and requests to session actors, in order.
async fn route_sidecar_events(d: Arc<Daemon>, mut rx: mpsc::UnboundedReceiver<SidecarEvent>) {
    while let Some(ev) = rx.recv().await {
        match ev {
            SidecarEvent::Notification {
                generation,
                method,
                params,
            } => route_notification(&d, generation, &method, params).await,
            SidecarEvent::Request {
                generation,
                id,
                method,
                params,
            } => route_request(&d, generation, id, &method, params).await,
            SidecarEvent::Cancel { generation, id } => {
                if let Some(tx) = d
                    .incoming
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&(generation, id.to_string()))
                {
                    let _ = tx.send(());
                }
            }
            SidecarEvent::Down { generation, error } => {
                d.incoming
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|(g, _), _| *g != generation);
                for h in d.live_sessions() {
                    h.post(Input::SidecarDown {
                        generation,
                        error: error.clone(),
                    });
                }
            }
        }
    }
}

async fn route_notification(d: &Arc<Daemon>, generation: u64, method: &str, params: Value) {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let Some(session_id) = session_id else {
        tracing::debug!("sidecar notification {method} without a session");
        return;
    };
    let Ok(h) = d.session(&session_id).await else {
        tracing::debug!("sidecar notification {method} for unknown session {session_id}");
        return;
    };
    let input = match method {
        "session.message" => match serde_json::from_value::<SessionMessageParams>(params) {
            Ok(p) => Input::Message {
                generation,
                message: p.message,
            },
            Err(e) => return tracing::warn!("bad session.message: {e}"),
        },
        "session.ended" => match serde_json::from_value::<SessionEndedParams>(params) {
            Ok(p) => Input::Ended {
                generation,
                reason: p.reason,
                error: p.error,
            },
            Err(e) => return tracing::warn!("bad session.ended: {e}"),
        },
        "session.steerReceipt" => match serde_json::from_value::<SteerParams>(params) {
            Ok(p) => Input::SteerReceipt {
                generation,
                message_id: p.message_id,
            },
            Err(e) => return tracing::warn!("bad session.steerReceipt: {e}"),
        },
        "session.steerUnconsumed" => match serde_json::from_value::<SteerParams>(params) {
            Ok(p) => Input::SteerUnconsumed {
                generation,
                message_id: p.message_id,
            },
            Err(e) => return tracing::warn!("bad session.steerUnconsumed: {e}"),
        },
        other => return tracing::debug!("ignoring sidecar notification {other}"),
    };
    h.post(input);
}

async fn route_request(d: &Arc<Daemon>, generation: u64, id: Id, method: &str, params: Value) {
    match method {
        "session.permission" => {
            let p: PermissionParams = match serde_json::from_value(params) {
                Ok(p) => p,
                Err(e) => {
                    return d.sidecar.respond(
                        generation,
                        id,
                        Err(ErrorObject::invalid_params(e.to_string())),
                    );
                }
            };
            let h = match d.session(&p.session_id).await {
                Ok(h) => h,
                Err(e) => return d.sidecar.respond(generation, id, Err(e.0)),
            };
            let interaction_id = crate::new_id();
            let (tx, rx) = oneshot::channel();
            let (cancel_tx, cancel_rx) = oneshot::channel();
            d.incoming
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((generation, id.to_string()), cancel_tx);
            h.post(Input::Permission {
                generation,
                interaction_id: interaction_id.clone(),
                params: p,
                reply: tx,
            });
            let d = d.clone();
            tokio::spawn(async move {
                tokio::select! {
                    r = rx => {
                        d.incoming.lock().unwrap_or_else(|e| e.into_inner()).remove(&(generation, id.to_string()));
                        let result = r.unwrap_or_else(|_| PermissionResult::deny("The session stopped."));
                        let v = serde_json::to_value(result).unwrap_or(Value::Null);
                        d.sidecar.respond(generation, id, Ok(v));
                    }
                    _ = cancel_rx => {
                        h.post(Input::CancelInteraction { interaction_id });
                        d.sidecar.respond(generation, id, Err(ErrorObject::new(-32800, "Request cancelled")));
                    }
                }
            });
        }
        "session.toolGate" => {
            let p: ToolGateParams = match serde_json::from_value(params) {
                Ok(p) => p,
                Err(e) => {
                    return d.sidecar.respond(
                        generation,
                        id,
                        Err(ErrorObject::invalid_params(e.to_string())),
                    );
                }
            };
            let h = match d.session(&p.session_id).await {
                Ok(h) => h,
                Err(e) => return d.sidecar.respond(generation, id, Err(e.0)),
            };
            let (tx, rx) = oneshot::channel();
            h.post(Input::ToolGate {
                generation,
                reply: tx,
            });
            let d = d.clone();
            tokio::spawn(async move {
                match rx.await {
                    Ok(()) => d.sidecar.respond(generation, id, Ok(serde_json::json!({}))),
                    Err(_) => d.sidecar.respond(
                        generation,
                        id,
                        Err(ErrorObject::app(
                            mx_proto::ErrorReason::Internal,
                            "the session is not running",
                        )),
                    ),
                }
            });
        }
        // M3 (protocols §5.8): a built-in `multiplex` MCP tool call.
        "tool.call" => {
            let p: ToolCallParams = match serde_json::from_value(params) {
                Ok(p) => p,
                Err(e) => {
                    return d.sidecar.respond(
                        generation,
                        id,
                        Err(ErrorObject::invalid_params(e.to_string())),
                    );
                }
            };
            let d = d.clone();
            tokio::spawn(async move {
                let r = crate::m3::agent::tool_call(&d, p)
                    .await
                    .and_then(|r| Ok(serde_json::to_value(r)?));
                d.sidecar.respond(generation, id, r.map_err(|e| e.0));
            });
        }
        other => d
            .sidecar
            .respond(generation, id, Err(ErrorObject::method_not_found(other))),
    }
}

// ---- background tasks ------------------------------------------------------------

/// Publishes `state` upserts/deletes after store changes, in revision order.
async fn publish_state(d: Arc<Daemon>) {
    let mut last = d
        .store
        .read_async(|r| r.current_revision())
        .await
        .unwrap_or(0);
    loop {
        d.state_notify.notified().await;
        let since = last;
        let mut changes = match d.store.read_async(move |r| r.changes_since(since)).await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("state changes unavailable: {e}");
                continue;
            }
        };
        if changes.revision <= last {
            continue;
        }
        // M3 panel: live-only Workspace.run / Workspace.spotlight.
        crate::m3::panel::decorate(&d, &mut changes.workspaces);
        // M4 foundation: managed settings (cloud) override stored values.
        if let Some(s) = changes.settings.as_mut() {
            crate::m4::cloud::apply_managed(&d, s);
        }
        for body in changes.to_event_bodies() {
            d.hub.publish(Topic::State, body);
        }
        last = changes.revision;
        d.cloud.local_changed();
    }
}

/// Exits after `idle_exit_after` with no clients, no busy sessions and
/// remote control off.
async fn idle_monitor(d: Arc<Daemon>) {
    let tick = Duration::from_secs(5).min(d.idle_exit_after.max(Duration::from_millis(500)));
    let mut idle_since: Option<Instant> = None;
    loop {
        tokio::time::sleep(tick).await;
        if d.is_shutting_down() {
            return;
        }
        if d.is_busy().await {
            idle_since = None;
            continue;
        }
        let since = *idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= d.idle_exit_after {
            tracing::info!("idle for {:?}; exiting", d.idle_exit_after);
            d.request_shutdown();
            return;
        }
    }
}

/// Deletes checkpoint refs of workspaces archived more than 30 days ago.
async fn retention(d: Arc<Daemon>) {
    loop {
        if let Err(e) = prune_checkpoints(&d).await {
            tracing::warn!("checkpoint retention failed: {}", e.message());
        }
        tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
    }
}

async fn prune_checkpoints(d: &Arc<Daemon>) -> ApiResult<()> {
    let cutoff = crate::now_ms() - CHECKPOINT_RETENTION.as_millis() as i64;
    let old = d
        .store
        .read_async(move |r| r.list_workspaces_archived_before(cutoff))
        .await?;
    for rec in old {
        let ws = rec.workspace;
        // A restore (or another lifecycle operation) in progress owns the
        // refs; skip the workspace until the next round.
        let Ok(_guard) = d.claim_workspace(&ws.id) else {
            continue;
        };
        let wid = ws.id.clone();
        let still_archived = d
            .store
            .read_async(move |r| r.get_workspace(&wid))
            .await
            .map(|w| w.state == WorkspaceState::Archived)
            .unwrap_or(false);
        if !still_archived {
            continue;
        }
        let (rid, wid) = (ws.repo_id.clone(), ws.id.clone());
        let (repo, sessions) = d
            .store
            .read_async(move |r| Ok((r.find_repo(&rid)?, r.list_sessions(Some(&wid))?)))
            .await?;
        let Some(repo) = repo else { continue };
        let repo_path = PathBuf::from(&repo.path);
        let wsid = ws.id.clone();
        let session_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
        let removed = blocking(move || -> mx_git::Result<usize> {
            let mut n = 0;
            for sid in &session_ids {
                n +=
                    mx_git::checkpoint::delete_checkpoints(&repo_path, &format!("session-{sid}-"))?;
            }
            n += mx_git::checkpoint::delete_checkpoints(&repo_path, &format!("archive-{wsid}"))?;
            n += mx_git::checkpoint::delete_refs(
                &repo_path,
                &format!("refs/multiplex/archive-heads/{wsid}"),
            )?;
            Ok(n)
        })
        .await?;
        for s in sessions {
            let sid = s.id.clone();
            let _ = d
                .store
                .write_async(move |w| w.delete_checkpoints(&sid))
                .await;
        }
        if removed > 0 {
            tracing::info!(workspace = %ws.id, "pruned {removed} checkpoint ref(s)");
        }
    }
    Ok(())
}
