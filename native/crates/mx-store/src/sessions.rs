//! `sessions`: agent conversations. `queuedCount` is derived from
//! `message_queue`.

use mx_proto::m3::chat::{ForkedFrom, TitleSource, WaitingFor};
use mx_proto::{AgentKind, Effort, PermissionMode, Session, SessionStatus};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::codec::{enum_str, from_json, opt_i64, opt_u64, parse_enum, to_json, u32_col};
use crate::error::{Result, StoreError};
use crate::tx::{Queries, WriteTx};

/// A session plus the columns that are not part of the wire entity.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRecord {
    pub session: Session,
    /// After a rollback: the assistant message uuid the next sidecar start
    /// resumes at (`resume` + `resumeSessionAt` + `forkSession: true`).
    pub resume_at: Option<String>,
    /// The queue pauses after a turn that ended in `error` (§2.8).
    pub queue_paused: bool,
}

/// A session to create (status `idle`, cost 0).
#[derive(Debug, Clone, Default)]
pub struct NewSession {
    /// `None` generates a UUIDv7.
    pub id: Option<String>,
    pub workspace_id: String,
    pub title: String,
    pub permission_mode: PermissionMode,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    /// M3 (default `workspace`).
    pub title_source: TitleSource,
    /// M3.
    pub forked_from: Option<ForkedFrom>,
    /// M3.
    pub fast_mode: Option<bool>,
    /// M3.
    pub linked_workspace_ids: Vec<String>,
    /// M3.
    pub linked_directories: Vec<String>,
    /// M4: the harness (default `claude`).
    pub agent: AgentKind,
}

/// A partial session update. `None` leaves a field unchanged; for optional
/// fields `Some(None)` clears them.
#[derive(Debug, Clone, Default)]
pub struct SessionPatch {
    pub title: Option<String>,
    pub status: Option<SessionStatus>,
    pub permission_mode: Option<PermissionMode>,
    pub model: Option<Option<String>>,
    pub effort: Option<Option<Effort>>,
    pub sdk_session_id: Option<Option<String>>,
    pub cost_usd: Option<f64>,
    pub context_tokens: Option<Option<u64>>,
    pub context_window: Option<Option<u64>>,
    pub resume_at: Option<Option<String>>,
    pub queue_paused: Option<bool>,
    /// M3.
    pub title_source: Option<TitleSource>,
    pub unread: Option<bool>,
    /// M3: `Some(Some(ts))` closes the tab, `Some(None)` reopens it.
    pub closed_at: Option<Option<i64>>,
    pub forked_from: Option<Option<ForkedFrom>>,
    pub fast_mode: Option<Option<bool>>,
    pub auto_resume: Option<Option<bool>>,
    pub waiting_for: Option<Option<WaitingFor>>,
    pub usage_resets_at: Option<Option<i64>>,
    pub linked_workspace_ids: Option<Vec<String>>,
    pub linked_directories: Option<Vec<String>>,
    /// M4 (chat): live compaction state (`Session.compacting`).
    pub compacting: Option<bool>,
}

const COLS: &str = "s.id, s.workspace_id, s.title, s.status, s.permission_mode, s.model,
    s.sdk_session_id, s.cost_usd, s.context_tokens, s.context_window, s.resume_at,
    s.queue_paused, s.created_at, s.updated_at,
    (SELECT COUNT(*) FROM message_queue q WHERE q.session_id = s.id AND q.state = 'queued'),
    s.effort, s.agent, s.title_source, s.unread, s.closed_at, s.forked_from, s.fast_mode,
    s.auto_resume, s.waiting_for, s.usage_resets_at, s.linked_workspace_ids,
    s.linked_directories,
    (SELECT COUNT(*) FROM background_tasks b WHERE b.session_id = s.id AND b.state = 'running'),
    s.compacting";

