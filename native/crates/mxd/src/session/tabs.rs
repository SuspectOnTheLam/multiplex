//! Chat tabs (protocols §5.4.3 "Tabs"; feature `sessionTabs`).
//!
//! A session is open while `closedAt` is absent. `Workspace.openSessionIds`
//! gives the open sessions' order; a session created elsewhere (the first
//! session of a new workspace) is open without being listed, so readers
//! normalize with [`ordered_open_ids`] and every tab operation stores the
//! normalized list.

use std::sync::Arc;

use mx_proto::local::SessionCreateParams;
use mx_proto::m3::chat::{
    ForkTarget, ForkedFrom, SessionForkParams, SessionForkResult, SessionListResult, TitleSource,
};
use mx_proto::m4::chat::ForkedItemData;
use mx_proto::{
    AgentKind, Effort, ErrorReason, PermissionMode, Session, SessionEvent, Workspace,
    WorkspaceState,
};
use mx_store::{NewSession, Queries, SessionPatch, WorkspacePatch, WriteTx};
use serde_json::Value;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// The longest user title.
pub const MAX_TITLE_CHARS: usize = 100;

/// The open sessions of a workspace, in tab order: the listed ids that are
/// still open, then open sessions missing from the list (oldest first).
pub fn ordered_open_ids(ws: &Workspace, sessions: &[Session]) -> Vec<String> {
    let open: Vec<&Session> = sessions
        .iter()
        .filter(|s| s.workspace_id == ws.id && s.closed_at.is_none())
        .collect();
    let mut out: Vec<String> = Vec::with_capacity(open.len());
    for id in &ws.open_session_ids {
        if open.iter().any(|s| &s.id == id) && !out.contains(id) {
            out.push(id.clone());
        }
    }
    let mut rest: Vec<&&Session> = open.iter().filter(|s| !out.contains(&s.id)).collect();
    rest.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
    out.extend(rest.into_iter().map(|s| s.id.clone()));
    out
}

/// The tab to show after closing `closed` (the one to its right, else to
/// its left), from the order before closing.
pub fn neighbor_after_close(order: &[String], closed: &str) -> Option<String> {
    let i = order.iter().position(|id| id == closed)?;
    order
        .get(i + 1)
        .or_else(|| i.checked_sub(1).and_then(|j| order.get(j)))
        .cloned()
}

/// Stores a workspace's normalized open ids (when they changed).
fn store_open_ids(
    w: &mut WriteTx<'_>,
    ws_id: &str,
    ids: Vec<String>,
    active: Option<Option<String>>,
) -> mx_store::error::Result<Workspace> {
    let ws = w.get_workspace(ws_id)?;
    let changed_ids = ws.open_session_ids != ids;
    let changed_active = active.as_ref().is_some_and(|a| *a != ws.active_session_id);
    if !changed_ids && !changed_active {
        return Ok(ws);
    }
    w.update_workspace(
        ws_id,
        WorkspacePatch {
            open_session_ids: changed_ids.then_some(ids),
            active_session_id: active.filter(|_| changed_active),
            ..Default::default()
        },
    )
}

fn normalized(w: &WriteTx<'_>, ws_id: &str) -> mx_store::error::Result<(Workspace, Vec<String>)> {
    let ws = w.get_workspace(ws_id)?;
    let sessions = w.list_sessions(Some(ws_id))?;
    let ids = ordered_open_ids(&ws, &sessions);
    Ok((ws, ids))
}

/// What a new tab starts with.
#[derive(Debug, Clone, Default)]
pub struct NewTab {
    pub title: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub permission_mode: Option<PermissionMode>,
    pub fast_mode: Option<bool>,
    pub activate: bool,
    pub forked_from: Option<ForkedFrom>,
    /// Unset model, effort, mode and fast mode come from the active session
    /// (else from the settings).
    pub inherit: bool,
    /// M4: the harness (`session.create {agent}`); unset inherits like the
    /// model (else Claude).
    pub agent: Option<AgentKind>,
    /// M4: refuse a permission mode above the org's limit instead of
    /// clamping it (`session.create {strict}`).
    pub strict: bool,
}

