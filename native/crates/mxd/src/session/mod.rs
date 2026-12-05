//! Session orchestration (§2.8). One actor task per session serializes
//! everything that touches it: client calls, sidecar notifications and
//! sidecar callbacks arrive on one channel, in order.
//!
//! The actor owns the runtime state that is not in SQLite: whether the
//! sidecar query is open, the active turn, pending interactions (with the
//! sidecar's waiting reply), outstanding steers, and the live items builder.

pub mod api;
pub mod interact;
pub mod m3;
pub mod m4;
pub mod tabs;

pub use api::{
    MessageOrigin, SendResult, SessionCreateOpts, any_working, create_tab, send_text, working_count,
};
pub use m3::start_waiting;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mx_proto::local::{
    ContextUsage, SendDelivery, SendMode, SessionResolveParams, SessionSendParams,
    SessionSendResult, SessionSetConfigParams, SlashCommandInfo,
};
use mx_proto::m3::chat::{SessionResolveResult, UserOrigin};
use mx_proto::sidecar::{
    EndReason, PermissionParams, PermissionResult, SessionCommandsResult, SessionStartParams,
    SetEffortParams, SetEffortResult, SetModelParams, SetPermissionModeParams,
    SetPermissionModeResult, SidecarSendParams,
};
use mx_proto::{
    ChatItem, Decision, Effort, ErrorReason, EventBody, FollowUpBehavior, Interaction,
    InteractionKind, InteractionResolution, NoticeLevel, NotifyReason, PermissionMode, ResolvedBy,
    Session, SessionEvent, SessionStatus, Topic, TurnOutcome, UserDelivery, Workspace,
    WorkspaceState,
};
use mx_store::interactions::{INTERRUPT_MESSAGE, daemon_resolver};
use mx_store::{
    CheckpointPhase, ItemsBuilder, NewQueuedMessage, Queries, QueueState, QueuedMessage,
    SessionEventRow, SessionPatch,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use interact::Kind;

/// How long an interrupted turn may take to end before the daemon stops
/// the sidecar session itself.
pub const INTERRUPT_GRACE: Duration = Duration::from_secs(15);
/// How long the daemon waits for the CLI to run an unconsumed steer before
/// it stops holding the queue for it.
pub const UNCONSUMED_TIMEOUT: Duration = Duration::from_secs(60);

/// Event id of a user message's `user_message` event.
pub fn user_event_id(message_id: &str) -> String {
    format!("user:{message_id}")
}

/// Checkpoint id of a turn phase: `session-<sid>-turn-<tid>-<phase>`.
pub fn checkpoint_id(session_id: &str, turn_id: &str, phase: CheckpointPhase) -> String {
    let p = match phase {
        CheckpointPhase::Start => "start",
        CheckpointPhase::End => "end",
    };
    format!("session-{session_id}-turn-{turn_id}-{p}")
}

type Reply<T> = oneshot::Sender<ApiResult<T>>;

/// Everything a session actor reacts to.
pub enum Input {
    Send {
        params: SessionSendParams,
        reply: Reply<SessionSendResult>,
    },
    CancelQueued {
        message_id: String,
        reply: Reply<()>,
    },
    Interrupt {
        reply: Reply<()>,
    },
    /// `session.setConfig` (M2 and M3 keys).
    SetConfig {
        params: SessionSetConfigParams,
        reply: Reply<Session>,
    },
    /// M2: `session.updateQueued`.
    UpdateQueued {
        message_id: String,
        text: String,
        reply: Reply<()>,
    },
    /// M2: `session.promoteQueued`.
    PromoteQueued {
        message_id: String,
        reply: Reply<SendDelivery>,
    },
    /// M2: `session.contextUsage` from the live agent.
    ContextUsage {
        reply: Reply<ContextUsage>,
    },
    /// M2: the live agent's slash commands (`None` without a live agent).
    Commands {
        reply: Reply<Option<Vec<SlashCommandInfo>>>,
    },
    /// M2 "New Conversation": stop the agent process of an idle session
    /// (its history stays). `INVALID_STATE` while a turn is active.
    StopAgent {
        reply: Reply<()>,
    },
    /// M3 agent: stop the agent process now if idle, else once the current
    /// turn ends (new provider credentials or executable).
    RestartWhenIdle {
        reply: Reply<()>,
    },
    Resolve {
        params: SessionResolveParams,
        by: ResolvedBy,
        reply: Reply<SessionResolveResult>,
    },
    Rollback {
        turn_id: String,
        restore_files: bool,
        reply: Reply<()>,
    },
    /// Stop everything (archive): deny, stop the query, end the turn,
    /// cancel the queue.
    Stop {
        reason: String,
        reply: Reply<()>,
    },
    /// Whether the session is busy (for idle exit).
    IsBusy {
        reply: oneshot::Sender<bool>,
    },
    // ---- M3 (chat) ----
    /// `session.restart`.
    Restart {
        force: bool,
        reply: Reply<()>,
    },
    /// `session.resumeNow`.
    ResumeNow {
        reply: Reply<()>,
    },
    /// `session.stopBackgroundTask`.
    StopTask {
        task_id: String,
        reply: Reply<()>,
    },
    /// `session.reorderQueued`.
    ReorderQueued {
        message_ids: Vec<String>,
        reply: Reply<()>,
    },
    /// `session.pauseQueue`.
    PauseQueue {
        paused: bool,
        reply: Reply<()>,
    },
    /// Re-arms the usage-limit auto-resume (daemon start).
    ArmWaiting,
    // ---- from the sidecar ----
    Message {
        generation: u64,
        message: Value,
    },
    Ended {
        generation: u64,
        reason: EndReason,
        error: Option<String>,
    },
    SteerReceipt {
        generation: u64,
        message_id: String,
    },
    SteerUnconsumed {
        generation: u64,
        message_id: String,
    },
    Permission {
        generation: u64,
        interaction_id: String,
        params: PermissionParams,
        reply: oneshot::Sender<PermissionResult>,
    },
    CancelInteraction {
        interaction_id: String,
    },
    ToolGate {
        generation: u64,
        reply: oneshot::Sender<()>,
    },
    SidecarDown {
        generation: u64,
        error: String,
    },
    // ---- timers ----
    InterruptTimeout {
        turn_id: String,
    },
    UnconsumedTimeout {
        epoch: u64,
    },
    /// The usage limit's auto-resume is due.
    AutoResume {
        epoch: u64,
    },
    /// Background tasks reached 0 a while ago.
    TasksSettled {
        epoch: u64,
    },
}

/// A handle to a session's actor.
#[derive(Clone)]
pub struct SessionHandle {
    pub id: String,
    tx: mpsc::UnboundedSender<Input>,
}

impl SessionHandle {
    /// Spawns the actor of an existing session.
    pub fn spawn(d: Arc<Daemon>, id: String) -> SessionHandle {
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = SessionHandle {
            id: id.clone(),
            tx: tx.clone(),
        };
        // The actor keeps only a weak sender (for its timers): it ends when
        // the daemon forgets the session (deleted).
        tokio::spawn(run(d, id, tx.downgrade(), rx));
        handle
    }

    /// Posts an input without waiting. False when the actor is gone.
    pub fn post(&self, input: Input) -> bool {
        self.tx.send(input).is_ok()
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    async fn call<T>(&self, make: impl FnOnce(Reply<T>) -> Input) -> ApiResult<T> {
        let (tx, rx) = oneshot::channel();
        if !self.post(make(tx)) {
            return Err(ApiError::internal("the session is not running"));
        }
        rx.await
            .map_err(|_| ApiError::internal("the session stopped before answering"))?
    }

    pub async fn send(&self, params: SessionSendParams) -> ApiResult<SessionSendResult> {
        self.call(|reply| Input::Send { params, reply }).await
    }

    pub async fn cancel_queued(&self, message_id: String) -> ApiResult<()> {
        self.call(|reply| Input::CancelQueued { message_id, reply })
            .await
    }

    pub async fn interrupt(&self) -> ApiResult<()> {
        self.call(|reply| Input::Interrupt { reply }).await
    }

    pub async fn set_config(
        &self,
        permission_mode: Option<PermissionMode>,
        model: Option<String>,
        effort: Option<Option<Effort>>,
    ) -> ApiResult<Session> {
        let params = SessionSetConfigParams {
            session_id: self.id.clone(),
            permission_mode,
            model,
            effort,
            fast_mode: None,
            auto_resume: None,
            linked_workspace_ids: None,
            linked_directories: None,
            strict: None,
        };
        self.set_config_m3(params).await
    }

    /// `session.setConfig` with the M3 keys.
    pub async fn set_config_m3(&self, params: SessionSetConfigParams) -> ApiResult<Session> {
        self.call(|reply| Input::SetConfig { params, reply }).await
    }

    pub async fn restart(&self, force: bool) -> ApiResult<()> {
        self.call(|reply| Input::Restart { force, reply }).await
    }

    pub async fn resume_now(&self) -> ApiResult<()> {
        self.call(|reply| Input::ResumeNow { reply }).await
    }

    pub async fn stop_task(&self, task_id: String) -> ApiResult<()> {
        self.call(|reply| Input::StopTask { task_id, reply }).await
    }

    pub async fn reorder_queued(&self, message_ids: Vec<String>) -> ApiResult<()> {
        self.call(|reply| Input::ReorderQueued { message_ids, reply })
            .await
    }

    pub async fn pause_queue(&self, paused: bool) -> ApiResult<()> {
        self.call(|reply| Input::PauseQueue { paused, reply }).await
    }

    pub async fn update_queued(&self, message_id: String, text: String) -> ApiResult<()> {
        self.call(|reply| Input::UpdateQueued {
            message_id,
            text,
            reply,
        })
        .await
    }

    pub async fn promote_queued(&self, message_id: String) -> ApiResult<SendDelivery> {
        self.call(|reply| Input::PromoteQueued { message_id, reply })
            .await
    }

    pub async fn context_usage(&self) -> ApiResult<ContextUsage> {
        self.call(|reply| Input::ContextUsage { reply }).await
    }

    pub async fn commands(&self) -> ApiResult<Option<Vec<SlashCommandInfo>>> {
        self.call(|reply| Input::Commands { reply }).await
    }

    pub async fn stop_agent(&self) -> ApiResult<()> {
        self.call(|reply| Input::StopAgent { reply }).await
    }

    /// M3 agent: see [`Input::RestartWhenIdle`].
    pub async fn restart_when_idle(&self) -> ApiResult<()> {
        self.call(|reply| Input::RestartWhenIdle { reply }).await
    }

    pub async fn resolve(&self, params: SessionResolveParams, by: ResolvedBy) -> ApiResult<()> {
        self.resolve_m3(params, by).await.map(|_| ())
    }

    /// `session.resolve` with the M3 result (`handedOffSessionId`).
    pub async fn resolve_m3(
        &self,
        params: SessionResolveParams,
        by: ResolvedBy,
    ) -> ApiResult<SessionResolveResult> {
        self.call(|reply| Input::Resolve { params, by, reply })
            .await
    }

    pub async fn rollback(&self, turn_id: String, restore_files: bool) -> ApiResult<()> {
        self.call(|reply| Input::Rollback {
            turn_id,
            restore_files,
            reply,
        })
        .await
    }

    pub async fn stop(&self, reason: impl Into<String>) -> ApiResult<()> {
        let reason = reason.into();
        self.call(|reply| Input::Stop { reason, reply }).await
    }

    pub async fn is_busy(&self) -> bool {
        let (tx, rx) = oneshot::channel();
        if !self.post(Input::IsBusy { reply: tx }) {
            return false;
        }
        rx.await.unwrap_or(false)
    }
}

/// How long a new query waits for the previous query of the session to
/// report `session.ended` (the sidecar gives up on a stop after 5 s).
const PREVIOUS_QUERY_WAIT: Duration = Duration::from_secs(10);

/// Which sidecar query a frame belongs to. §3 frames carry only the
/// sessionId, and a stopped query can still emit frames (a late `result`,
/// its `session.ended`) after the stop returned, when the CLI was slow to
/// exit. Every query emits exactly one `session.ended`, last, and the daemon
/// starts a query only once the sidecar has reported the previous one ended,
/// so in stream order the frames after the k-th `session.ended` belong to
/// query k+1. Counted per sidecar generation (a restart ends everything).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct QueryTracker {
    generation: u64,
    /// Queries started on `generation`.
    started: u64,
    /// `session.ended` frames processed on `generation`, in stream order.
    ended_seen: u64,
}

impl QueryTracker {
    /// `session.ended` frames the sidecar must have sent before another
    /// query may start on `generation`.
    pub fn ends_before_start(&self, generation: u64) -> u64 {
        if generation == self.generation {
            self.started
        } else {
            0
        }
    }

    /// A query was started on `generation`.
    pub fn on_started(&mut self, generation: u64) {
        if generation != self.generation {
            *self = QueryTracker {
                generation,
                ..Default::default()
            };
        }
        self.started += 1;
    }

    /// Whether a frame (message, steer notice, permission, tool gate) read
    /// now on `generation` comes from the latest query started.
    pub fn is_latest(&self, generation: u64) -> bool {
        generation == self.generation && self.started > 0 && self.ended_seen + 1 == self.started
    }

    /// A `session.ended` frame on `generation`: true when it ends the latest
    /// query started (false for one stopped and replaced already).
    pub fn on_ended(&mut self, generation: u64) -> bool {
        let latest = self.is_latest(generation);
        if generation == self.generation {
            // Clamped: the end of a query the daemon never counted (a start
            // that timed out but went through) must not skew the count.
            self.ended_seen = (self.ended_seen + 1).min(self.started);
        }
        latest
    }
}

struct ActiveTurn {
    id: String,
    /// The start checkpoint id ("" when it could not be taken).
    start_checkpoint: String,
    started_at: i64,
    interrupt_requested: bool,
}

struct Pending {
    kind: Kind,
    input: Value,
    suggestions: Vec<Value>,
    reply: Option<oneshot::Sender<PermissionResult>>,
}

/// What the actor needs about its workspace.
#[derive(Clone)]
struct Ctx {
    ws: Workspace,
    repo_path: String,
    allowed_dirs: Vec<String>,
}

struct Actor {
    d: Arc<Daemon>,
    id: String,
    tx: mpsc::WeakUnboundedSender<Input>,
    builder: ItemsBuilder,
    sdk_session_id: Option<String>,
    status: SessionStatus,
    /// The sidecar query is open, on this sidecar generation.
    started: Option<u64>,
    /// Which query the sidecar's frames belong to.
    queries: QueryTracker,
    needs_instruction: bool,
    turn: Option<ActiveTurn>,
    cancelling: bool,
    /// Steers reported unconsumed: the CLI runs them as a turn of its own
    /// (§3.2). The daemon opens that turn when its frames arrive, and holds
    /// the queue until then.
    unconsumed: Vec<String>,
    /// Bumped whenever `unconsumed` gains an entry (for its timeout).
    unconsumed_epoch: u64,
    steers: HashSet<String>,
    pending: HashMap<String, Pending>,
    /// The last `total_cost_usd` of the current query (cumulative per query).
    query_cost: f64,
    /// For a resumed query until its first result: the last `result` of the
    /// earlier run, whose cost the CLI may have restored
    /// ([`interact::resumed_cost_baseline`]).
    resumed_from: Option<Value>,
    /// The query ended with an error; status shows `error` until the next send.
    errored: bool,
    context_tokens: Option<u64>,
    // ---- M3 (chat) ----
    /// Where queued messages came from (`session.send {origin}`), until sent.
    origins: HashMap<String, UserOrigin>,
    /// The current turn's SDK `result` message (for `turn_usage`).
    last_result: Option<Value>,
    /// The model of the latest top-level assistant message.
    last_model: Option<String>,
    /// A change that needs a query restart waits for the session to idle.
    restart_pending: bool,
    /// Bumped to cancel a scheduled auto-resume.
    auto_resume_epoch: u64,
    /// Bumped to cancel a scheduled background-task settle.
    tasks_epoch: u64,
    /// The reset time of a usage window that rejected a request this turn.
    limit_reset: Option<Option<i64>>,
    /// tool_use id → the id of the Task call it runs under (subagents).
    tool_parents: HashMap<String, String>,
    /// Task tool_use id → (description, subagent type).
    task_calls: HashMap<String, (Option<String>, Option<String>)>,
    /// Foreground tasks, kept until they finish or move to the background.
    fg_tasks: HashMap<String, mx_proto::m3::chat::BackgroundTask>,
    /// The user left plan mode during the current turn.
    plan_left: bool,
    // ---- M4 (chat) ----
    /// `Session.compacting` as stored.
    compacting: bool,
    /// A chat forked from another worktree: that worktree's path, until
    /// the first message has told the agent it moved.
    moved_from: Option<String>,
}

async fn run(
    d: Arc<Daemon>,
    id: String,
    tx: mpsc::WeakUnboundedSender<Input>,
    mut rx: mpsc::UnboundedReceiver<Input>,
) {
    let mut actor = match Actor::load(d.clone(), id.clone(), tx).await {
        Ok(a) => a,
        Err(e) => {
            tracing::error!(session = %id, "could not load the session: {}", e.message());
            d.forget_session(&id);
            // Answer whatever arrives so callers don't hang.
            while let Some(input) = rx.recv().await {
                fail_input(input, &e);
            }
            return;
        }
    };
    while let Some(input) = rx.recv().await {
        actor.handle(input).await;
        actor.pump().await;
        actor.sync_status().await;
    }
}

fn fail_input(input: Input, e: &ApiError) {
    match input {
        Input::Send { reply, .. } => {
            let _ = reply.send(Err(e.clone()));
        }
        Input::Resolve { reply, .. } => {
            let _ = reply.send(Err(e.clone()));
        }
        Input::CancelQueued { reply, .. }
        | Input::Interrupt { reply }
        | Input::Rollback { reply, .. }
        | Input::Stop { reply, .. }
        | Input::UpdateQueued { reply, .. }
        | Input::StopAgent { reply }
        | Input::RestartWhenIdle { reply }
        | Input::Restart { reply, .. }
        | Input::ResumeNow { reply }
        | Input::StopTask { reply, .. }
        | Input::ReorderQueued { reply, .. }
        | Input::PauseQueue { reply, .. } => {
            let _ = reply.send(Err(e.clone()));
        }
        Input::PromoteQueued { reply, .. } => {
            let _ = reply.send(Err(e.clone()));
        }
        Input::ContextUsage { reply } => {
            let _ = reply.send(Err(e.clone()));
        }
        Input::Commands { reply } => {
            let _ = reply.send(Err(e.clone()));
        }
        Input::SetConfig { reply, .. } => {
            let _ = reply.send(Err(e.clone()));
        }
        Input::IsBusy { reply } => {
            let _ = reply.send(false);
        }
        Input::Permission { reply, .. } => {
            let _ = reply.send(PermissionResult::deny(e.message().to_owned()));
        }
        Input::ToolGate { reply, .. } => drop(reply),
        _ => {}
    }
}

impl Actor {
    async fn load(
        d: Arc<Daemon>,
        id: String,
        tx: mpsc::WeakUnboundedSender<Input>,
    ) -> ApiResult<Actor> {
        let sid = id.clone();
        let (rec, ws, events) = d
            .store
            .read_async(move |r| {
                let rec = r.get_session_record(&sid)?;
                let ws = r.get_workspace(&rec.session.workspace_id)?;
                let events = r.list_events(&sid, false)?;
                Ok((rec, ws, events))
            })
            .await?;
        Ok(Actor {
            builder: ItemsBuilder::from_events(&events, &ws.path),
            sdk_session_id: rec.session.sdk_session_id.clone(),
            status: rec.session.status,
            context_tokens: rec.session.context_tokens,
            d,
            id,
            tx,
            started: None,
            queries: QueryTracker::default(),
            needs_instruction: false,
            turn: None,
            cancelling: false,
            unconsumed: Vec::new(),
            unconsumed_epoch: 0,
            steers: HashSet::new(),
            pending: HashMap::new(),
            query_cost: 0.0,
            resumed_from: None,
            errored: false,
            origins: HashMap::new(),
            last_result: None,
            last_model: None,
            restart_pending: false,
            auto_resume_epoch: 0,
            tasks_epoch: 0,
            limit_reset: None,
            tool_parents: HashMap::new(),
            task_calls: HashMap::new(),
            fg_tasks: HashMap::new(),
            plan_left: false,
            compacting: rec.session.compacting == Some(true),
            moved_from: None,
        })
    }

    async fn handle(&mut self, input: Input) {
        match input {
            Input::Send { params, reply } => {
                let r = self.on_send(params).await;
                let _ = reply.send(r);
            }
            Input::CancelQueued { message_id, reply } => {
                let r = self.on_cancel_queued(message_id).await;
                let _ = reply.send(r);
            }
            Input::Interrupt { reply } => {
                let r = self.on_interrupt().await;
                let _ = reply.send(r);
            }
            Input::SetConfig { params, reply } => {
                let r = self.on_set_config(params).await;
                let _ = reply.send(r);
            }
            Input::Restart { force, reply } => {
                let r = self.on_restart(force).await;
                let _ = reply.send(r);
            }
            Input::ResumeNow { reply } => {
                let r = self.on_resume_now().await;
                let _ = reply.send(r);
            }
            Input::StopTask { task_id, reply } => {
                let r = self.on_stop_task(task_id).await;
                let _ = reply.send(r);
            }
            Input::ReorderQueued { message_ids, reply } => {
                let r = self.on_reorder_queued(message_ids).await;
                let _ = reply.send(r);
            }
            Input::PauseQueue { paused, reply } => {
                let r = self.on_pause_queue(paused).await;
                let _ = reply.send(r);
            }
            Input::ArmWaiting => self.arm_waiting().await,
            Input::AutoResume { epoch } => {
                if epoch == self.auto_resume_epoch {
                    self.on_auto_resume().await;
                }
            }
            Input::TasksSettled { epoch } => {
                if epoch == self.tasks_epoch {
                    self.on_tasks_settled().await;
                }
            }
            Input::UpdateQueued {
                message_id,
                text,
                reply,
            } => {
                let r = self.on_update_queued(message_id, text).await;
                let _ = reply.send(r);
            }
            Input::PromoteQueued { message_id, reply } => {
                let r = self.on_promote_queued(message_id).await;
                let _ = reply.send(r);
            }
            Input::ContextUsage { reply } => {
                let r = self.on_context_usage().await;
                let _ = reply.send(r);
            }
            Input::Commands { reply } => {
                let r = self.on_commands().await;
                let _ = reply.send(r);
            }
            Input::RestartWhenIdle { reply } => {
                self.restart_when_safe().await;
                let _ = reply.send(Ok(()));
            }
            Input::StopAgent { reply } => {
                let r = if self.is_idle() {
                    self.stop_query().await;
                    Ok(())
                } else {
                    Err(ApiError::invalid_state(
                        "the agent is working in this conversation; stop it first",
                    ))
                };
                let _ = reply.send(r);
            }
            Input::Resolve { params, by, reply } => {
                let r = self.on_resolve(params, by).await;
                let _ = reply.send(r);
            }
            Input::Rollback {
                turn_id,
                restore_files,
                reply,
            } => {
                let r = self.on_rollback(turn_id, restore_files).await;
                let _ = reply.send(r);
            }
            Input::Stop { reason, reply } => {
                let r = self.on_stop(reason).await;
                let _ = reply.send(r);
            }
            Input::IsBusy { reply } => {
                let _ = reply.send(!self.is_idle());
            }
            Input::Message {
                generation,
                message,
            } => {
                if self.is_live(generation) {
                    self.on_message(message).await;
                }
            }
            Input::Ended {
                generation,
                reason,
                error,
            } => {
                // On daemon shutdown the open turn stays open; the next start
                // closes it ("Multiplex restarted"). The end of a query that
                // was stopped (and maybe replaced) already is not news.
                let latest = self.queries.on_ended(generation);
                if latest && self.started == Some(generation) && !self.d.is_shutting_down() {
                    self.on_ended(reason, error).await;
                }
            }
            Input::SteerReceipt {
                generation,
                message_id,
            } => {
                if self.is_live(generation) {
                    self.steers.remove(&message_id);
                }
            }
            Input::SteerUnconsumed {
                generation,
                message_id,
            } => {
                // The CLI keeps the message and runs it as the next turn on
                // its own; the daemon opens that turn's bookkeeping (§3.2).
                if !self.is_live(generation) {
                    return;
                }
                self.steers.remove(&message_id);
                if !self.unconsumed.contains(&message_id) {
                    self.unconsumed.push(message_id);
                    self.unconsumed_epoch += 1;
                    let (tx, epoch) = (self.tx.clone(), self.unconsumed_epoch);
                    tokio::spawn(async move {
                        tokio::time::sleep(UNCONSUMED_TIMEOUT).await;
                        if let Some(tx) = tx.upgrade() {
                            let _ = tx.send(Input::UnconsumedTimeout { epoch });
                        }
                    });
                }
            }
            Input::Permission {
                generation,
                interaction_id,
                params,
                reply,
            } => {
                if !self.is_live(generation) {
                    let _ = reply.send(PermissionResult::deny("The session restarted."));
                    return;
                }
                self.on_permission(interaction_id, params, reply).await;
            }
            Input::CancelInteraction { interaction_id } => {
                // On shutdown the sidecar aborts every open callback; the
                // interaction stays pending and the next start resolves it
                // as "Multiplex restarted" (§2.8), like the open turn.
                if !self.d.is_shutting_down() {
                    self.on_cancel_interaction(interaction_id).await;
                }
            }
            Input::ToolGate { generation, reply } => {
                if self.is_live(generation) && self.turn.is_none() {
                    self.open_turn_self_started().await;
                }
                let _ = reply.send(());
            }
            Input::SidecarDown { generation, error } => {
                if self.started == Some(generation) && !self.d.is_shutting_down() {
                    self.on_ended(EndReason::Error, Some(error)).await;
                }
            }
            Input::UnconsumedTimeout { epoch } => {
                if epoch == self.unconsumed_epoch
                    && self.turn.is_none()
                    && !self.unconsumed.is_empty()
                {
                    tracing::warn!(
                        session = %self.id,
                        "the agent never ran {} unconsumed message(s); releasing the session",
                        self.unconsumed.len()
                    );
                    self.unconsumed.clear();
                }
            }
            Input::InterruptTimeout { turn_id } => {
                if self.turn.as_ref().is_some_and(|t| t.id == turn_id) {
                    tracing::warn!(session = %self.id, "interrupt timed out; stopping the agent");
                    self.stop_query().await;
                    self.end_turn(
                        TurnOutcome::Interrupted,
                        Some("The agent did not stop in time.".to_owned()),
                        None,
                        None,
                    )
                    .await;
                }
            }
        }
    }

    // ---- helpers -------------------------------------------------------------

    async fn ctx(&self) -> ApiResult<Ctx> {
        let sid = self.id.clone();
        self.d
            .store
            .read_async(move |r| {
                let session = r.get_session(&sid)?;
                let ws = r.get_workspace(&session.workspace_id)?;
                let repo = r.get_repo(&ws.repo_id)?;
                Ok(Ctx {
                    ws,
                    repo_path: repo.path,
                    allowed_dirs: repo.settings.allowed_dirs,
                })
            })
            .await
            .map_err(Into::into)
    }

    /// Whether a frame read on `generation` belongs to the open query (not
    /// to one the daemon stopped, whose late frames are dropped).
    fn is_live(&self, generation: u64) -> bool {
        self.started == Some(generation) && self.queries.is_latest(generation)
    }

    fn topic(&self) -> Topic {
        Topic::session(self.id.clone())
    }

    /// Applies stored rows to the live items and tells subscribers.
    fn feed(&mut self, rows: impl IntoIterator<Item = SessionEventRow>) {
        for row in rows {
            let delta = self.builder.push(&row);
            if let Some(body) = delta.to_event_body() {
                self.d.hub.publish(self.topic(), body);
            }
        }
    }

    fn publish_queue(&self, msg: &QueuedMessage) {
        if let Some(body) = mx_store::queue_delta(msg).to_event_body() {
            self.d.hub.publish(self.topic(), body);
        }
    }

    fn is_idle(&self) -> bool {
        self.turn.is_none()
            && self.pending.is_empty()
            && !self.cancelling
            && self.unconsumed.is_empty()
    }

    fn can_steer(&self) -> bool {
        self.turn.is_some() && !self.cancelling && self.pending.is_empty() && self.started.is_some()
    }

    fn desired_status(&self) -> SessionStatus {
        if self.cancelling {
            return SessionStatus::Cancelling;
        }
        if let Some(kind) = self.latest_pending_kind() {
            return match kind {
                Kind::Permission => SessionStatus::NeedsPermission,
                Kind::Question => SessionStatus::NeedsAnswer,
                Kind::Plan => SessionStatus::NeedsPlanReview,
            };
        }
        if self.turn.is_some() || !self.unconsumed.is_empty() {
            return SessionStatus::Working;
        }
        if self.errored {
            SessionStatus::Error
        } else {
            SessionStatus::Idle
        }
    }

    fn latest_pending_kind(&self) -> Option<Kind> {
        // Interaction ids are UUIDv7 (time-ordered): the largest is the newest.
        self.pending
            .iter()
            .max_by(|a, b| a.0.cmp(b.0))
            .map(|(_, p)| p.kind)
    }

    async fn sync_status(&mut self) {
        let want = self.desired_status();
        if want == self.status {
            return;
        }
        let sid = self.id.clone();
        let r = self
            .d
            .store
            .write_async(move |w| {
                w.update_session(
                    &sid,
                    SessionPatch {
                        status: Some(want),
                        ..Default::default()
                    },
                )
            })
            .await;
        match r {
            Ok(_) => {
                self.status = want;
                self.d.state_changed();
            }
            Err(e) => tracing::error!(session = %self.id, "could not update status: {e}"),
        }
    }

    fn notify(
        &self,
        ctx: &Ctx,
        reason: NotifyReason,
        body: String,
        interaction: Option<InteractionKind>,
    ) {
        crate::m3::toast::notify_with(
            &self.d,
            &ctx.ws.id,
            Some(&self.id),
            reason,
            ctx.ws.title.clone(),
            Some(body),
            interaction,
        );
    }

    async fn append(&mut self, event: SessionEvent) -> ApiResult<()> {
        let sid = self.id.clone();
        let row = self
            .d
            .store
            .write_async(move |w| w.append_new_event(&sid, &event))
            .await?;
        self.feed([row]);
        Ok(())
    }

    async fn notice(&mut self, level: NoticeLevel, title: &str, text: Option<String>) {
        let ev = SessionEvent::Notice {
            level,
            title: title.to_owned(),
            text,
        };
        if let Err(e) = self.append(ev).await {
            tracing::error!(session = %self.id, "could not add a notice: {}", e.message());
        }
    }

    // ---- sidecar query ----------------------------------------------------------

    /// Opens the sidecar query for this session if it is not open on the
    /// running sidecar (resuming, or forking after a rollback).
    async fn ensure_started(&mut self, ctx: &Ctx) -> ApiResult<()> {
        // M3 F8: an updated mx-agent replaces the running sidecar first.
        if self.started.is_none() {
            self.d.replace_outdated_sidecar(&self.id).await;
        }
        let conn = self.d.sidecar.ensure().await?;
        if self.started == Some(conn.generation) {
            return Ok(());
        }
        // A query that was stopped but has not ended yet (the CLI was slow
        // to exit) could still emit frames; starting another one now would
        // mix them up. Wait for its `session.ended` first.
        let needed = self.queries.ends_before_start(conn.generation);
        if !conn.wait_ended(&self.id, needed, PREVIOUS_QUERY_WAIT).await {
            tracing::warn!(session = %self.id, "the previous query has not ended; not starting another");
            return Err(ApiError::agent_unavailable(
                "The agent's previous run is still stopping. Try again in a moment.",
            ));
        }
        let conn = self.d.sidecar.ensure().await?;
        if self.started == Some(conn.generation) {
            return Ok(());
        }
        let sid = self.id.clone();
        let rec = self
            .d
            .store
            .read_async(move |r| r.get_session_record(&sid))
            .await?;
        let settings = self.d.settings().await?;
        let (resume, resume_session_at, fork_session) =
            match (rec.session.sdk_session_id.clone(), rec.resume_at.clone()) {
                (Some(sdk), Some(at)) => (Some(sdk), Some(at), Some(true)),
                (Some(sdk), None) => (Some(sdk), None, None),
                (None, _) => (None, None, None),
            };
        // M4 agent: the harness's model (Codex never gets a Claude id).
        let model = crate::m4::agent::model_for(
            &self.d,
            &rec.session.agent,
            rec.session.model.clone(),
            &settings,
        );
        let mut roots = vec![ctx.ws.path.clone()];
        let extra: Vec<String> = ctx
            .allowed_dirs
            .iter()
            .map(|d| crate::paths::expand_home(d))
            .filter(|p| p.is_absolute())
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        roots.extend(extra.iter().cloned());
        // M3 `linkWorkspaces`: linked worktrees and folders are readable,
        // never write roots (protocols §5.7).
        let mut extra = extra;
        for dir in self.linked_dirs(&rec.session).await {
            if !extra.contains(&dir) && !roots.contains(&dir) {
                extra.push(dir);
            }
        }
        // M3: the layered environment, agent's extras and the provider env
        // (protocols §5.7 "Session start").
        let rid = ctx.ws.repo_id.clone();
        let repo = self.d.store.read_async(move |r| r.get_repo(&rid)).await?;
        let mut env = crate::scriptenv::layered_env(
            &self.d,
            &ctx.ws,
            &repo,
            &crate::scriptenv::ScriptExtras {
                session_id: Some(self.id.clone()),
            },
        )
        .await?;
        // M4: the org's most permissive mode applies from the first query.
        let permission_mode = self.clamp_mode(rec.session.permission_mode);
        let extras = crate::m3::agent::session_extras(
            &self.d,
            &crate::m3::agent::SessionCtx {
                session_id: self.id.clone(),
                workspace: ctx.ws.clone(),
                repo_id: repo.id.clone(),
                repo_path: ctx.repo_path.clone(),
                permission_mode,
                resuming: resume.is_some(),
                agent: rec.session.agent.clone(),
            },
        )
        .await;
        env.extend(extras.env);
        env.extend(crate::m3::agent::provider_env(&self.d).await);
        // M4 foundation: the harness (agent's `harness_for`; `None` = Claude).
        let harness = crate::m4::agent::harness_for(&self.d, &rec.session)?;
        let agent = (!rec.session.agent.is_claude()).then(|| rec.session.agent.clone());
        let moved_from = self.moved_from(&rec, ctx).await;
        let params = SessionStartParams {
            session_id: self.id.clone(),
            cwd: ctx.ws.path.clone(),
            permission_mode,
            model,
            effort: rec.session.effort,
            resume: resume.clone(),
            resume_session_at,
            fork_session,
            additional_directories: extra,
            allowed_write_roots: roots,
            system_prompt_append: extras.system_prompt_append,
            env,
            mcp_servers: extras.mcp_servers,
            multiplex_tools: extras.multiplex_tools,
            plugins: extras.plugins,
            fast_mode: rec.session.fast_mode,
            output_style: extras.output_style,
            chrome: extras.chrome,
            agent,
            harness,
        };
        conn.request("session.start", &params, crate::sidecar::REQUEST_TIMEOUT)
            .await?;
        self.queries.on_started(conn.generation);
        self.started = Some(conn.generation);
        self.needs_instruction = resume.is_none() || moved_from.is_some();
        self.moved_from = moved_from;
        self.restart_pending = false;
        self.query_cost = 0.0;
        self.resumed_from = None;
        if resume.is_some() {
            let sid = self.id.clone();
            match self
                .d
                .store
                .read_async(move |r| r.last_result_message(&sid))
                .await
            {
                Ok(prev) => self.resumed_from = prev,
                Err(e) => {
                    tracing::warn!(session = %self.id, "could not read the last result: {}", e)
                }
            }
        }
        Ok(())
    }

    /// Closes the sidecar query (best effort).
    async fn stop_query(&mut self) {
        if let Some(generation) = self.started.take() {
            let _ = self
                .d
                .sidecar
                .request_on(
                    generation,
                    "session.stop",
                    &json!({"sessionId": self.id}),
                    Duration::from_secs(10),
                )
                .await;
        }
        self.steers.clear();
        self.unconsumed.clear();
        self.restart_pending = false;
        // The agent process took its background tasks with it.
        self.end_running_tasks().await;
    }

    // ---- turns -------------------------------------------------------------------

    /// Starts a turn with a message that is `sending` in the queue: start
    /// checkpoint, `user_message` + `turn_started`, then the sidecar send
    /// (§2.8 turn start). On failure before anything was sent the message is
    /// put back (`requeue`) or cancelled.
    async fn start_turn(&mut self, msg: QueuedMessage, direct: bool) -> ApiResult<()> {
        let ctx = match self.ctx().await {
            Ok(c) => c,
            Err(e) => {
                self.give_back(&msg, direct).await;
                return Err(e);
            }
        };
        if let Err(e) = self.ensure_started(&ctx).await {
            self.give_back(&msg, direct).await;
            return Err(e);
        }
        let turn_id = crate::new_id();
        let start_cp = match self
            .checkpoint(&ctx, &turn_id, CheckpointPhase::Start)
            .await
        {
            Ok(cp) => cp,
            Err(e) => {
                self.give_back(&msg, direct).await;
                return Err(e);
            }
        };
        let sid = self.id.clone();
        let m = msg.clone();
        let tid = turn_id.clone();
        let cp = start_cp.clone();
        let origin = self
            .origins
            .remove(&msg.id)
            .filter(|o| *o != UserOrigin::User);
        let rows = self
            .d
            .store
            .write_async(move |w| {
                let now = w.now();
                let mut rows = Vec::new();
                // The prompt directly before turn_started, nothing between.
                if let Some(r) = w.append_event(
                    &sid,
                    &user_event_id(&m.id),
                    &SessionEvent::UserMessage {
                        message_id: m.id.clone(),
                        text: m.text.clone(),
                        delivery: UserDelivery::Sent,
                        attachments: m.attachments.clone(),
                        origin,
                    },
                    now,
                )? {
                    rows.push(r);
                }
                rows.push(w.append_new_event(
                    &sid,
                    &SessionEvent::TurnStarted {
                        turn_id: tid,
                        start_checkpoint: cp,
                        message_ids: Vec::new(),
                    },
                )?);
                w.set_queue_state(&m.id, QueueState::Sent)?;
                Ok(rows)
            })
            .await?;
        self.feed(rows);
        self.turn = Some(ActiveTurn {
            id: turn_id,
            start_checkpoint: start_cp,
            started_at: crate::now_ms(),
            interrupt_requested: false,
        });
        self.plan_left = false;
        self.limit_reset = None;
        self.d.state_changed();
        self.sync_status().await;

        // A slash command goes to the agent verbatim; the instruction waits
        // for the next ordinary message (§2.8 M2).
        let slash = crate::m2::commands::is_slash_command(&msg.text) && msg.attachments.is_empty();
        let instruction = if self.needs_instruction && !slash {
            Some(match self.moved_from.clone() {
                // M4: a fork into another worktree resumes the conversation;
                // the agent learns where it is now.
                Some(old) => format!(
                    "{}\n{}",
                    interact::system_instruction(
                        &ctx.ws.path,
                        &ctx.ws.branch,
                        &ctx.ws.target_branch
                    ),
                    m4::moved_note(&old, &ctx.ws.path)
                ),
                None => self.first_message_instruction(&ctx).await,
            })
        } else {
            None
        };
        if !slash {
            self.maybe_generate_title(&msg.text).await;
        }
        let text = if slash {
            msg.text.trim().to_owned()
        } else {
            interact::agent_text(&msg.text, &msg.attachments, instruction.as_deref())
        };
        let send = SidecarSendParams {
            session_id: self.id.clone(),
            message_id: msg.id.clone(),
            text,
            steer: false,
        };
        let generation = self.started.unwrap_or_default();
        match self
            .d
            .sidecar
            .request_on(
                generation,
                "session.send",
                &send,
                crate::sidecar::REQUEST_TIMEOUT,
            )
            .await
        {
            Ok(_) => {
                if !slash {
                    self.needs_instruction = false;
                    self.moved_from = None;
                }
                Ok(())
            }
            Err(e) => {
                self.end_turn(TurnOutcome::Error, Some(e.message().to_owned()), None, None)
                    .await;
                Err(e)
            }
        }
    }

    /// A message that could not start goes back in line (and the queue
    /// pauses), or is cancelled when it came straight from `session.send`.
    async fn give_back(&mut self, msg: &QueuedMessage, direct: bool) {
        let sid = self.id.clone();
        let id = msg.id.clone();
        let r = self
            .d
            .store
            .write_async(move |w| {
                let m = w.set_queue_state(&id, QueueState::Queued)?;
                if direct {
                    w.set_queue_state(&id, QueueState::Cancelled)
                } else {
                    w.update_session(
                        &sid,
                        SessionPatch {
                            queue_paused: Some(true),
                            ..Default::default()
                        },
                    )?;
                    Ok(m)
                }
            })
            .await;
        match r {
            Ok(m) => {
                if !direct {
                    self.publish_queue(&m);
                }
            }
            Err(e) => tracing::error!(session = %self.id, "could not put a message back: {e}"),
        }
        self.d.state_changed();
    }

    /// A turn the CLI started on its own (an unconsumed steer, or a tool
    /// that hit the gate with no turn open): start checkpoint and
    /// `turn_started`, nothing sent.
    async fn open_turn_self_started(&mut self) {
        let ctx = match self.ctx().await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(session = %self.id, "cannot open a turn: {}", e.message());
                return;
            }
        };
        let turn_id = crate::new_id();
        let start_cp = match self
            .checkpoint(&ctx, &turn_id, CheckpointPhase::Start)
            .await
        {
            Ok(cp) => cp,
            Err(e) => {
                tracing::warn!(session = %self.id, "start checkpoint failed: {}", e.message());
                String::new()
            }
        };
        // Every message the CLI still owes a turn for runs in this turn or a
        // later one, all of which a rollback of this turn reverts: they are
        // this turn's prompt (the steers sit inside the previous turn).
        let ev = SessionEvent::TurnStarted {
            turn_id: turn_id.clone(),
            start_checkpoint: start_cp.clone(),
            message_ids: self.unconsumed.clone(),
        };
        if let Err(e) = self.append(ev).await {
            tracing::error!(session = %self.id, "could not open a turn: {}", e.message());
        }
        self.turn = Some(ActiveTurn {
            id: turn_id,
            start_checkpoint: start_cp,
            started_at: crate::now_ms(),
            interrupt_requested: false,
        });
        self.sync_status().await;
    }

    /// Turn end (§2.8): end checkpoint, stats, `turn_ended`, workspace stats,
    /// status, notification.
    async fn end_turn(
        &mut self,
        outcome: TurnOutcome,
        error: Option<String>,
        cost: Option<f64>,
        context_window: Option<u64>,
    ) {
        let Some(turn) = self.turn.take() else { return };
        self.cancel_pending(interact::TURN_ENDED_MESSAGE).await;
        self.cancelling = false;
        // M4: a compaction never outlives its turn.
        self.set_compacting(false).await;
        let ctx = match self.ctx().await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(session = %self.id, "turn end without context: {}", e.message());
                return;
            }
        };
        let end_cp = if Path::new(&ctx.ws.path).is_dir() {
            match self.checkpoint(&ctx, &turn.id, CheckpointPhase::End).await {
                Ok(cp) => cp,
                Err(e) => {
                    tracing::warn!(session = %self.id, "end checkpoint failed: {}", e.message());
                    String::new()
                }
            }
        } else {
            String::new()
        };
        // M4: every checkpoint root, member paths prefixed.
        let (stats, files, files_truncated) =
            if !turn.start_checkpoint.is_empty() && !end_cp.is_empty() {
                self.turn_diff(&ctx, &turn.start_checkpoint, &end_cp).await
            } else {
                Default::default()
            };
        let duration_ms = (crate::now_ms() - turn.started_at).max(0) as u64;
        let sid = self.id.clone();
        let ev = SessionEvent::TurnEnded {
            turn_id: turn.id.clone(),
            outcome,
            end_checkpoint: end_cp,
            stats,
            duration_ms,
            cost_usd: cost,
            error: error.clone(),
            files,
            files_truncated,
        };
        let usage_row = self.turn_usage_row(&ctx, &turn.id, cost);
        let r = self
            .d
            .store
            .write_async(move |w| {
                let row = w.append_new_event(&sid, &ev)?;
                mx_store::m3::turn_usage::upsert(w, &usage_row)?;
                let s = w.get_session(&sid)?;
                w.update_session(
                    &sid,
                    SessionPatch {
                        cost_usd: cost.map(|c| s.cost_usd + c),
                        context_window: context_window.map(Some),
                        queue_paused: (outcome == TurnOutcome::Error).then_some(true),
                        ..Default::default()
                    },
                )?;
                Ok(row)
            })
            .await;
        match r {
            Ok(row) => self.feed([row]),
            Err(e) => tracing::error!(session = %self.id, "could not end the turn: {e}"),
        }
        self.d.refresh_workspace_stats(&ctx.ws.id).await;
        self.d.state_changed();
        self.after_turn(outcome, error.as_deref()).await;
        // M4 foundation: shared workspaces re-upload their snapshot (team).
        crate::m4::team::on_turn_ended(&self.d, &ctx.ws.id, &self.id).await;
        match outcome {
            // Every notify goes out; clients filter by the notification
            // settings and focus (§2.6 M2).
            TurnOutcome::Success => self.notify(
                &ctx,
                NotifyReason::Finished,
                "The agent finished.".to_owned(),
                None,
            ),
            TurnOutcome::Error => self.notify(
                &ctx,
                NotifyReason::Error,
                error.unwrap_or_else(|| "The turn failed.".to_owned()),
                None,
            ),
            TurnOutcome::Interrupted => {}
        }
        self.sync_status().await;
    }

    /// After every input: release the next queued message when the session
    /// is idle (not while the CLI still owes a turn for an unconsumed steer).
    async fn pump(&mut self) {
        if self.started.is_none() {
            self.unconsumed.clear();
        }
        if !self.is_idle() {
            return;
        }
        let sid = self.id.clone();
        let claimed = self
            .d
            .store
            .write_async(move |w| w.claim_next_queued(&sid))
            .await;
        match claimed {
            Ok(Some(msg)) => {
                if let Err(e) = self.start_turn(msg, false).await {
                    tracing::warn!(session = %self.id, "queued message did not start: {}", e.message());
                    self.notice(
                        NoticeLevel::Error,
                        "A queued message could not start",
                        Some(e.message().to_owned()),
                    )
                    .await;
                }
            }
            Ok(None) => {}
            Err(e) => tracing::error!(session = %self.id, "queue claim failed: {e}"),
        }
    }

    // ---- client calls ------------------------------------------------------------

    async fn on_send(&mut self, p: SessionSendParams) -> ApiResult<SessionSendResult> {
        let attachments = p.attachments.clone().unwrap_or_default();
        if p.text.trim().is_empty() && attachments.is_empty() {
            return Err(ApiError::invalid_params("text must not be empty"));
        }
        if p.client_message_id.is_empty() {
            return Err(ApiError::invalid_params(
                "clientMessageId must not be empty",
            ));
        }
        if !attachments.is_empty() && crate::m2::commands::is_slash_command(&p.text) {
            return Err(ApiError::invalid_params(
                "a slash command can't carry attachments",
            ));
        }
        // Idempotency on clientMessageId.
        let (sid, cid) = (self.id.clone(), p.client_message_id.clone());
        let existing = self
            .d
            .store
            .read_async(move |r| {
                let Some(m) = r.find_queued_by_client_id(&sid, &cid)? else {
                    return Ok(None);
                };
                let ev = r.get_event(&sid, &user_event_id(&m.id))?;
                Ok(Some((m, ev)))
            })
            .await?;
        if let Some((m, ev)) = existing {
            let delivery = match (m.state, ev.map(|e| e.event)) {
                (QueueState::Queued | QueueState::Sending, _) => SendDelivery::Queued,
                (
                    QueueState::Sent,
                    Some(SessionEvent::UserMessage {
                        delivery: UserDelivery::Steer,
                        ..
                    }),
                ) => SendDelivery::Steer,
                (QueueState::Sent, _) => SendDelivery::Started,
                (QueueState::Cancelled, _) => {
                    return Err(ApiError::invalid_state(format!(
                        "message {} was cancelled; send it again with a new clientMessageId",
                        m.id
                    )));
                }
            };
            return Ok(SessionSendResult {
                message_id: m.id,
                delivery,
            });
        }

        let ctx = self.ctx().await?;
        if ctx.ws.state != WorkspaceState::Ready {
            return Err(ApiError::invalid_state(format!(
                "the workspace is {:?}, not ready",
                ctx.ws.state
            )));
        }
        let settings = self.d.settings().await?;
        let mode = match p.mode.unwrap_or_default() {
            SendMode::Auto => match settings.follow_up_behavior {
                FollowUpBehavior::Steer => SendMode::Steer,
                FollowUpBehavior::Queue => SendMode::Queue,
            },
            m => m,
        };
        self.errored = false;
        let origin = p.origin.unwrap_or_default();
        // A message from the user ends a usage-limit wait (it goes now, or
        // waits in the unpaused queue).
        if origin != UserOrigin::AutoResume {
            self.clear_usage_wait().await;
        }
        let new = NewQueuedMessage {
            id: None,
            session_id: self.id.clone(),
            text: p.text.clone(),
            attachments: attachments.clone(),
            client_message_id: Some(p.client_message_id.clone()),
        };

        if self.is_idle() {
            // Fail before persisting anything when the agent is unavailable.
            self.ensure_started(&ctx).await?;
            let sid = self.id.clone();
            let msg = self
                .d
                .store
                .write_async(move |w| {
                    // An explicit send resumes a paused queue (§2.8).
                    if w.get_session_record(&sid)?.queue_paused {
                        w.update_session(
                            &sid,
                            SessionPatch {
                                queue_paused: Some(false),
                                ..Default::default()
                            },
                        )?;
                    }
                    let (m, _) = w.enqueue(new)?;
                    w.set_queue_state(&m.id, QueueState::Sending)
                })
                .await?;
            let id = msg.id.clone();
            self.origins.insert(id.clone(), origin);
            self.start_turn(msg, true).await?;
            return Ok(SessionSendResult {
                message_id: id,
                delivery: SendDelivery::Started,
            });
        }

        if mode == SendMode::Steer && self.can_steer() {
            let message_id = crate::new_id();
            let send = SidecarSendParams {
                session_id: self.id.clone(),
                message_id: message_id.clone(),
                text: interact::agent_text(&p.text, &attachments, None),
                steer: true,
            };
            let generation = self.started.unwrap_or_default();
            match self
                .d
                .sidecar
                .request_on(
                    generation,
                    "session.send",
                    &send,
                    crate::sidecar::REQUEST_TIMEOUT,
                )
                .await
            {
                Ok(_) => {
                    let sid = self.id.clone();
                    let mid = message_id.clone();
                    let mut new = new;
                    new.id = Some(message_id.clone());
                    let row = self
                        .d
                        .store
                        .write_async(move |w| {
                            let (m, _) = w.enqueue(new)?;
                            w.set_queue_state(&m.id, QueueState::Sending)?;
                            let now = w.now();
                            let row = w.append_event(
                                &sid,
                                &user_event_id(&mid),
                                &SessionEvent::UserMessage {
                                    message_id: mid.clone(),
                                    text: m.text.clone(),
                                    delivery: UserDelivery::Steer,
                                    attachments: m.attachments.clone(),
                                    origin: (origin != UserOrigin::User).then_some(origin),
                                },
                                now,
                            )?;
                            w.set_queue_state(&m.id, QueueState::Sent)?;
                            Ok(row)
                        })
                        .await?;
                    self.feed(row);
                    self.steers.insert(message_id.clone());
                    self.d.state_changed();
                    return Ok(SessionSendResult {
                        message_id,
                        delivery: SendDelivery::Steer,
                    });
                }
                Err(e) => {
                    tracing::warn!(session = %self.id, "steer failed, queueing instead: {}", e.message());
                }
            }
        }

        // Queue (also the fallback when no steer is possible).
        let sid = self.id.clone();
        let msg = self
            .d
            .store
            .write_async(move |w| {
                if w.get_session_record(&sid)?.queue_paused {
                    w.update_session(
                        &sid,
                        SessionPatch {
                            queue_paused: Some(false),
                            ..Default::default()
                        },
                    )?;
                }
                Ok(w.enqueue(new)?.0)
            })
            .await?;
        self.origins.insert(msg.id.clone(), origin);
        self.publish_queue(&msg);
        self.d.state_changed();
        self.reject_plans_for_queue().await;
        Ok(SessionSendResult {
            message_id: msg.id,
            delivery: SendDelivery::Queued,
        })
    }

    /// A pending plan is rejected when the user queues a message (§2.8).
    async fn reject_plans_for_queue(&mut self) {
        self.reject_plans_with(interact::PLAN_SUPERSEDED_MESSAGE)
            .await;
    }

    async fn reject_plans_with(&mut self, message: &str) {
        let plans: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, p)| p.kind == Kind::Plan)
            .map(|(id, _)| id.clone())
            .collect();
        for id in plans {
            if let Err(e) = self
                .resolve_internal(
                    &id,
                    Decision::RejectPlan,
                    Some(message.to_owned()),
                    None,
                    daemon_resolver(),
                )
                .await
            {
                tracing::warn!(session = %self.id, "could not reject a plan: {}", e.message());
            }
        }
    }

    async fn on_cancel_queued(&mut self, message_id: String) -> ApiResult<()> {
        let sid = self.id.clone();
        let msg = self
            .d
            .store
            .write_async(move |w| w.cancel_queued(&sid, &message_id))
            .await?;
        self.publish_queue(&msg);
        self.d.state_changed();
        Ok(())
    }

    async fn on_interrupt(&mut self) -> ApiResult<()> {
        let Some(turn) = self.turn.as_mut() else {
            if !self.unconsumed.is_empty()
                && let Some(generation) = self.started
            {
                // The CLI is about to run an unconsumed steer: stop it.
                let _ = self
                    .d
                    .sidecar
                    .request_on(
                        generation,
                        "session.interrupt",
                        &json!({"sessionId": self.id}),
                        Duration::from_secs(10),
                    )
                    .await;
            }
            return Ok(());
        };
        turn.interrupt_requested = true;
        let turn_id = turn.id.clone();
        // 1. cancelling
        self.cancelling = true;
        self.sync_status().await;
        // 2. tell the sidecar
        let told = match self.started {
            Some(generation) => self
                .d
                .sidecar
                .request_on(
                    generation,
                    "session.interrupt",
                    &json!({"sessionId": self.id}),
                    Duration::from_secs(10),
                )
                .await
                .is_ok(),
            None => false,
        };
        // 3. deny pending interactions
        self.cancel_pending(INTERRUPT_MESSAGE).await;
        // 4. the turn ends `interrupted` when its result arrives.
        if told {
            let tx = self.tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(INTERRUPT_GRACE).await;
                if let Some(tx) = tx.upgrade() {
                    let _ = tx.send(Input::InterruptTimeout { turn_id });
                }
            });
        } else {
            self.stop_query().await;
            self.end_turn(TurnOutcome::Interrupted, None, None, None)
                .await;
        }
        Ok(())
    }

    async fn on_set_config(&mut self, p: SessionSetConfigParams) -> ApiResult<Session> {
        let SessionSetConfigParams {
            permission_mode,
            model,
            effort,
            fast_mode,
            auto_resume,
            linked_workspace_ids,
            linked_directories,
            strict,
            ..
        } = p;
        // M4: clamped to the org's most permissive mode (`strict` refuses).
        let permission_mode = match permission_mode {
            Some(m) => Some(crate::m4::chat::managed::clamp(
                &self.d,
                m,
                strict.unwrap_or(false),
            )?),
            None => None,
        };
        let before = {
            let sid = self.id.clone();
            self.d
                .store
                .read_async(move |r| r.get_session(&sid))
                .await?
        };
        if before.permission_mode == PermissionMode::Plan
            && matches!(
                permission_mode,
                Some(PermissionMode::Default | PermissionMode::AcceptEdits)
            )
            && self.turn.is_some()
        {
            self.plan_left = true;
        }
        let mut mode = permission_mode;
        // A new model keeps the effort only if it supports it (§2.5 M2).
        let mut effort = effort;
        if effort.is_none()
            && let Some(m) = model.as_deref().filter(|m| !m.is_empty())
        {
            let sid = self.id.clone();
            let current = self
                .d
                .store
                .read_async(move |r| r.get_session(&sid))
                .await?
                .effort;
            if let Some(e) = current {
                let info = crate::m2::models::cached_info(&self.d, m);
                if !crate::m2::models::effort_survives(info.as_ref(), e) {
                    effort = Some(None);
                }
            }
        }
        if let (Some(m), Some(generation)) = (permission_mode, self.started) {
            let r = self
                .d
                .sidecar
                .request_on(
                    generation,
                    "session.setPermissionMode",
                    &SetPermissionModeParams {
                        session_id: self.id.clone(),
                        mode: m,
                    },
                    crate::sidecar::REQUEST_TIMEOUT,
                )
                .await?;
            if let Ok(r) = serde_json::from_value::<SetPermissionModeResult>(r) {
                mode = Some(r.mode);
            }
        }
        if let (Some(m), Some(generation)) = (model.as_ref(), self.started)
            && !m.is_empty()
        {
            self.d
                .sidecar
                .request_on(
                    generation,
                    "session.setModel",
                    &SetModelParams {
                        session_id: self.id.clone(),
                        model: m.clone(),
                    },
                    crate::sidecar::REQUEST_TIMEOUT,
                )
                .await?;
        }
        if let (Some(e), Some(generation)) = (effort, self.started) {
            // Applied live when the SDK takes it; otherwise it is stored and
            // the next start (resume) applies it.
            let r = self
                .d
                .sidecar
                .request_on(
                    generation,
                    "session.setEffort",
                    &SetEffortParams {
                        session_id: self.id.clone(),
                        effort: e,
                    },
                    crate::sidecar::REQUEST_TIMEOUT,
                )
                .await;
            match r.and_then(|v| Ok(serde_json::from_value::<SetEffortResult>(v)?)) {
                Ok(r) if r.applied => {}
                Ok(_) => tracing::info!(session = %self.id, "effort applies at the next start"),
                Err(e) => {
                    tracing::info!(session = %self.id, "effort not applied live: {}", e.message())
                }
            }
        }
        // M3 fast mode: live when the SDK takes it, else at the next start.
        let mut restart = false;
        if let Some(f) = fast_mode.filter(|f| before.fast_mode.unwrap_or(false) != *f) {
            restart |= !self.apply_fast_mode(f).await;
        }
        let linked_changed = linked_workspace_ids
            .as_ref()
            .is_some_and(|v| *v != before.linked_workspace_ids)
            || linked_directories
                .as_ref()
                .is_some_and(|v| *v != before.linked_directories);
        restart |= linked_changed;
        let sid = self.id.clone();
        let session = self
            .d
            .store
            .write_async(move |w| {
                w.update_session(
                    &sid,
                    SessionPatch {
                        permission_mode: mode,
                        model: model.map(|m| Some(m).filter(|m| !m.is_empty())),
                        effort,
                        fast_mode: fast_mode.map(Some),
                        auto_resume,
                        linked_workspace_ids,
                        linked_directories,
                        ..Default::default()
                    },
                )
            })
            .await?;
        self.d.state_changed();
        if restart && self.started.is_some() {
            // Applied by a query restart once the session is idle and its
            // background tasks have settled (§5.7).
            self.restart_when_safe().await;
        }
        if auto_resume.is_some() {
            self.arm_waiting().await;
        }
        Ok(session)
    }

    async fn on_update_queued(&mut self, message_id: String, text: String) -> ApiResult<()> {
        let sid = self.id.clone();
        let msg = self
            .d
            .store
            .write_async(move |w| w.update_queued_text(&sid, &message_id, &text))
            .await?;
        self.publish_queue(&msg);
        self.d.state_changed();
        Ok(())
    }

    /// "Send now" for a queued message (§2.5 M2): steer it when a steer is
    /// possible, start it when idle, else move it to the front of the line.
    async fn on_promote_queued(&mut self, message_id: String) -> ApiResult<SendDelivery> {
        let (sid, mid) = (self.id.clone(), message_id.clone());
        let msg = self.d.store.read_async(move |r| r.get_queued(&mid)).await?;
        if msg.session_id != sid {
            return Err(ApiError::not_found(format!(
                "queued message {message_id} not found"
            )));
        }
        if msg.state != QueueState::Queued {
            return Err(ApiError::invalid_state(format!(
                "message {message_id} is no longer queued"
            )));
        }
        if self.can_steer() {
            let send = SidecarSendParams {
                session_id: self.id.clone(),
                message_id: msg.id.clone(),
                text: interact::agent_text(&msg.text, &msg.attachments, None),
                steer: true,
            };
            let generation = self.started.unwrap_or_default();
            match self
                .d
                .sidecar
                .request_on(
                    generation,
                    "session.send",
                    &send,
                    crate::sidecar::REQUEST_TIMEOUT,
                )
                .await
            {
                Ok(_) => {
                    let sid = self.id.clone();
                    let m = msg.clone();
                    let row = self
                        .d
                        .store
                        .write_async(move |w| {
                            w.set_queue_state(&m.id, QueueState::Sending)?;
                            let now = w.now();
                            let row = w.append_event(
                                &sid,
                                &user_event_id(&m.id),
                                &SessionEvent::UserMessage {
                                    message_id: m.id.clone(),
                                    text: m.text.clone(),
                                    delivery: UserDelivery::Steer,
                                    attachments: m.attachments.clone(),
                                    origin: None,
                                },
                                now,
                            )?;
                            w.set_queue_state(&m.id, QueueState::Sent)?;
                            Ok(row)
                        })
                        .await?;
                    self.feed(row);
                    self.steers.insert(msg.id.clone());
                    self.clear_usage_wait().await;
                    self.d.state_changed();
                    return Ok(SendDelivery::Steer);
                }
                Err(e) => {
                    tracing::warn!(session = %self.id, "steer failed, moving to the front instead: {}", e.message());
                }
            }
        }
        if self.is_idle() {
            let ctx = self.ctx().await?;
            if ctx.ws.state != WorkspaceState::Ready {
                return Err(ApiError::invalid_state(format!(
                    "the workspace is {:?}, not ready",
                    ctx.ws.state
                )));
            }
            self.ensure_started(&ctx).await?;
            let (sid, mid) = (self.id.clone(), msg.id.clone());
            let claimed = self
                .d
                .store
                .write_async(move |w| {
                    // Send now also resumes a paused queue.
                    w.update_session(
                        &sid,
                        SessionPatch {
                            queue_paused: Some(false),
                            ..Default::default()
                        },
                    )?;
                    w.set_queue_state(&mid, QueueState::Sending)
                })
                .await?;
            self.errored = false;
            // Sending now ends a usage-limit wait (and disarms its timer).
            self.clear_usage_wait().await;
            self.start_turn(claimed, false).await?;
            return Ok(SendDelivery::Started);
        }
        let (sid, mid) = (self.id.clone(), msg.id.clone());
        let moved = self
            .d
            .store
            .write_async(move |w| w.move_queued_to_front(&sid, &mid))
            .await?;
        // Clients re-fetch to see the new order.
        self.publish_queue(&moved);
        self.d.hub.publish(self.topic(), EventBody::Reset);
        self.d.state_changed();
        Ok(SendDelivery::Queued)
    }

    async fn on_context_usage(&mut self) -> ApiResult<ContextUsage> {
        let Some(generation) = self.started else {
            return Err(ApiError::invalid_state(
                "the agent is not running for this session",
            ));
        };
        let v = self
            .d
            .sidecar
            .request_on(
                generation,
                "session.contextUsage",
                &json!({"sessionId": self.id}),
                Duration::from_secs(20),
            )
            .await?;
        Ok(serde_json::from_value(v)?)
    }

    async fn on_commands(&mut self) -> ApiResult<Option<Vec<SlashCommandInfo>>> {
        let Some(generation) = self.started else {
            return Ok(None);
        };
        let r = self
            .d
            .sidecar
            .request_on(
                generation,
                "session.commands",
                &json!({"sessionId": self.id}),
                Duration::from_secs(20),
            )
            .await
            .and_then(|v| Ok(serde_json::from_value::<SessionCommandsResult>(v)?));
        match r {
            Ok(r) => Ok(Some(r.commands)),
            Err(e) => {
                tracing::info!(session = %self.id, "agent commands unavailable: {}", e.message());
                Ok(None)
            }
        }
    }

    async fn on_resolve(
        &mut self,
        p: SessionResolveParams,
        by: ResolvedBy,
    ) -> ApiResult<SessionResolveResult> {
        let (sid, iid) = (self.id.clone(), p.interaction_id.clone());
        let rec = self
            .d
            .store
            .read_async(move |r| r.get_interaction(&iid))
            .await?;
        if rec.session_id != sid {
            return Err(ApiError::not_found(format!(
                "interaction {} not found",
                p.interaction_id
            )));
        }
        let kind = Kind::of(&rec.interaction);
        if !interact::decision_allowed(kind, p.decision) {
            return Err(ApiError::invalid_params(format!(
                "decision {:?} does not apply to a {kind:?} interaction",
                p.decision
            )));
        }
        if p.decision == Decision::Answer && p.answers.as_ref().is_none_or(|a| a.is_empty()) {
            return Err(ApiError::invalid_params("answer needs answers"));
        }
        // M3: approving a plan whose ExitPlanMode call already ended.
        if kind == Kind::Plan
            && p.decision == Decision::ApprovePlan
            && rec.status != mx_proto::InteractionStatus::Pending
            && !self.pending.contains_key(&p.interaction_id)
            && rec
                .resolution
                .as_ref()
                .is_some_and(|r| r.by.client_kind == daemon_resolver().client_kind)
        {
            self.approve_late_plan().await?;
            return Ok(SessionResolveResult::default());
        }
        let plan_path = match &rec.interaction {
            Interaction::Plan { plan_path, .. } => Some(plan_path.clone()),
            _ => None,
        };
        self.resolve_internal(&p.interaction_id, p.decision, p.message, p.answers, by)
            .await?;
        if p.decision == Decision::HandOffPlan {
            let id = self.hand_off(plan_path.unwrap_or_default()).await?;
            return Ok(SessionResolveResult {
                handed_off_session_id: Some(id),
            });
        }
        Ok(SessionResolveResult::default())
    }

    /// Records a resolution (first wins) and answers the sidecar.
    async fn resolve_internal(
        &mut self,
        interaction_id: &str,
        decision: Decision,
        message: Option<String>,
        answers: Option<std::collections::BTreeMap<String, String>>,
        by: ResolvedBy,
    ) -> ApiResult<()> {
        let resolution = InteractionResolution {
            decision,
            message,
            answers,
            by,
            at: crate::now_ms(),
        };
        let (sid, iid, res) = (
            self.id.clone(),
            interaction_id.to_owned(),
            resolution.clone(),
        );
        let (rec, row) = self
            .d
            .store
            .write_async(move |w| w.resolve_interaction(&sid, &iid, &res))
            .await?;
        self.feed([row]);
        let pending = self.pending.remove(interaction_id);
        let mut switch = None;
        if decision == Decision::ApprovePlan {
            let sid = self.id.clone();
            let mode = self
                .d
                .store
                .read_async(move |r| r.get_session(&sid))
                .await
                .map(|s| s.permission_mode)
                .unwrap_or_default();
            // `acceptEdits`, unless the org's `maxPermissionMode` is lower
            // (then `default`, or staying in plan mode).
            let target = crate::m4::chat::managed::plan_approved_mode(&self.d);
            if mode == PermissionMode::Plan {
                switch = Some(target);
            }
            if mode == PermissionMode::Plan && target != PermissionMode::Plan {
                if let Some(generation) = self.started {
                    let _ = self
                        .d
                        .sidecar
                        .request_on(
                            generation,
                            "session.setPermissionMode",
                            &SetPermissionModeParams {
                                session_id: self.id.clone(),
                                mode: target,
                            },
                            crate::sidecar::REQUEST_TIMEOUT,
                        )
                        .await;
                }
                let sid = self.id.clone();
                if let Err(e) = self
                    .d
                    .store
                    .write_async(move |w| {
                        w.update_session(
                            &sid,
                            SessionPatch {
                                permission_mode: Some(target),
                                ..Default::default()
                            },
                        )
                    })
                    .await
                {
                    tracing::error!(session = %self.id, "could not leave plan mode: {e}");
                }
                self.d.state_changed();
            }
        }
        if let Some(mut p) = pending
            && let Some(reply) = p.reply.take()
        {
            let result = if decision == Decision::Answer {
                interact::answer_result(&p.input, &resolution)
            } else {
                interact::permission_result(&rec.interaction, &resolution, &p.suggestions, switch)
            };
            let _ = reply.send(result);
        }
        Ok(())
    }

    /// Denies every pending interaction on the daemon's behalf.
    async fn cancel_pending(&mut self, message: &str) {
        if self.pending.is_empty() {
            // The store may still have rows (e.g. after a sidecar restart).
        }
        let sid = self.id.clone();
        let msg = message.to_owned();
        let r = self
            .d
            .store
            .write_async(move |w| {
                let at = w.now();
                w.cancel_pending_interactions(Some(&sid), &msg, at)
            })
            .await;
        match r {
            Ok(resolved) => self.feed(resolved.into_iter().map(|(_, row)| row)),
            Err(e) => tracing::error!(session = %self.id, "could not cancel interactions: {e}"),
        }
        for (_, mut p) in self.pending.drain() {
            if let Some(reply) = p.reply.take() {
                let _ = reply.send(PermissionResult::deny(message));
            }
        }
    }

    async fn on_rollback(&mut self, turn_id: String, restore_files: bool) -> ApiResult<()> {
        if !self.is_idle() {
            return Err(ApiError::invalid_state(
                "the session is working; interrupt it first",
            ));
        }
        // M4 agent: Codex can't drop the later turns (harnessCantRollback).
        crate::m4::agent::check_rollback_of(&self.d, &self.id).await?;
        let ctx = self.ctx().await?;
        // M3 (protocols §5.7): restoring files would undo another chat's
        // work in progress.
        if restore_files && self.other_session_working(&ctx.ws.id).await {
            return Err(ApiError::kinded(
                ErrorReason::InvalidState,
                "otherSessionWorking",
                "another chat in this workspace is working; wait for it or stop it first",
            ));
        }
        let (sid, tid) = (self.id.clone(), turn_id.clone());
        let start = self
            .d
            .store
            .read_async(move |r| r.find_turn_start(&sid, &tid))
            .await?;
        if start.is_none() {
            return Err(ApiError::not_found(format!("turn {turn_id} not found")));
        }
        let mut moved = Vec::new();
        if restore_files {
            // M4: every checkpoint root (project members).
            moved = self.restore_turn_start(&ctx, &turn_id).await?;
        }
        self.stop_query().await;
        let (sid, tid) = (self.id.clone(), turn_id.clone());
        let session = self
            .d
            .store
            .write_async(move |w| {
                let at = w.now();
                w.revert_turn(&sid, &tid, at)?;
                w.append_new_event(
                    &sid,
                    &SessionEvent::Rollback {
                        to_turn_id: tid.clone(),
                        restored_files: restore_files,
                    },
                )?;
                // Resume at the last surviving assistant message, forking the
                // CLI session; with none left, start fresh.
                let last = w.last_assistant_uuid(&sid)?;
                let patch = match last {
                    Some(uuid) => SessionPatch {
                        resume_at: Some(Some(uuid)),
                        ..Default::default()
                    },
                    None => SessionPatch {
                        resume_at: Some(None),
                        sdk_session_id: Some(None),
                        ..Default::default()
                    },
                };
                w.update_session(&sid, patch)
            })
            .await?;
        self.sdk_session_id = session.sdk_session_id.clone();
        if !moved.is_empty() {
            let list: Vec<String> = moved
                .iter()
                .map(|m| format!("{} → {}", m.path, m.moved_to.display()))
                .collect();
            let ev = SessionEvent::Notice {
                level: NoticeLevel::Warning,
                title: "Some ignored files were moved aside".to_owned(),
                text: Some(list.join("\n")),
            };
            let sid = self.id.clone();
            let _ = self
                .d
                .store
                .write_async(move |w| w.append_new_event(&sid, &ev))
                .await;
        }
        // Rebuild the live items and tell clients to re-fetch.
        let sid = self.id.clone();
        let events = self
            .d
            .store
            .read_async(move |r| r.list_events(&sid, false))
            .await?;
        self.builder = ItemsBuilder::from_events(&events, &ctx.ws.path);
        self.d.hub.publish(self.topic(), EventBody::Reset);
        self.d.refresh_workspace_stats(&ctx.ws.id).await;
        self.d.state_changed();
        Ok(())
    }

    async fn on_stop(&mut self, reason: String) -> ApiResult<()> {
        self.cancel_pending(INTERRUPT_MESSAGE).await;
        self.stop_query().await;
        if self.turn.is_some() {
            self.end_turn(TurnOutcome::Interrupted, Some(reason), None, None)
                .await;
        }
        self.cancelling = false;
        let sid = self.id.clone();
        let cancelled = self
            .d
            .store
            .write_async(move |w| w.cancel_all_queued(&sid))
            .await?;
        if !cancelled.is_empty() {
            self.d.hub.publish(self.topic(), EventBody::Reset);
        }
        self.d.state_changed();
        Ok(())
    }

    // ---- sidecar input -----------------------------------------------------------

    async fn on_message(&mut self, msg: Value) {
        let ty = msg.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "stream_event" {
            return;
        }
        // M3 `usageLimits`: consumed, never stored (protocols §5.8).
        if ty == "rate_limit_event" {
            self.on_rate_limit(&msg).await;
            return;
        }
        if let Some(sdk) = msg.get("session_id").and_then(Value::as_str)
            && !sdk.is_empty()
            && self.sdk_session_id.as_deref() != Some(sdk)
        {
            // A new CLI session id (first start, or the fork after a
            // rollback): remember it; the fork point is consumed.
            let (sid, sdk) = (self.id.clone(), sdk.to_owned());
            let sdk2 = sdk.clone();
            match self
                .d
                .store
                .write_async(move |w| {
                    w.update_session(
                        &sid,
                        SessionPatch {
                            sdk_session_id: Some(Some(sdk2)),
                            resume_at: Some(None),
                            ..Default::default()
                        },
                    )
                })
                .await
            {
                Ok(_) => {
                    self.sdk_session_id = Some(sdk);
                    self.d.state_changed();
                }
                Err(e) => {
                    tracing::error!(session = %self.id, "could not save the SDK session id: {e}")
                }
            }
        }
        let top_level = msg.get("parent_tool_use_id").is_none_or(Value::is_null);
        let opened = (ty == "assistant" || ty == "result") && top_level && self.turn.is_none();
        if opened {
            self.open_turn_self_started().await;
        }
        if (ty == "assistant" || ty == "result") && top_level && !self.unconsumed.is_empty() {
            // Which unconsumed messages this turn ran (the CLI stamps them).
            let stamped: Vec<&str> = msg
                .get("user_message_uuids")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if !stamped.is_empty() {
                self.unconsumed.retain(|m| !stamped.contains(&m.as_str()));
            } else if opened {
                self.unconsumed.remove(0);
            }
        }
        if should_store(&msg) {
            let event_id = msg
                .get("uuid")
                .and_then(Value::as_str)
                .map(|u| format!("sdk:{u}"))
                .unwrap_or_else(crate::new_id);
            let sid = self.id.clone();
            let ev = SessionEvent::Sdk {
                message: msg.clone(),
            };
            match self
                .d
                .store
                .write_async(move |w| {
                    let ts = w.now();
                    w.append_event(&sid, &event_id, &ev, ts)
                })
                .await
            {
                Ok(row) => self.feed(row),
                Err(e) => {
                    tracing::error!(session = %self.id, "could not store an SDK message: {e}")
                }
            }
        }
        if ty == "system" {
            self.on_system_m3(&msg).await;
            self.on_system_m4(&msg).await;
        }
        if ty == "assistant" {
            self.note_assistant(&msg, top_level);
        }
        if ty == "user" && self.turn.is_some() && carries_tool_result(&msg) {
            // A tool finished and may have changed files: let the diff
            // counts follow along mid-turn, not only at turn end.
            if let Ok(ctx) = self.ctx().await {
                self.d.schedule_stats_refresh(&ctx.ws.id);
            }
        }
        if ty == "assistant"
            && top_level
            && let Some(tokens) = interact::context_tokens(&msg)
            && self.context_tokens != Some(tokens)
        {
            self.context_tokens = Some(tokens);
            let sid = self.id.clone();
            if self
                .d
                .store
                .write_async(move |w| {
                    w.update_session(
                        &sid,
                        SessionPatch {
                            context_tokens: Some(Some(tokens)),
                            ..Default::default()
                        },
                    )
                })
                .await
                .is_ok()
            {
                self.d.state_changed();
            }
        }
        if ty == "result" {
            let interrupted = self.turn.as_ref().is_some_and(|t| t.interrupt_requested);
            let (outcome, error) = interact::result_outcome(&msg, interrupted);
            let cost = msg
                .get("total_cost_usd")
                .and_then(Value::as_f64)
                .map(|total| {
                    if let Some(prev) = self.resumed_from.take() {
                        self.query_cost = interact::resumed_cost_baseline(&prev, &msg);
                    }
                    let turn = if total >= self.query_cost {
                        total - self.query_cost
                    } else {
                        total
                    };
                    self.query_cost = total;
                    turn
                });
            let window = interact::context_window(&msg);
            self.last_result = Some(msg.clone());
            self.end_turn(outcome, error, cost, window).await;
        }
    }

    async fn on_ended(&mut self, reason: EndReason, error: Option<String>) {
        self.started = None;
        self.steers.clear();
        self.unconsumed.clear();
        self.restart_pending = false;
        self.end_running_tasks().await;
        let unexpected = reason == EndReason::Error;
        if self.turn.is_some() {
            let outcome = if self.cancelling {
                TurnOutcome::Interrupted
            } else {
                TurnOutcome::Error
            };
            let msg = error
                .clone()
                .unwrap_or_else(|| "The agent stopped unexpectedly.".to_owned());
            self.end_turn(
                outcome,
                (outcome == TurnOutcome::Error).then_some(msg),
                None,
                None,
            )
            .await;
        } else {
            self.cancel_pending(interact::TURN_ENDED_MESSAGE).await;
        }
        self.cancelling = false;
        if unexpected {
            self.errored = true;
            self.notice(
                NoticeLevel::Error,
                "The agent stopped",
                Some(error.unwrap_or_else(|| "The agent process ended unexpectedly.".to_owned())),
            )
            .await;
        }
    }

    async fn on_permission(
        &mut self,
        interaction_id: String,
        p: PermissionParams,
        reply: oneshot::Sender<PermissionResult>,
    ) {
        if self.turn.is_none() {
            self.open_turn_self_started().await;
        }
        if self.cancelling {
            let _ = reply.send(PermissionResult::deny(INTERRUPT_MESSAGE));
            return;
        }
        let ctx = match self.ctx().await {
            Ok(c) => c,
            Err(e) => {
                let _ = reply.send(PermissionResult::deny(e.message().to_owned()));
                return;
            }
        };
        let mut interaction = interact::build_interaction(&p, &ctx.ws.path);
        self.fill_subagent(&mut interaction);
        if let Interaction::Plan { plan, plan_path } = &mut interaction {
            let path = PathBuf::from(&ctx.ws.path);
            let text = plan.clone();
            match blocking(move || interact::write_plan_file(&path, &text)).await {
                Ok(written) => *plan_path = written,
                Err(e) => {
                    tracing::warn!(session = %self.id, "plan file not written: {}", e.message())
                }
            }
        }
        let kind = Kind::of(&interaction);
        // Persisted before it is shown.
        let (sid, iid, inter) = (self.id.clone(), interaction_id.clone(), interaction.clone());
        let created = self
            .d
            .store
            .write_async(move |w| {
                let at = w.now();
                w.create_interaction(&sid, Some(iid), &inter, at)
            })
            .await;
        let row = match created {
            Ok((_, row)) => row,
            Err(e) => {
                tracing::error!(session = %self.id, "could not store an interaction: {e}");
                let _ = reply.send(PermissionResult::deny(
                    "Multiplex could not record this request.",
                ));
                return;
            }
        };
        self.feed([row]);
        self.pending.insert(
            interaction_id.clone(),
            Pending {
                kind,
                input: p.input.clone(),
                suggestions: p.suggestions.clone().unwrap_or_default(),
                reply: Some(reply),
            },
        );
        // M3 plan rules (protocols §5.4.3): a plan raised while the session
        // is no longer in plan mode is approved without asking.
        if kind == Kind::Plan && self.plan_auto_approves().await {
            if let Err(e) = self
                .resolve_internal(
                    &interaction_id,
                    Decision::ApprovePlan,
                    None,
                    None,
                    daemon_resolver(),
                )
                .await
            {
                tracing::warn!(session = %self.id, "could not approve a plan: {}", e.message());
            }
            return;
        }
        let body = match &interaction {
            Interaction::Permission {
                summary, tool_name, ..
            } => {
                format!("{tool_name}: {summary}")
            }
            Interaction::Question { questions } => questions
                .first()
                .map(|q| q.question.clone())
                .unwrap_or_else(|| "The agent has a question.".to_owned()),
            Interaction::Plan { .. } => "A plan is ready for review.".to_owned(),
        };
        let interaction_kind = match kind {
            Kind::Permission => InteractionKind::Permission,
            Kind::Question => InteractionKind::Question,
            Kind::Plan => InteractionKind::Plan,
        };
        if kind == Kind::Plan {
            // A queued message wins over a new plan: reject it before anyone
            // is told about it (no banner, no unread dot).
            let sid = self.id.clone();
            let queued = self
                .d
                .store
                .read_async(move |r| r.next_queued(&sid))
                .await
                .ok()
                .flatten();
            if queued.is_some() {
                self.reject_plans_with(interact::PLAN_QUEUED_MESSAGE).await;
                self.sync_status().await;
                return;
            }
        }
        // M4 team: watchers of a shared workspace hear about it.
        crate::m4::team::on_needs_input(
            &self.d,
            &ctx.ws.id,
            &self.id,
            &interaction_id,
            interaction_kind,
        );
        self.notify(&ctx, NotifyReason::NeedsInput, body, Some(interaction_kind));
        self.mark_unread_unless_focused().await;
        self.sync_status().await;
    }

    async fn on_cancel_interaction(&mut self, interaction_id: String) {
        if !self.pending.contains_key(&interaction_id) {
            return;
        }
        match self
            .resolve_internal(
                &interaction_id,
                Decision::Deny,
                Some(interact::CANCELLED_MESSAGE.to_owned()),
                None,
                daemon_resolver(),
            )
            .await
        {
            Ok(()) => {}
            Err(e) if e.is(ErrorReason::AlreadyResolved) => {}
            Err(e) => tracing::warn!(session = %self.id, "cancel interaction: {}", e.message()),
        }
    }
}