struct Raw {
    id: String,
    workspace_id: String,
    title: String,
    status: String,
    permission_mode: String,
    model: Option<String>,
    sdk_session_id: Option<String>,
    cost_usd: f64,
    context_tokens: Option<i64>,
    context_window: Option<i64>,
    resume_at: Option<String>,
    queue_paused: bool,
    created_at: i64,
    updated_at: i64,
    queued_count: i64,
    effort: Option<String>,
    agent: String,
    title_source: String,
    unread: bool,
    closed_at: Option<i64>,
    forked_from: Option<String>,
    fast_mode: Option<bool>,
    auto_resume: Option<bool>,
    waiting_for: Option<String>,
    usage_resets_at: Option<i64>,
    linked_workspace_ids: String,
    linked_directories: String,
    background_tasks: i64,
    compacting: bool,
}

fn raw(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: r.get(0)?,
        workspace_id: r.get(1)?,
        title: r.get(2)?,
        status: r.get(3)?,
        permission_mode: r.get(4)?,
        model: r.get(5)?,
        sdk_session_id: r.get(6)?,
        cost_usd: r.get(7)?,
        context_tokens: r.get(8)?,
        context_window: r.get(9)?,
        resume_at: r.get(10)?,
        queue_paused: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        queued_count: r.get(14)?,
        effort: r.get(15)?,
        agent: r.get(16)?,
        title_source: r.get(17)?,
        unread: r.get(18)?,
        closed_at: r.get(19)?,
        forked_from: r.get(20)?,
        fast_mode: r.get(21)?,
        auto_resume: r.get(22)?,
        waiting_for: r.get(23)?,
        usage_resets_at: r.get(24)?,
        linked_workspace_ids: r.get(25)?,
        linked_directories: r.get(26)?,
        background_tasks: r.get(27)?,
        compacting: r.get(28)?,
    })
}

impl Raw {
    fn into_record(self) -> Result<SessionRecord> {
        Ok(SessionRecord {
            session: Session {
                id: self.id,
                workspace_id: self.workspace_id,
                title: self.title,
                status: parse_enum("sessions.status", &self.status)?,
                permission_mode: parse_enum("sessions.permission_mode", &self.permission_mode)?,
                model: self.model,
                effort: self
                    .effort
                    .as_deref()
                    .map(|e| parse_enum("sessions.effort", e))
                    .transpose()?,
                sdk_session_id: self.sdk_session_id,
                cost_usd: self.cost_usd,
                context_tokens: opt_u64(self.context_tokens),
                context_window: opt_u64(self.context_window),
                queued_count: u32_col("queued_count", self.queued_count)?,
                created_at: self.created_at,
                updated_at: self.updated_at,
                agent: AgentKind::parse(&self.agent),
                // Unknown spellings fall back rather than hiding the session.
                title_source: TitleSource::parse(&self.title_source).unwrap_or_default(),
                unread: self.unread,
                closed_at: self.closed_at,
                forked_from: self
                    .forked_from
                    .as_deref()
                    .and_then(|s| from_json("sessions.forked_from", s).ok()),
                fast_mode: self.fast_mode,
                // M4: present only while compacting (M3 payloads unchanged).
                compacting: self.compacting.then_some(true),
                waiting_for: self.waiting_for.as_deref().and_then(WaitingFor::parse),
                usage_resets_at: self.usage_resets_at,
                auto_resume: self.auto_resume,
                background_tasks: u32_col("background_tasks", self.background_tasks)?,
                queue_paused: self.queue_paused,
                linked_workspace_ids: from_json(
                    "sessions.linked_workspace_ids",
                    &self.linked_workspace_ids,
                )
                .unwrap_or_default(),
                linked_directories: from_json(
                    "sessions.linked_directories",
                    &self.linked_directories,
                )
                .unwrap_or_default(),
            },
            resume_at: self.resume_at,
            queue_paused: self.queue_paused,
        })
    }
}