/// Opens a new chat tab in a workspace; other sessions keep running.
pub async fn create_in(d: &Arc<Daemon>, ws_id: &str, t: NewTab) -> ApiResult<Session> {
    let wid = ws_id.to_owned();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    if matches!(
        ws.state,
        WorkspaceState::Archived | WorkspaceState::Archiving
    ) {
        return Err(ApiError::invalid_state("the workspace is archived"));
    }
    let settings = d.settings().await?;
    let prev = match (&ws.active_session_id, t.inherit) {
        (Some(a), true) => {
            let a = a.clone();
            d.store.read_async(move |r| r.find_session(&a)).await?
        }
        _ => None,
    };
    // M4 agent: the model is inherited only from a chat on the same
    // harness (a Claude id would fail every Codex turn, and back).
    let new_agent = t
        .agent
        .clone()
        .or_else(|| prev.as_ref().map(|p| p.agent.clone()))
        .unwrap_or_default();
    let model = t.model.filter(|m| !m.is_empty()).or_else(|| {
        prev.as_ref()
            .filter(|p| p.agent == new_agent)
            .and_then(|p| p.model.clone())
    });
    let effort = t
        .effort
        .or_else(|| prev.as_ref().and_then(|p| p.effort))
        .or(if prev.is_none() {
            settings.default_effort
        } else {
            None
        });
    let mode = t
        .permission_mode
        .or_else(|| prev.as_ref().map(|p| p.permission_mode))
        .unwrap_or(settings.default_permission_mode);
    // M4: the org's most permissive mode (protocols §6.4.3).
    let mode = crate::m4::chat::managed::clamp(d, mode, t.strict && t.permission_mode.is_some())?;
    // M4 agent: a harness asked for explicitly must be able to run now
    // (protocols §6.4.5 `harnessUnavailable`).
    if let Some(a) = &t.agent {
        crate::m4::agent::check_new_agent(d, Some(a))?;
    }
    let agent = new_agent;
    let fast = t
        .fast_mode
        .or_else(|| prev.as_ref().and_then(|p| p.fast_mode))
        .or(settings.m3.default_fast_mode.then_some(true));
    let user_title = t.title.as_deref().and_then(crate::naming::clean_title);
    let new = NewSession {
        id: None,
        workspace_id: ws.id.clone(),
        title: user_title.clone().unwrap_or_else(|| ws.title.clone()),
        permission_mode: mode,
        model,
        effort,
        title_source: if user_title.is_some() {
            TitleSource::User
        } else {
            TitleSource::Workspace
        },
        forked_from: t.forked_from,
        fast_mode: fast,
        linked_workspace_ids: Vec::new(),
        linked_directories: Vec::new(),
        // M4: the harness (`session.create {agent}`; agent's `harness_for`
        // refuses an unavailable one when the chat starts).
        agent,
    };
    let wid = ws.id.clone();
    let activate = t.activate;
    let session = d
        .store
        .write_async(move |w| {
            let s = w.create_session(new)?;
            let (ws, mut ids) = normalized(w, &wid)?;
            // The new tab goes last (normalization put it there already).
            ids.retain(|i| i != &s.id);
            ids.push(s.id.clone());
            let active = (activate || ws.active_session_id.is_none()).then(|| Some(s.id.clone()));
            store_open_ids(w, &wid, ids, active)?;
            w.get_session(&s.id)
        })
        .await?;
    d.state_changed();
    Ok(session)
}

