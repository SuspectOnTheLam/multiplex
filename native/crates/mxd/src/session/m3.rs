//! The session actor's M3 behaviour (owner: chat): usage-limit waits and
//! auto-resume, background tasks, unread, plan hand-off and plan rules,
//! fast mode, linked folders, restart, queue order, the first-message
//! instruction, turn files and turn usage.

use std::sync::Arc;
use std::time::Duration;

use mx_proto::local::{SendMode, SessionSendParams};
use mx_proto::m3::chat::{
    BackgroundTask, BackgroundTaskKind, BackgroundTaskState, UserOrigin, WaitingFor,
};
use mx_proto::m3::lifecycle::WorkspaceSource;
use mx_proto::m3::transcript::{MAX_TURN_FILES, SubagentInfo, TurnFile, TurnFileStatus};
use mx_proto::sidecar::SetPermissionModeParams;
use mx_proto::{
    DiffFile, DiffFileStatus, ErrorReason, EventBody, Interaction, NoticeLevel, PermissionMode,
    Session, TurnOutcome,
};
use mx_store::m3::background_tasks;
use mx_store::m3::turn_usage::TurnUsageRow;
use mx_store::{Queries, SessionPatch};
use serde_json::{Value, json};

use super::{Actor, Ctx, Input, interact};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::m3::chat::{titles, usage};

/// The message an auto-resume sends.
pub const CONTINUE_MESSAGE: &str = "Continue from where you left off.";
/// The message a late plan approval sends.
pub const LATE_APPROVAL_MESSAGE: &str = "Approved. Implement the plan.";
/// Auto-resume waits this long after the reset (override with
/// `MULTIPLEX_INTERNAL_AUTO_RESUME_GRACE_MS` in tests).
pub const AUTO_RESUME_GRACE: Duration = Duration::from_secs(60);
/// Resets further away than this are not waited for automatically.
pub const AUTO_RESUME_MAX_WAIT_MS: i64 = 8 * 3600 * 1000;
/// How long `waitingFor: backgroundTasks` outlives the last task.
pub const TASKS_SETTLE: Duration = Duration::from_secs(2);

fn auto_resume_grace() -> Duration {
    std::env::var("MULTIPLEX_INTERNAL_AUTO_RESUME_GRACE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(AUTO_RESUME_GRACE)
}

/// The turn's changed files, largest first (≤ 50), and whether more changed.
pub fn turn_files(mut files: Vec<DiffFile>) -> (Vec<TurnFile>, bool) {
    files.sort_by(|a, b| {
        (b.additions + b.deletions)
            .cmp(&(a.additions + a.deletions))
            .then(a.path.cmp(&b.path))
    });
    let truncated = files.len() > MAX_TURN_FILES;
    let out = files
        .into_iter()
        .take(MAX_TURN_FILES)
        .map(|f| TurnFile {
            path: f.path,
            status: match f.status {
                DiffFileStatus::Added => TurnFileStatus::Added,
                DiffFileStatus::Deleted => TurnFileStatus::Deleted,
                DiffFileStatus::Modified => TurnFileStatus::Modified,
                DiffFileStatus::Renamed => TurnFileStatus::Renamed,
            },
            additions: f.additions,
            deletions: f.deletions,
        })
        .collect();
    (out, truncated)
}

/// The kind of an SDK task (`task_type`).
pub fn task_kind(task_type: Option<&str>) -> BackgroundTaskKind {
    match task_type {
        Some("local_bash") => BackgroundTaskKind::Shell,
        Some("local_agent") => BackgroundTaskKind::Agent,
        _ => BackgroundTaskKind::Other,
    }
}

/// The extra `<system_instruction>` lines of a first message (§5.7). M4:
/// the org's prompt comes first (org → user → repo, protocols §6.4.3).
pub fn extra_instruction(
    org_general: Option<&str>,
    user_general: Option<&str>,
    repo_general: Option<&str>,
    branch_named: bool,
    source: Option<&WorkspaceSource>,
) -> String {
    let mut out = String::new();
    for text in [org_general, user_general, repo_general]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        out.push_str("\n\n<system_instruction>\n");
        out.push_str(text);
        out.push_str("\n</system_instruction>");
    }
    let mut lines = vec![
        "Only your final message is shown to the user in full; earlier messages may be collapsed."
            .to_owned(),
    ];
    if !branch_named {
        lines.push("Do not rename the branch; Multiplex names it.".to_owned());
    }
    if let Some(WorkspaceSource::Issue {
        key, title, url, ..
    }) = source
    {
        lines.push(format!(
            "This workspace was created for issue {key}: {title} ({url}). Read it before starting."
        ));
    }
    out.push_str("\n\n<system_instruction>\n");
    out.push_str(&lines.join("\n"));
    out.push_str("\n</system_instruction>");
    out
}