fn query(
    conn: &Connection,
    sql_where: &str,
    p: impl rusqlite::Params,
) -> Result<Vec<SessionRecord>> {
    let sql = format!("SELECT {COLS} FROM sessions s {sql_where}");
    let mut stmt = conn.prepare_cached(&sql)?;
    let raws = stmt
        .query_map(p, raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(Raw::into_record).collect()
}

pub(crate) fn find(conn: &Connection, id: &str) -> Result<Option<SessionRecord>> {
    let sql = format!("SELECT {COLS} FROM sessions s WHERE s.id = ?1");
    conn.query_row(&sql, [id], raw)
        .optional()?
        .map(Raw::into_record)
        .transpose()
}

pub(crate) fn get(conn: &Connection, id: &str) -> Result<SessionRecord> {
    find(conn, id)?.ok_or_else(|| StoreError::not_found("session", id))
}

pub(crate) fn list(conn: &Connection, workspace_id: Option<&str>) -> Result<Vec<SessionRecord>> {
    match workspace_id {
        Some(w) => query(
            conn,
            "WHERE s.workspace_id = ?1 ORDER BY s.created_at, s.id",
            [w],
        ),
        None => query(conn, "ORDER BY s.created_at, s.id", []),
    }
}

pub(crate) fn changed_since(conn: &Connection, since: u64) -> Result<Vec<Session>> {
    Ok(query(
        conn,
        "WHERE s.revision > ?1 ORDER BY s.created_at, s.id",
        [since as i64],
    )?
    .into_iter()
    .map(|r| r.session)
    .collect())
}

impl WriteTx<'_> {
    /// Creates an idle session in a workspace. Does not change the
    /// workspace's `activeSessionId`.
    pub fn create_session(&mut self, new: NewSession) -> Result<Session> {
        self.get_workspace(&new.workspace_id)?;
        let id = new.id.unwrap_or_else(crate::new_id);
        let rev = self.revision()? as i64;
        let now = self.now();
        self.tx
            .execute(
                "INSERT INTO sessions (id, workspace_id, title, status, permission_mode, model,
                    effort, cost_usd, created_at, updated_at, revision, title_source,
                    forked_from, fast_mode, linked_workspace_ids, linked_directories, agent)
                 VALUES (?1, ?2, ?3, 'idle', ?4, ?5, ?6, 0, ?7, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14)",
                params![
                    id,
                    new.workspace_id,
                    new.title,
                    enum_str(&new.permission_mode),
                    new.model,
                    new.effort.map(|e| e.as_str()),
                    now,
                    rev,
                    new.title_source.as_str(),
                    new.forked_from
                        .as_ref()
                        .map(|f| to_json("sessions.forked_from", f))
                        .transpose()?,
                    new.fast_mode,
                    to_json("sessions.linked_workspace_ids", &new.linked_workspace_ids)?,
                    to_json("sessions.linked_directories", &new.linked_directories)?,
                    new.agent.as_str()
                ],
            )
            .map_err(|e| crate::error::map_unique(e, || format!("session {id} already exists")))?;
        self.clear_tombstone("session", &id)?;
        self.get_session(&id)
    }

    /// Applies a partial update, bumps the revision and returns the session.
    pub fn update_session(&mut self, id: &str, patch: SessionPatch) -> Result<Session> {
        let SessionRecord {
            session: mut s,
            mut resume_at,
            mut queue_paused,
        } = get(self.conn(), id)?;
        if let Some(v) = patch.title {
            s.title = v;
        }
        if let Some(v) = patch.status {
            s.status = v;
        }
        if let Some(v) = patch.permission_mode {
            s.permission_mode = v;
        }
        if let Some(v) = patch.model {
            s.model = v;
        }
        if let Some(v) = patch.effort {
            s.effort = v;
        }
        if let Some(v) = patch.sdk_session_id {
            s.sdk_session_id = v;
        }
        if let Some(v) = patch.cost_usd {
            s.cost_usd = v;
        }
        if let Some(v) = patch.context_tokens {
            s.context_tokens = v;
        }
        if let Some(v) = patch.context_window {
            s.context_window = v;
        }
        if let Some(v) = patch.resume_at {
            resume_at = v;
        }
        if let Some(v) = patch.queue_paused {
            queue_paused = v;
        }
        if let Some(v) = patch.title_source {
            s.title_source = v;
        }
        // `Workspace.unread` derives from its open sessions: republish the
        // workspace when either input changes.
        let touches_workspace = patch.unread.is_some_and(|v| v != s.unread)
            || patch.closed_at.is_some_and(|v| v != s.closed_at);
        if let Some(v) = patch.unread {
            s.unread = v;
        }
        if let Some(v) = patch.closed_at {
            s.closed_at = v;
        }
        if let Some(v) = patch.forked_from {
            s.forked_from = v;
        }
        if let Some(v) = patch.fast_mode {
            s.fast_mode = v;
        }
        if let Some(v) = patch.auto_resume {
            s.auto_resume = v;
        }
        if let Some(v) = patch.waiting_for {
            s.waiting_for = v;
        }
        if let Some(v) = patch.usage_resets_at {
            s.usage_resets_at = v;
        }
        if let Some(v) = patch.linked_workspace_ids {
            s.linked_workspace_ids = v;
        }
        if let Some(v) = patch.linked_directories {
            s.linked_directories = v;
        }
        if let Some(v) = patch.compacting {
            s.compacting = v.then_some(true);
        }
        let forked_from = s
            .forked_from
            .as_ref()
            .map(|f| to_json("sessions.forked_from", f))
            .transpose()?;
        let linked_ws = to_json("sessions.linked_workspace_ids", &s.linked_workspace_ids)?;
        let linked_dirs = to_json("sessions.linked_directories", &s.linked_directories)?;
        let rev = self.revision()? as i64;
        let now = self.now();
        self.tx.execute(
            "UPDATE sessions SET title = ?2, status = ?3, permission_mode = ?4, model = ?5,
                sdk_session_id = ?6, cost_usd = ?7, context_tokens = ?8, context_window = ?9,
                resume_at = ?10, queue_paused = ?11, updated_at = ?12, revision = ?13,
                effort = ?14, title_source = ?15, unread = ?16, closed_at = ?17,
                forked_from = ?18, fast_mode = ?19, auto_resume = ?20, waiting_for = ?21,
                usage_resets_at = ?22, linked_workspace_ids = ?23, linked_directories = ?24,
                compacting = ?25
             WHERE id = ?1",
            params![
                id,
                s.title,
                enum_str(&s.status),
                enum_str(&s.permission_mode),
                s.model,
                s.sdk_session_id,
                s.cost_usd,
                opt_i64(s.context_tokens),
                opt_i64(s.context_window),
                resume_at,
                queue_paused,
                now,
                rev,
                s.effort.map(|e| e.as_str()),
                s.title_source.as_str(),
                s.unread,
                s.closed_at,
                forked_from,
                s.fast_mode,
                s.auto_resume,
                s.waiting_for.map(|w| w.as_str()),
                s.usage_resets_at,
                linked_ws,
                linked_dirs,
                s.compacting == Some(true)
            ],
        )?;
        if touches_workspace {
            self.touch_workspace(&s.workspace_id)?;
        }
        self.get_session(id)
    }

    /// M4 (chat): clears `compacting` on every session (daemon start).
    /// Returns the ids that were compacting; each gets a revision bump.
    pub fn clear_all_compacting(&mut self) -> Result<Vec<String>> {
        let ids = {
            let mut stmt = self
                .tx
                .prepare_cached("SELECT id FROM sessions WHERE compacting = 1 ORDER BY id")?;
            stmt.query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !ids.is_empty() {
            let rev = self.revision()? as i64;
            self.tx.execute(
                "UPDATE sessions SET compacting = 0, revision = ?1 WHERE compacting = 1",
                [rev],
            )?;
        }
        Ok(ids)
    }

    /// Bumps a session's revision (e.g. after its queue changed, which changes
    /// `queuedCount`). Does not change `updatedAt`.
    pub fn touch_session(&mut self, id: &str) -> Result<()> {
        let rev = self.revision()? as i64;
        let n = self.tx.execute(
            "UPDATE sessions SET revision = ?2 WHERE id = ?1",
            params![id, rev],
        )?;
        if n == 0 {
            return Err(StoreError::not_found("session", id));
        }
        Ok(())
    }

    /// Deletes a session with its events, queue, interactions and
    /// checkpoints. Clears the workspace's `activeSessionId` if it pointed here.
    pub fn delete_session(&mut self, id: &str) -> Result<()> {
        let s = self.get_session(id)?;
        let ws = self.get_workspace(&s.workspace_id)?;
        if ws.active_session_id.as_deref() == Some(id) {
            self.update_workspace(
                &ws.id,
                crate::workspaces::WorkspacePatch {
                    active_session_id: Some(None),
                    ..Default::default()
                },
            )?;
        }
        self.tombstone("session", id)?;
        self.tx
            .execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        Ok(())
    }
}
