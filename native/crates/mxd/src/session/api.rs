//! Session entry points used by the router and by other areas (§4.6; owner:
//! chat).

use std::sync::Arc;

use mx_proto::local::{
    SendMode, SessionCreateParams, SessionSendParams, SessionSendResult, SessionSetConfigParams,
};
use mx_proto::m3::chat::UserOrigin;
use mx_proto::{Effort, PermissionMode, Session, SessionStatus};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// §4.6 names.
pub type SendResult = SessionSendResult;
pub type MessageOrigin = UserOrigin;

/// What a new chat tab starts with (§4.6 `create_tab`).
#[derive(Debug, Clone, Default)]
pub struct SessionCreateOpts {
    pub title: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub permission_mode: Option<PermissionMode>,
    /// Make it the workspace's active session (default true in the wire API).
    pub activate: bool,
}

/// `session.create` (M3 `sessionTabs`): opens a new tab; other sessions
/// keep running. Unset model, effort and mode come from the active session.
pub async fn create(d: &Arc<Daemon>, p: SessionCreateParams) -> ApiResult<Session> {
    super::tabs::create(d, p).await
}

/// `session.setConfig` (M2 keys plus M3 `fastMode`, `autoResume`,
/// `linkedWorkspaceIds`, `linkedDirectories`, permission mode `auto`).
pub async fn set_config(d: &Arc<Daemon>, p: SessionSetConfigParams) -> ApiResult<Session> {
    if p.permission_mode == Some(PermissionMode::Auto)
        && !d
            .settings()
            .await?
            .m3
            .experiment(mx_proto::entities::experimental::AUTO_PERMISSION_MODE)
    {
        return Err(ApiError::invalid_params(
            "the auto permission mode is experimental; turn it on in Settings › Experimental",
        ));
    }
    if let Some(dirs) = &p.linked_directories {
        for dir in dirs {
            let path = std::path::Path::new(dir);
            if !path.is_absolute() || !path.is_dir() {
                return Err(ApiError::invalid_params(format!(
                    "linkedDirectories: {dir} is not an existing absolute directory"
                )));
            }
        }
    }
    if let Some(ids) = p.linked_workspace_ids.clone() {
        let sid = p.session_id.clone();
        d.store
            .read_async(move |r| {
                let s = r.get_session(&sid)?;
                for id in &ids {
                    if *id == s.workspace_id {
                        return Err(mx_store::StoreError::InvalidState(
                            "a chat cannot link its own workspace".to_owned(),
                        ));
                    }
                    r.get_workspace(id)?;
                }
                Ok(())
            })
            .await?;
    }
    let h = d.session(&p.session_id).await?;
    h.set_config_m3(p).await
}

/// Opens a new chat tab in a workspace (§4.6; git's review and fix errors,
/// lifecycle's setup fix-it, agent's `CreateSession`).
pub async fn create_tab(d: &Arc<Daemon>, ws_id: &str, o: SessionCreateOpts) -> ApiResult<Session> {
    super::tabs::create_in(
        d,
        ws_id,
        super::tabs::NewTab {
            title: o.title,
            model: o.model,
            effort: o.effort,
            permission_mode: o.permission_mode,
            fast_mode: None,
            activate: o.activate,
            forked_from: None,
            inherit: true,
            ..Default::default()
        },
    )
    .await
}

/// Sends a message to a session as if typed, recording where it came from.
pub async fn send_text(
    d: &Arc<Daemon>,
    session_id: &str,
    text: String,
    mode: SendMode,
    origin: MessageOrigin,
) -> ApiResult<SendResult> {
    let h = d.session(session_id).await?;
    h.send(SessionSendParams {
        session_id: session_id.to_owned(),
        text,
        client_message_id: format!("daemon-{}", crate::new_id()),
        mode: Some(mode),
        attachments: None,
        origin: Some(origin),
    })
    .await
}

/// Whether a session status means its agent is doing something.
pub fn is_working(status: SessionStatus) -> bool {
    !matches!(status, SessionStatus::Idle | SessionStatus::Error)
}

/// How many sessions of a workspace are working (or waiting on the user).
pub async fn working_count(d: &Arc<Daemon>, ws_id: &str) -> usize {
    let wid = ws_id.to_owned();
    d.store
        .read_async(move |r| r.list_sessions(Some(&wid)))
        .await
        .map(|s| s.iter().filter(|s| is_working(s.status)).count())
        .unwrap_or(0)
}

/// Whether any session of any workspace is working.
pub async fn any_working(d: &Arc<Daemon>) -> bool {
    d.store
        .read_async(|r| r.list_sessions(None))
        .await
        .map(|s| s.iter().any(|s| is_working(s.status)))
        .unwrap_or(false)
}