/// Which SDK messages are kept in `session_events` (the ones chat items are
/// derived from): assistant, user and result messages, and compaction
/// boundaries. Per-turn bookkeeping frames (`system/init`, hooks,
/// `command_lifecycle`, rate limits, task progress...) are not stored.
/// Whether an SDK `user` message carries a tool result.
pub fn carries_tool_result(msg: &Value) -> bool {
    msg.pointer("/message/content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        })
}

pub fn should_store(msg: &Value) -> bool {
    match msg.get("type").and_then(Value::as_str) {
        Some("assistant" | "user" | "result") => true,
        Some("system") => {
            matches!(
            msg.get("subtype").and_then(Value::as_str),
            Some(
                "compact_boundary"
                    | "api_retry"
                    | "task_started"
                    | "task_progress"
                    | "task_notification"
            )
        ) // M3 transcript: also compaction `status` messages (items.rs).
            || mx_store::items::stores_system_message(msg)
        }
        _ => false,
    }
}

/// Every item of a session (for the CLI tail and tests).
pub fn items_text(item: &ChatItem) -> String {
    match item {
        ChatItem::User { text, delivery, .. } => format!("[user/{delivery:?}] {text}"),
        ChatItem::Assistant { text, .. } => format!("[assistant] {text}"),
        ChatItem::Thinking { text, .. } => format!("[thinking] {text}"),
        ChatItem::Tool {
            name,
            summary,
            status,
            ..
        } => format!("[tool {name} {status:?}] {summary}"),
        ChatItem::Interaction {
            interaction,
            status,
            ..
        } => {
            let what = match interaction {
                Interaction::Permission {
                    tool_name, summary, ..
                } => {
                    format!("permission {tool_name}: {summary}")
                }
                Interaction::Question { questions } => format!(
                    "question: {}",
                    questions.first().map(|q| q.question.as_str()).unwrap_or("")
                ),
                Interaction::Plan { plan_path, .. } => format!("plan: {plan_path}"),
            };
            format!("[interaction {status:?}] {what}")
        }
        ChatItem::Turn {
            index,
            outcome,
            stats,
            ..
        } => format!(
            "[turn {index} {outcome:?}] {} files, +{} -{}",
            stats.files, stats.additions, stats.deletions
        ),
        ChatItem::Notice { title, text, .. } => match text {
            Some(t) => format!("[notice] {title}: {t}"),
            None => format!("[notice] {title}"),
        },
        ChatItem::Compaction {
            trigger, status, ..
        } => format!("[compaction {trigger:?} {status:?}]"),
        ChatItem::System { event, text, .. } => format!("[system {event:?}] {text}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_sdk_messages() {
        assert!(should_store(&json!({"type": "assistant"})));
        assert!(should_store(&json!({"type": "result"})));
        assert!(should_store(&json!({"type": "user"})));
        assert!(carries_tool_result(
            &json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}})
        ));
        assert!(!carries_tool_result(
            &json!({"type": "user", "message": {"content": "hi"}})
        ));
        assert!(should_store(
            &json!({"type": "system", "subtype": "compact_boundary"})
        ));
        assert!(!should_store(&json!({"type": "system", "subtype": "init"})));
        assert!(!should_store(&json!({"type": "command_lifecycle"})));
        assert!(!should_store(&json!({"type": "rate_limit_event"})));
        assert!(should_store(
            &json!({"type": "system", "subtype": "task_started"})
        ));
        assert!(should_store(
            &json!({"type": "system", "subtype": "api_retry"})
        ));
    }

    #[test]
    fn query_tracker_drops_frames_of_a_stopped_query() {
        let mut q = QueryTracker::default();
        assert!(!q.is_latest(1), "nothing started");
        assert_eq!(q.ends_before_start(1), 0);
        q.on_started(1);
        assert!(q.is_latest(1));
        assert!(!q.is_latest(2), "another sidecar generation");
        // Query 1 is stopped but its session.ended has not been read: the
        // next start must wait for one end.
        assert_eq!(q.ends_before_start(1), 1);
        q.on_started(1);
        // Late frames of query 1 (before its session.ended) are not latest.
        assert!(!q.is_latest(1));
        // Its session.ended does not end query 2.
        assert!(!q.on_ended(1));
        // Query 2's frames are now recognized, and its end is its own.
        assert!(q.is_latest(1));
        assert!(q.on_ended(1));
        assert!(!q.is_latest(1));
        assert_eq!(q.ends_before_start(1), 2);
        // A new sidecar generation starts counting afresh.
        assert_eq!(q.ends_before_start(2), 0);
        q.on_started(2);
        assert!(q.is_latest(2));
        assert!(!q.is_latest(1));
        assert!(!q.on_ended(1), "an old generation's end is ignored");
        assert!(q.is_latest(2));
    }

    #[test]
    fn query_tracker_tolerates_an_uncounted_end() {
        let mut q = QueryTracker::default();
        q.on_started(1);
        assert!(q.on_ended(1));
        // The end of a query whose start timed out (never counted).
        assert!(!q.on_ended(1));
        q.on_started(1);
        assert!(
            q.is_latest(1),
            "the stray end must not make the session deaf"
        );
        assert!(q.on_ended(1));
    }

    #[test]
    fn ids() {
        assert_eq!(
            checkpoint_id("s", "t", CheckpointPhase::Start),
            "session-s-turn-t-start"
        );
        assert_eq!(user_event_id("m"), "user:m");
    }
}