/// After a daemon start: re-arm usage-limit waits, and clear waits for
/// background tasks (their agent processes are gone).
pub fn start_waiting(d: &Arc<Daemon>) {
    let d = d.clone();
    tokio::spawn(async move {
        if let Err(e) = super::tabs::normalize_all(&d).await {
            tracing::warn!("could not normalize chat tabs: {}", e.message());
        }
        let sessions = match d.store.read_async(|r| r.list_sessions(None)).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("could not list sessions: {e}");
                return;
            }
        };
        let mut changed = false;
        for s in sessions {
            match s.waiting_for {
                Some(WaitingFor::Usage) => {
                    if let Ok(h) = d.session(&s.id).await {
                        h.post(Input::ArmWaiting);
                    }
                }
                Some(WaitingFor::BackgroundTasks) | None => {
                    let sid = s.id.clone();
                    let waiting = s.waiting_for.is_some();
                    let r = d
                        .store
                        .write_async(move |w| {
                            let now = w.now();
                            let mut n = 0;
                            for mut t in background_tasks::list(w, &sid)? {
                                if t.state == BackgroundTaskState::Running {
                                    t.state = BackgroundTaskState::Stopped;
                                    t.ended_at = Some(now);
                                    background_tasks::upsert(w, &sid, &t)?;
                                    n += 1;
                                }
                            }
                            if n > 0 || waiting {
                                w.update_session(
                                    &sid,
                                    SessionPatch {
                                        waiting_for: Some(None),
                                        ..Default::default()
                                    },
                                )?;
                            }
                            Ok(n > 0 || waiting)
                        })
                        .await;
                    changed |= r.unwrap_or(false);
                }
            }
        }
        if changed {
            d.state_changed();
        }
    });
}

impl Actor {
    async fn session_row(&self) -> ApiResult<Session> {
        let sid = self.id.clone();
        Ok(self
            .d
            .store
            .read_async(move |r| r.get_session(&sid))
            .await?)
    }

    async fn patch(&self, patch: SessionPatch) -> ApiResult<Session> {
        let sid = self.id.clone();
        let s = self
            .d
            .store
            .write_async(move |w| w.update_session(&sid, patch))
            .await?;
        self.d.state_changed();
        Ok(s)
    }

    /// The readable folders of linked workspaces and directories.
    pub(super) async fn linked_dirs(&self, s: &Session) -> Vec<String> {
        let ids = s.linked_workspace_ids.clone();
        let mut out: Vec<String> = Vec::new();
        if !ids.is_empty()
            && let Ok(paths) = self
                .d
                .store
                .read_async(move |r| {
                    Ok(ids
                        .iter()
                        .filter_map(|id| r.find_workspace(id).ok().flatten())
                        .map(|w| w.path)
                        .collect::<Vec<_>>())
                })
                .await
        {
            out.extend(paths);
        }
        out.extend(s.linked_directories.iter().cloned());
        out.retain(|p| std::path::Path::new(p).is_dir());
        out.dedup();
        out
    }