/// `session.create` (M3): a new tab, or a fork when `fork` is given.
pub async fn create(d: &Arc<Daemon>, p: SessionCreateParams) -> ApiResult<Session> {
    if let Some(f) = p.fork {
        let r = fork(
            d,
            SessionForkParams {
                session_id: f.session_id,
                turn_id: f.turn_id,
                target: ForkTarget::Tab,
                mode: None,
            },
        )
        .await?;
        return r
            .session
            .ok_or_else(|| ApiError::internal("the fork created no session"));
    }
    // M2 clients don't send `activate`: their "New Conversation" replaces
    // the active session, which must be idle (its agent stops).
    if p.activate.is_none() {
        let wid = p.workspace_id.clone();
        let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
        if let Some(active) = ws.active_session_id {
            let h = d.session(&active).await?;
            if h.is_busy().await {
                return Err(ApiError::invalid_state(
                    "the agent is working in this conversation; stop it first",
                ));
            }
            h.stop_agent().await?;
        }
    }
    create_in(
        d,
        &p.workspace_id,
        NewTab {
            title: p.title,
            model: p.model,
            effort: p.effort,
            permission_mode: p.permission_mode,
            fast_mode: None,
            activate: p.activate.unwrap_or(true),
            forked_from: None,
            inherit: true,
            agent: p.agent,
            strict: p.strict.unwrap_or(false),
        },
    )
    .await
}

/// `session.list`: every session of a workspace, newest first.
pub async fn list(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<SessionListResult> {
    let wid = ws_id.to_owned();
    let mut sessions = d
        .store
        .read_async(move |r| {
            r.get_workspace(&wid)?;
            r.list_sessions(Some(&wid))
        })
        .await?;
    sessions.sort_by(|a, b| {
        b.updated_at
            .max(b.created_at)
            .cmp(&a.updated_at.max(a.created_at))
            .then(b.id.cmp(&a.id))
    });
    Ok(SessionListResult { sessions })
}

/// `session.open`: reopens a closed tab at the end and activates it (an
/// open tab is just activated).
pub async fn open(d: &Arc<Daemon>, session_id: &str) -> ApiResult<Session> {
    let sid = session_id.to_owned();
    let s = d
        .store
        .write_async(move |w| {
            let s = w.get_session(&sid)?;
            let ws = w.get_workspace(&s.workspace_id)?;
            if matches!(
                ws.state,
                WorkspaceState::Archived | WorkspaceState::Archiving
            ) {
                return Err(mx_store::StoreError::InvalidState(
                    "the workspace is archived".to_owned(),
                ));
            }
            if s.closed_at.is_some() {
                w.update_session(
                    &sid,
                    SessionPatch {
                        closed_at: Some(None),
                        ..Default::default()
                    },
                )?;
            }
            let (_, mut ids) = normalized(w, &s.workspace_id)?;
            if s.closed_at.is_some() {
                ids.retain(|i| i != &sid);
                ids.push(sid.clone());
            }
            store_open_ids(w, &s.workspace_id, ids, Some(Some(sid.clone())))?;
            w.get_session(&sid)
        })
        .await?;
    d.state_changed();
    Ok(s)
}

/// `session.close`: stops the agent and closes the tab. A working session
/// is refused (`kind: "working"`) unless `force`, which interrupts it.
pub async fn close(d: &Arc<Daemon>, session_id: &str, force: bool) -> ApiResult<()> {
    let sid = session_id.to_owned();
    let s = d.store.read_async(move |r| r.get_session(&sid)).await?;
    if s.closed_at.is_some() {
        return Ok(());
    }
    let h = d.session(session_id).await?;
    if h.is_busy().await && !force {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "working",
            "the agent is working in this chat; stop it first",
        ));
    }
    h.stop("The chat was closed.").await?;
    let sid = session_id.to_owned();
    let now = crate::now_ms();
    d.store
        .write_async(move |w| {
            let s = w.get_session(&sid)?;
            let (ws, before) = normalized(w, &s.workspace_id)?;
            w.update_session(
                &sid,
                SessionPatch {
                    closed_at: Some(Some(now)),
                    unread: Some(false),
                    ..Default::default()
                },
            )?;
            let after: Vec<String> = before.iter().filter(|i| **i != sid).cloned().collect();
            let active = if ws.active_session_id.as_deref() == Some(sid.as_str()) {
                Some(neighbor_after_close(&before, &sid))
            } else {
                None
            };
            store_open_ids(w, &s.workspace_id, after, active)?;
            Ok(())
        })
        .await?;
    d.state_changed();
    Ok(())
}