    /// The first message's instruction: the workspace context, the user's
    /// and the repo's general prompts, and the M3 lines (§5.7).
    pub(super) async fn first_message_instruction(&self, ctx: &Ctx) -> String {
        let mut out =
            interact::system_instruction(&ctx.ws.path, &ctx.ws.branch, &ctx.ws.target_branch);
        let user = self
            .d
            .settings()
            .await
            .ok()
            .and_then(|s| s.m3.prompts.general);
        let rid = ctx.ws.repo_id.clone();
        let repo = self
            .d
            .store
            .read_async(move |r| r.get_repo(&rid))
            .await
            .ok()
            .and_then(|r| r.settings.prompts.general)
            // M4 lifecycle: a project workspace's prompts come merged below.
            .filter(|_| ctx.ws.project_id.is_none());
        let org = crate::m4::chat::managed::org_general_prompt(&self.d);
        out.push_str(&extra_instruction(
            org.as_deref(),
            user.as_deref(),
            repo.as_deref(),
            ctx.ws.branch_named,
            ctx.ws.source.as_ref(),
        ));
        // M4 lifecycle: the members of a project workspace and their prompts.
        if ctx.ws.project_id.is_some() {
            out.push_str(
                &crate::m4::lifecycle::project_ws::first_message_lines(&self.d, &ctx.ws).await,
            );
        }
        out
    }

    pub(super) async fn maybe_generate_title(&self, text: &str) {
        if let Ok(s) = self.session_row().await {
            titles::maybe_generate(&self.d, &self.id, s.title_source, text);
        }
    }

    /// The `turn_usage` row of the turn that is ending.
    pub(super) fn turn_usage_row(
        &mut self,
        ctx: &Ctx,
        turn_id: &str,
        cost: Option<f64>,
    ) -> TurnUsageRow {
        let result = self.last_result.take();
        TurnUsageRow {
            session_id: self.id.clone(),
            turn_id: turn_id.to_owned(),
            workspace_id: ctx.ws.id.clone(),
            ts: crate::now_ms(),
            model: self
                .last_model
                .clone()
                .or_else(|| result.as_ref().and_then(usage::result_model)),
            tokens: result
                .as_ref()
                .map(usage::result_tokens)
                .unwrap_or_default(),
            cost_usd: cost.unwrap_or(0.0),
        }
    }

    /// Unread unless a client shows this session in an active app (§5.7).
    pub(super) async fn mark_unread_unless_focused(&self) {
        if self.d.m3.chat.focus.is_focused(&self.id) {
            return;
        }
        if let Err(e) = super::tabs::set_unread(&self.d, &self.id, true).await {
            tracing::warn!(session = %self.id, "could not mark unread: {}", e.message());
        }
    }

    /// After `turn_ended`: usage-limit wait, background-task wait, unread,
    /// and a query restart that waited for the turn.
    pub(super) async fn after_turn(&mut self, outcome: TurnOutcome, error: Option<&str>) {
        let limit = match (outcome, self.limit_reset.take()) {
            (TurnOutcome::Error, Some(reset)) => Some(reset),
            (TurnOutcome::Error, None) => error.and_then(usage::usage_limit_error),
            _ => None,
        };
        if let Some(reset) = limit {
            let reset = match reset {
                Some(r) => Some(r),
                None => {
                    let l = usage::get(&self.d).await;
                    [l.five_hour, l.seven_day, l.seven_day_opus]
                        .into_iter()
                        .flatten()
                        .filter(|w| w.status == mx_proto::m3::chat::UsageWindowStatus::Rejected)
                        .filter_map(|w| w.resets_at)
                        .max()
                }
            };
            let r = self
                .patch(SessionPatch {
                    waiting_for: Some(Some(WaitingFor::Usage)),
                    usage_resets_at: Some(reset),
                    queue_paused: Some(true),
                    ..Default::default()
                })
                .await;
            if let Err(e) = r {
                tracing::error!(session = %self.id, "could not record the usage wait: {}", e.message());
            }
            self.notice(
                NoticeLevel::Warning,
                "Usage limit reached",
                Some(
                    "The agent paused until your plan's usage limit resets. Queued messages wait too."
                        .to_owned(),
                ),
            )
            .await;
            self.arm_waiting().await;
        } else if self.running_tasks().await > 0 {
            let _ = self
                .patch(SessionPatch {
                    waiting_for: Some(Some(WaitingFor::BackgroundTasks)),
                    ..Default::default()
                })
                .await;
        }
        if outcome != TurnOutcome::Interrupted {
            self.mark_unread_unless_focused().await;
        }
        if self.restart_pending {
            self.restart_when_safe().await;
        }
    }

    /// Applies a pending query restart once nothing would be lost: the
    /// session is idle and no background task (a dev server, a watcher) is
    /// running in the agent process. Otherwise the restart stays pending; the
    /// end of a turn and the settling of background tasks retry it.
    pub(super) async fn restart_when_safe(&mut self) {
        if self.started.is_none() {
            self.restart_pending = false;
            return;
        }
        if self.is_idle() && self.running_tasks().await == 0 {
            self.stop_query().await;
        } else {
            self.restart_pending = true;
        }
    }

    // ---- usage limits -------------------------------------------------------------

    pub(super) async fn on_rate_limit(&mut self, msg: &Value) {
        usage::on_rate_limit_event(&self.d, msg).await;
        if msg
            .pointer("/rate_limit_info/status")
            .and_then(Value::as_str)
            == Some("rejected")
            && self.turn.is_some()
        {
            self.limit_reset = Some(usage::rejected_reset(msg));
        }
    }

    pub(super) async fn clear_usage_wait(&mut self) {
        let Ok(s) = self.session_row().await else {
            return;
        };
        if s.waiting_for != Some(WaitingFor::Usage) {
            return;
        }
        self.auto_resume_epoch += 1;
        if let Err(e) = self
            .patch(SessionPatch {
                waiting_for: Some(None),
                usage_resets_at: Some(None),
                queue_paused: Some(false),
                ..Default::default()
            })
            .await
        {
            tracing::warn!(session = %self.id, "could not clear the usage wait: {}", e.message());
        }
    }

    /// Schedules (or cancels) the auto-resume of a usage-limit wait.
    pub(super) async fn arm_waiting(&mut self) {
        self.auto_resume_epoch += 1;
        let Ok(s) = self.session_row().await else {
            return;
        };
        if s.waiting_for != Some(WaitingFor::Usage) {
            return;
        }
        let setting = self
            .d
            .settings()
            .await
            .map(|st| st.m3.auto_resume_after_usage_limit)
            .unwrap_or(false);
        let Some(reset) = s.usage_resets_at else {
            return;
        };
        let now = crate::now_ms();
        if !s.auto_resume.unwrap_or(setting) || reset - now > AUTO_RESUME_MAX_WAIT_MS {
            return;
        }
        let due = Duration::from_millis((reset - now).max(0) as u64) + auto_resume_grace();
        let (tx, epoch) = (self.tx.clone(), self.auto_resume_epoch);
        tracing::info!(session = %self.id, "auto-resume in {}s", due.as_secs());
        tokio::spawn(async move {
            tokio::time::sleep(due).await;
            if let Some(tx) = tx.upgrade() {
                let _ = tx.send(Input::AutoResume { epoch });
            }
        });
    }

    async fn send_continuation(&mut self, origin: UserOrigin) -> ApiResult<()> {
        self.clear_usage_wait().await;
        self.on_send(SessionSendParams {
            session_id: self.id.clone(),
            text: CONTINUE_MESSAGE.to_owned(),
            client_message_id: format!("resume-{}", crate::new_id()),
            mode: Some(SendMode::Queue),
            attachments: None,
            origin: Some(origin),
        })
        .await
        .map(|_| ())
    }

    pub(super) async fn on_auto_resume(&mut self) {
        let waiting = self
            .session_row()
            .await
            .is_ok_and(|s| s.waiting_for == Some(WaitingFor::Usage));
        if !waiting {
            return;
        }
        if let Err(e) = self.send_continuation(UserOrigin::AutoResume).await {
            tracing::warn!(session = %self.id, "auto-resume failed: {}", e.message());
            self.notice(
                NoticeLevel::Error,
                "Could not resume after the usage limit",
                Some(e.message().to_owned()),
            )
            .await;
        }
    }

    pub(super) async fn on_resume_now(&mut self) -> ApiResult<()> {
        let s = self.session_row().await?;
        if s.waiting_for != Some(WaitingFor::Usage) {
            return Err(ApiError::invalid_state(
                "this chat is not waiting for a usage limit",
            ));
        }
        self.send_continuation(UserOrigin::AutoResume).await
    }