/// `session.activate`.
pub async fn activate(d: &Arc<Daemon>, session_id: &str) -> ApiResult<()> {
    let sid = session_id.to_owned();
    d.store
        .write_async(move |w| {
            let s = w.get_session(&sid)?;
            if s.closed_at.is_some() {
                return Err(mx_store::StoreError::InvalidState(
                    "the chat is closed; open it first".to_owned(),
                ));
            }
            let (_, ids) = normalized(w, &s.workspace_id)?;
            store_open_ids(w, &s.workspace_id, ids, Some(Some(sid.clone())))?;
            Ok(())
        })
        .await?;
    d.state_changed();
    Ok(())
}

/// `session.reorder`: `session_ids` must list every open tab once.
pub async fn reorder(d: &Arc<Daemon>, ws_id: &str, session_ids: &[String]) -> ApiResult<()> {
    let wid = ws_id.to_owned();
    let want = session_ids.to_vec();
    let r = d
        .store
        .write_async(move |w| {
            let (_, ids) = normalized(w, &wid)?;
            let mut a = ids.clone();
            let mut b = want.clone();
            a.sort();
            b.sort();
            b.dedup();
            if a != b || b.len() != want.len() {
                return Ok(false);
            }
            store_open_ids(w, &wid, want, None)?;
            Ok(true)
        })
        .await?;
    if !r {
        return Err(ApiError::invalid_params(
            "sessionIds must list every open chat of the workspace once",
        ));
    }
    d.state_changed();
    Ok(())
}