    // ---- background tasks ------------------------------------------------------------

    async fn running_tasks(&self) -> usize {
        let sid = self.id.clone();
        self.d
            .store
            .read_async(move |r| background_tasks::list(r, &sid))
            .await
            .map(|t| {
                t.iter()
                    .filter(|t| t.state == BackgroundTaskState::Running)
                    .count()
            })
            .unwrap_or(0)
    }

    async fn store_task(&self, t: BackgroundTask) {
        let sid = self.id.clone();
        let r = self
            .d
            .store
            .write_async(move |w| {
                background_tasks::upsert(w, &sid, &t)?;
                w.touch_session(&sid)
            })
            .await;
        match r {
            Ok(()) => self.d.state_changed(),
            Err(e) => tracing::warn!(session = %self.id, "could not store a task: {e}"),
        }
    }

    /// SDK `system` messages: `task_started`, `task_updated`,
    /// `task_notification` (protocols §5.4.3 "Background tasks").
    pub(super) async fn on_system_m3(&mut self, msg: &Value) {
        let sub = msg.get("subtype").and_then(Value::as_str).unwrap_or("");
        let s = |k: &str| msg.get(k).and_then(Value::as_str).map(str::to_owned);
        match sub {
            "task_started" => {
                if msg.get("ambient").and_then(Value::as_bool) == Some(true) {
                    return;
                }
                let Some(id) = s("task_id") else { return };
                let task = BackgroundTask {
                    id: id.clone(),
                    kind: task_kind(msg.get("task_type").and_then(Value::as_str)),
                    description: s("description").unwrap_or_else(|| "Background task".to_owned()),
                    state: BackgroundTaskState::Running,
                    started_at: crate::now_ms(),
                    ended_at: None,
                    tool_use_id: s("tool_use_id"),
                    // Present for shell tasks: "View Output" works while the
                    // task runs, not only after it ends.
                    output_file: s("output_file").filter(|p| !p.is_empty()),
                };
                if msg.get("is_backgrounded").and_then(Value::as_bool) == Some(false) {
                    self.fg_tasks.insert(id, task);
                    return;
                }
                self.tasks_epoch += 1;
                self.store_task(task).await;
            }
            "task_updated" => {
                let Some(id) = s("task_id") else { return };
                let output = msg
                    .pointer("/patch/output_file")
                    .or_else(|| msg.get("output_file"))
                    .and_then(Value::as_str)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned);
                if let (Some(path), Some(task)) = (&output, self.fg_tasks.get_mut(&id)) {
                    task.output_file = Some(path.clone());
                }
                if msg
                    .pointer("/patch/is_backgrounded")
                    .and_then(Value::as_bool)
                    == Some(true)
                    && let Some(task) = self.fg_tasks.remove(&id)
                {
                    self.tasks_epoch += 1;
                    self.store_task(task).await;
                } else if let Some(path) = output {
                    let (sid, tid) = (self.id.clone(), id.clone());
                    if let Ok(Some(mut task)) = self
                        .d
                        .store
                        .read_async(move |r| background_tasks::find(r, &sid, &tid))
                        .await
                        && task.output_file.as_deref() != Some(path.as_str())
                    {
                        task.output_file = Some(path);
                        self.store_task(task).await;
                    }
                }
            }
            "task_notification" => {
                let Some(id) = s("task_id") else { return };
                self.fg_tasks.remove(&id);
                let sid = self.id.clone();
                let tid = id.clone();
                let Ok(Some(mut task)) = self
                    .d
                    .store
                    .read_async(move |r| background_tasks::find(r, &sid, &tid))
                    .await
                else {
                    return;
                };
                task.state = match msg.get("status").and_then(Value::as_str) {
                    Some("failed") => BackgroundTaskState::Failed,
                    Some("stopped") => BackgroundTaskState::Stopped,
                    _ => BackgroundTaskState::Completed,
                };
                task.ended_at = Some(crate::now_ms());
                task.output_file = s("output_file")
                    .filter(|p| !p.is_empty())
                    .or(task.output_file);
                self.store_task(task).await;
                if self.running_tasks().await == 0 {
                    self.tasks_epoch += 1;
                    let (tx, epoch) = (self.tx.clone(), self.tasks_epoch);
                    tokio::spawn(async move {
                        tokio::time::sleep(TASKS_SETTLE).await;
                        if let Some(tx) = tx.upgrade() {
                            let _ = tx.send(Input::TasksSettled { epoch });
                        }
                    });
                }
            }
            _ => {}
        }
    }

    pub(super) async fn on_tasks_settled(&mut self) {
        if self.running_tasks().await > 0 {
            return;
        }
        if self
            .session_row()
            .await
            .is_ok_and(|s| s.waiting_for == Some(WaitingFor::BackgroundTasks))
        {
            let _ = self
                .patch(SessionPatch {
                    waiting_for: Some(None),
                    ..Default::default()
                })
                .await;
        }
        if self.restart_pending {
            self.restart_when_safe().await;
        }
    }

    /// The agent process ended: its tasks ended with it.
    pub(super) async fn end_running_tasks(&mut self) {
        self.fg_tasks.clear();
        self.tasks_epoch += 1;
        let sid = self.id.clone();
        let r = self
            .d
            .store
            .write_async(move |w| {
                let now = w.now();
                let mut changed = false;
                for mut t in background_tasks::list(w, &sid)? {
                    if t.state == BackgroundTaskState::Running {
                        t.state = BackgroundTaskState::Stopped;
                        t.ended_at = Some(now);
                        background_tasks::upsert(w, &sid, &t)?;
                        changed = true;
                    }
                }
                let s = w.get_session(&sid)?;
                if s.waiting_for == Some(WaitingFor::BackgroundTasks) {
                    w.update_session(
                        &sid,
                        SessionPatch {
                            waiting_for: Some(None),
                            ..Default::default()
                        },
                    )?;
                    changed = true;
                } else if changed {
                    w.touch_session(&sid)?;
                }
                Ok(changed)
            })
            .await;
        if let Ok(true) = r {
            self.d.state_changed();
        }
    }

    pub(super) async fn on_stop_task(&mut self, task_id: String) -> ApiResult<()> {
        let (sid, tid) = (self.id.clone(), task_id.clone());
        let task = self
            .d
            .store
            .read_async(move |r| background_tasks::find(r, &sid, &tid))
            .await?
            .ok_or_else(|| ApiError::not_found(format!("background task {task_id} not found")))?;
        if task.state != BackgroundTaskState::Running {
            return Err(ApiError::invalid_state("the task is not running"));
        }
        let stopped = match self.started {
            Some(generation) => self
                .d
                .sidecar
                .request_on(
                    generation,
                    "session.stopTask",
                    &json!({"sessionId": self.id, "taskId": task_id}),
                    Duration::from_secs(20),
                )
                .await?
                .get("stopped")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            None => false,
        };
        // Without a live agent (or when the CLI no longer knows it), the
        // task is gone already.
        if !stopped || self.started.is_none() {
            let mut t = task;
            t.state = BackgroundTaskState::Stopped;
            t.ended_at = Some(crate::now_ms());
            self.store_task(t).await;
        }
        Ok(())
    }

    // ---- interactions -----------------------------------------------------------------

    /// Remembers tool calls: which subagent each runs under, and the Task
    /// calls' descriptions.
    pub(super) fn note_assistant(&mut self, msg: &Value, top_level: bool) {
        let parent = msg
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if top_level && let Some(m) = msg.pointer("/message/model").and_then(Value::as_str) {
            self.last_model = Some(m.to_owned());
        }
        let Some(blocks) = msg.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        for b in blocks {
            if b.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let Some(id) = b.get("id").and_then(Value::as_str) else {
                continue;
            };
            if let Some(p) = &parent {
                self.tool_parents.insert(id.to_owned(), p.clone());
            }
            if matches!(
                b.get("name").and_then(Value::as_str),
                Some("Task" | "Agent")
            ) {
                let input = b.get("input");
                let field = |k: &str| {
                    input
                        .and_then(|i| i.get(k))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                };
                self.task_calls.insert(
                    id.to_owned(),
                    (field("description"), field("subagent_type")),
                );
            }
        }
    }

    /// Fills `Interaction.subagent` for a request a subagent made.
    pub(super) fn fill_subagent(&self, interaction: &mut Interaction) {
        if let Interaction::Permission {
            tool_use_id,
            subagent,
            ..
        } = interaction
            && let Some(parent) = self.tool_parents.get(tool_use_id.as_str())
        {
            let (description, agent_type) =
                self.task_calls.get(parent).cloned().unwrap_or_default();
            *subagent = Some(SubagentInfo {
                tool_use_id: parent.clone(),
                description,
                agent_type,
            });
        }
    }

    /// Whether a new plan is approved without asking: the user left plan
    /// mode (to `default` or `acceptEdits`) during this turn and nothing is
    /// queued.
    pub(super) async fn plan_auto_approves(&self) -> bool {
        if !self.plan_left {
            return false;
        }
        let sid = self.id.clone();
        let (mode, queued) = match self
            .d
            .store
            .read_async(move |r| Ok((r.get_session(&sid)?.permission_mode, r.next_queued(&sid)?)))
            .await
        {
            Ok(v) => v,
            Err(_) => return false,
        };
        queued.is_none() && matches!(mode, PermissionMode::Default | PermissionMode::AcceptEdits)
    }

    /// Approving a plan whose ExitPlanMode call already ended: leave plan
    /// mode and tell the agent (a steer, or a new turn when idle).
    pub(super) async fn approve_late_plan(&mut self) -> ApiResult<()> {
        let s = self.session_row().await?;
        // `acceptEdits`, or lower under the org's `maxPermissionMode` (a
        // `plan` limit keeps the chat in plan mode).
        let target = crate::m4::chat::managed::plan_approved_mode(&self.d);
        if s.permission_mode == PermissionMode::Plan && target != PermissionMode::Plan {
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
            self.patch(SessionPatch {
                permission_mode: Some(target),
                ..Default::default()
            })
            .await?;
        }
        self.on_send(SessionSendParams {
            session_id: self.id.clone(),
            text: LATE_APPROVAL_MESSAGE.to_owned(),
            client_message_id: format!("approve-{}", crate::new_id()),
            mode: Some(SendMode::Steer),
            attachments: None,
            origin: None,
        })
        .await
        .map(|_| ())
    }

    /// `handOffPlan`: a new tab in `acceptEdits` implements the plan.
    pub(super) async fn hand_off(&mut self, plan_path: String) -> ApiResult<String> {
        let src = self.session_row().await?;
        let new = super::tabs::create_in(
            &self.d,
            &src.workspace_id,
            super::tabs::NewTab {
                title: None,
                model: src.model.clone(),
                effort: src.effort,
                permission_mode: Some(PermissionMode::AcceptEdits),
                fast_mode: src.fast_mode,
                activate: true,
                forked_from: None,
                inherit: false,
                agent: Some(src.agent.clone()),
                strict: false,
            },
        )
        .await?;
        // Both chats get their `system` handOff rows from the items
        // derivation (the resolution and the origin-handOff user message).
        let text = if plan_path.is_empty() {
            "Implement the plan from the previous chat.".to_owned()
        } else {
            format!(
                "Implement the plan in {plan_path}. Read it first, then carry it out step by step."
            )
        };
        let (d, nid) = (self.d.clone(), new.id.clone());
        tokio::spawn(async move {
            if let Err(e) =
                crate::session::send_text(&d, &nid, text, SendMode::Queue, UserOrigin::HandOff)
                    .await
            {
                tracing::warn!(session = %nid, "hand-off message failed: {}", e.message());
            }
        });
        Ok(new.id)
    }

    // ---- other sessions, restart, fast mode, queue -------------------------------------

    pub(super) async fn other_session_working(&self, ws_id: &str) -> bool {
        let wid = ws_id.to_owned();
        let sessions = self
            .d
            .store
            .read_async(move |r| r.list_sessions(Some(&wid)))
            .await
            .unwrap_or_default();
        sessions
            .iter()
            .any(|s| s.id != self.id && super::api::is_working(s.status))
    }

    /// Applies fast mode to the live query; false when it needs a restart.
    pub(super) async fn apply_fast_mode(&mut self, fast: bool) -> bool {
        let Some(generation) = self.started else {
            return true;
        };
        match self
            .d
            .sidecar
            .request_on(
                generation,
                "session.setFastMode",
                &json!({"sessionId": self.id, "fastMode": fast}),
                crate::sidecar::REQUEST_TIMEOUT,
            )
            .await
        {
            Ok(v) => v.get("applied").and_then(Value::as_bool).unwrap_or(false),
            Err(e) => {
                tracing::info!(session = %self.id, "fast mode applies at the next start: {}", e.message());
                false
            }
        }
    }

    pub(super) async fn on_restart(&mut self, force: bool) -> ApiResult<()> {
        if !self.is_idle() {
            if !force {
                return Err(ApiError::kinded(
                    ErrorReason::InvalidState,
                    "working",
                    "the agent is working in this chat; stop it first",
                ));
            }
            self.cancel_pending(mx_store::interactions::INTERRUPT_MESSAGE)
                .await;
            self.stop_query().await;
            if self.turn.is_some() {
                self.end_turn(
                    TurnOutcome::Interrupted,
                    Some("The agent restarted.".to_owned()),
                    None,
                    None,
                )
                .await;
            }
            self.cancelling = false;
        }
        self.stop_query().await;
        Ok(())
    }

    pub(super) async fn on_reorder_queued(&mut self, ids: Vec<String>) -> ApiResult<()> {
        let sid = self.id.clone();
        let r = self
            .d
            .store
            .write_async(move |w| w.reorder_queued(&sid, &ids))
            .await;
        match r {
            Ok(()) => {}
            Err(e) if matches!(e, mx_store::StoreError::InvalidState(_)) => {
                return Err(ApiError::invalid_params(e.to_string()));
            }
            Err(e) => return Err(e.into()),
        }
        self.d.hub.publish(self.topic(), EventBody::Reset);
        self.d.state_changed();
        Ok(())
    }

    pub(super) async fn on_pause_queue(&mut self, paused: bool) -> ApiResult<()> {
        self.patch(SessionPatch {
            queue_paused: Some(paused),
            ..Default::default()
        })
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_sorted_and_capped() {
        let f = |p: &str, a: u32, d: u32| DiffFile {
            path: p.into(),
            old_path: None,
            status: DiffFileStatus::Modified,
            binary: false,
            additions: a,
            deletions: d,
            hunks: vec![],
        };
        let mut files: Vec<DiffFile> = (0..60).map(|i| f(&format!("f{i:02}"), i, 0)).collect();
        files.push(f("big", 500, 3));
        let (out, truncated) = turn_files(files);
        assert!(truncated);
        assert_eq!(out.len(), MAX_TURN_FILES);
        assert_eq!(out[0].path, "big");
        assert_eq!(out[0].status, TurnFileStatus::Modified);
        assert_eq!(out[1].path, "f59");
    }

    #[test]
    fn instruction_lines() {
        let s = extra_instruction(None, Some("Use tabs."), Some("  "), false, None);
        assert!(s.contains("<system_instruction>\nUse tabs.\n</system_instruction>"));
        assert!(s.contains("Only your final message"));
        assert!(s.contains("Do not rename the branch"));
        assert_eq!(s.matches("<system_instruction>").count(), 2);
        let s = extra_instruction(None, None, None, true, None);
        assert!(!s.contains("Do not rename"));
        // M4: org → user → repo.
        let s = extra_instruction(
            Some("Org rule."),
            Some("User rule."),
            Some("Repo rule."),
            true,
            None,
        );
        let (o, u, r) = (
            s.find("Org rule.").unwrap(),
            s.find("User rule.").unwrap(),
            s.find("Repo rule.").unwrap(),
        );
        assert!(o < u && u < r, "{s}");
    }

    #[test]
    fn task_kinds() {
        assert_eq!(task_kind(Some("local_bash")), BackgroundTaskKind::Shell);
        assert_eq!(task_kind(Some("local_agent")), BackgroundTaskKind::Agent);
        assert_eq!(task_kind(None), BackgroundTaskKind::Other);
    }
}