/// `session.rename`: a user title always wins over generated ones.
pub async fn rename(d: &Arc<Daemon>, session_id: &str, title: &str) -> ApiResult<Session> {
    let t = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() || t.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiError::invalid_params(format!(
            "title must be 1–{MAX_TITLE_CHARS} characters"
        )));
    }
    let sid = session_id.to_owned();
    let s = d
        .store
        .write_async(move |w| {
            w.update_session(
                &sid,
                SessionPatch {
                    title: Some(t),
                    title_source: Some(TitleSource::User),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(s)
}

/// `session.markRead` / `session.markUnread` (and focus, turn ends).
pub async fn set_unread(d: &Arc<Daemon>, session_id: &str, unread: bool) -> ApiResult<()> {
    let sid = session_id.to_owned();
    let changed = d
        .store
        .write_async(move |w| {
            let s = w.get_session(&sid)?;
            if s.unread == unread {
                return Ok(false);
            }
            w.update_session(
                &sid,
                SessionPatch {
                    unread: Some(unread),
                    ..Default::default()
                },
            )?;
            Ok(true)
        })
        .await?;
    if changed {
        d.state_changed();
    }
    Ok(())
}

/// The uuid of the last top-level assistant message of a turn.
pub fn turn_last_assistant_uuid(
    events: &[mx_store::SessionEventRow],
    turn_id: &str,
) -> Option<String> {
    let mut inside = false;
    let mut last = None;
    for row in events {
        match &row.event {
            SessionEvent::TurnStarted { turn_id: t, .. } if t == turn_id => inside = true,
            SessionEvent::TurnEnded { turn_id: t, .. } if t == turn_id => break,
            SessionEvent::Sdk { message } if inside => {
                let top = message.get("parent_tool_use_id").is_none_or(Value::is_null);
                if top && message.get("type").and_then(Value::as_str) == Some("assistant") {
                    last = message
                        .get("uuid")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or(last);
                }
            }
            _ => {}
        }
    }
    last
}

/// `session.fork`: `tab` resumes the source's SDK session at the turn's last
/// assistant message in a new tab of the same worktree, forking it.
/// `workspace` (needs lifecycle's checkpoint source) starts a workspace from
/// the turn's end checkpoint whose first chat carries a summary.
pub async fn fork(d: &Arc<Daemon>, p: SessionForkParams) -> ApiResult<SessionForkResult> {
    let sid = p.session_id.clone();
    let (src, events) = d
        .store
        .read_async(move |r| Ok((r.get_session(&sid)?, r.list_events(&sid, false)?)))
        .await?;
    if !events.iter().any(
        |e| matches!(&e.event, SessionEvent::TurnStarted { turn_id, .. } if turn_id == &p.turn_id),
    ) {
        return Err(ApiError::not_found(format!("turn {} not found", p.turn_id)));
    }
    match p.target {
        ForkTarget::Tab => {
            // M4 agent: Codex can't fork at a turn (harnessCantRollback).
            crate::m4::agent::check_rollback(&src)?;
            let Some(sdk) = src.sdk_session_id.clone() else {
                return Err(ApiError::invalid_state(
                    "this chat has no agent conversation to fork yet",
                ));
            };
            let Some(at) = turn_last_assistant_uuid(&events, &p.turn_id) else {
                return Err(ApiError::invalid_state(
                    "the agent did not answer in that turn; fork from another one",
                ));
            };
            let base = src.title.clone();
            let new = create_in(
                d,
                &src.workspace_id,
                NewTab {
                    title: (src.title_source != TitleSource::Workspace)
                        .then(|| format!("{base} (fork)")),
                    model: src.model.clone(),
                    effort: src.effort,
                    permission_mode: Some(src.permission_mode),
                    fast_mode: src.fast_mode,
                    activate: true,
                    forked_from: Some(ForkedFrom {
                        session_id: src.id.clone(),
                        turn_id: p.turn_id.clone(),
                    }),
                    inherit: false,
                    agent: Some(src.agent.clone()),
                    strict: false,
                },
            )
            .await?;
            let nid = new.id.clone();
            // M4 (L3): the `forked` row replaces M3's info notice.
            let uuid = crate::new_id();
            let forked = crate::m4::chat::fork::forked_event(
                &uuid,
                &ForkedItemData {
                    from_session_id: src.id.clone(),
                    from_workspace_id: src.workspace_id.clone(),
                    turn_id: p.turn_id.clone(),
                    title: src.title.clone(),
                },
            );
            let session = d
                .store
                .write_async(move |w| {
                    w.update_session(
                        &nid,
                        SessionPatch {
                            sdk_session_id: Some(Some(sdk)),
                            resume_at: Some(Some(at)),
                            ..Default::default()
                        },
                    )?;
                    let ts = w.now();
                    w.append_event(&nid, &format!("sdk:{uuid}"), &forked, ts)?;
                    w.get_session(&nid)
                })
                .await?;
            d.state_changed();
            Ok(SessionForkResult {
                session: Some(session),
                workspace: None,
                fallback: None,
            })
        }
        ForkTarget::Workspace => {
            let (ws, fallback) = crate::m3::chat::titles::fork_to_workspace(
                d,
                &src,
                &p.turn_id,
                p.mode.unwrap_or_default(),
            )
            .await?;
            Ok(SessionForkResult {
                session: None,
                workspace: Some(ws),
                fallback,
            })
        }
    }
}

/// Normalizes every workspace's open ids once (daemon start).
pub async fn normalize_all(d: &Arc<Daemon>) -> ApiResult<()> {
    let changed = d
        .store
        .write_async(|w| {
            let mut changed = false;
            for ws in w.list_workspaces(None)? {
                let (ws, ids) = normalized(w, &ws.id)?;
                if ids != ws.open_session_ids {
                    store_open_ids(w, &ws.id, ids, None)?;
                    changed = true;
                }
            }
            Ok(changed)
        })
        .await?;
    if changed {
        d.state_changed();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbors() {
        let o: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(neighbor_after_close(&o, "b").as_deref(), Some("c"));
        assert_eq!(neighbor_after_close(&o, "c").as_deref(), Some("b"));
        assert_eq!(neighbor_after_close(&o, "a").as_deref(), Some("b"));
        assert_eq!(neighbor_after_close(&o[..1], "a"), None);
        assert_eq!(neighbor_after_close(&o, "x"), None);
    }
}
