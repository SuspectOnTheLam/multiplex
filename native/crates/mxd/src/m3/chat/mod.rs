//! Chat area (m3-parity §7.3; owner: chat): tabs, titles, fork, focus and
//! unread, usage limits and stats, background tasks, snippets, queue, fast
//! mode, caffeinate. Session behaviour itself lives in `crate::session`; the
//! tab operations in `crate::session::tabs`.

pub mod caffeinate;
pub mod focus;
pub mod snippets;
pub mod titles;
pub mod usage;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use mx_proto::local::{IdParams, SessionIdParams};
use mx_proto::m3::chat::{
    ClientFocusParams, SessionBackgroundTasksResult, SessionCloseParams, SessionForkParams,
    SessionListParams, SessionPauseQueueParams, SessionRenameParams, SessionReorderParams,
    SessionReorderQueuedParams, SessionRestartParams, SessionStopBackgroundTaskParams,
    SnippetSaveParams, UsageStatsParams,
};
use mx_proto::rpc::Empty;
use mx_store::Queries;
use serde_json::Value;

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::ApiResult;
use crate::hub::Client;
use crate::session::tabs;

/// Chat's daemon-wide state.
#[derive(Default)]
pub struct State {
    /// What each connected client shows (`client.focus`).
    pub focus: focus::FocusTable,
    /// The last usage limits read from the agent (also stored as
    /// `cache.usage`).
    pub usage: Mutex<Option<mx_proto::m3::chat::UsageLimits>>,
    /// Sessions whose title generation started (once per daemon run).
    pub titled: Mutex<HashSet<String>>,
    /// The caffeinate assertion.
    pub caffeinate: caffeinate::Caffeinate,
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        "session.create" => match params(p) {
            Ok(p) => crate::session::api::create(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "session.setConfig" => match params(p) {
            Ok(p) => crate::session::api::set_config(d, p)
                .await
                .and_then(to_value),
            Err(e) => Err(e),
        },
        _ => return dispatch_m3(d, client, method, p).await,
    })
}

async fn dispatch_m3(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    if !mx_proto::m3::chat::METHODS.contains(&method) {
        return None;
    }
    let r = async {
        match method {
            "session.list" => {
                let p: SessionListParams = params(p)?;
                to_value(tabs::list(d, &p.workspace_id).await?)
            }
            "session.open" => {
                let p: SessionIdParams = params(p)?;
                to_value(tabs::open(d, &p.session_id).await?)
            }
            "session.close" => {
                let p: SessionCloseParams = params(p)?;
                tabs::close(d, &p.session_id, p.force.unwrap_or(false)).await?;
                to_value(Empty {})
            }
            "session.activate" => {
                let p: SessionIdParams = params(p)?;
                tabs::activate(d, &p.session_id).await?;
                to_value(Empty {})
            }
            "session.reorder" => {
                let p: SessionReorderParams = params(p)?;
                tabs::reorder(d, &p.workspace_id, &p.session_ids).await?;
                to_value(Empty {})
            }
            "session.rename" => {
                let p: SessionRenameParams = params(p)?;
                to_value(tabs::rename(d, &p.session_id, &p.title).await?)
            }
            "session.fork" => {
                let p: SessionForkParams = params(p)?;
                to_value(tabs::fork(d, p).await?)
            }
            "session.markRead" => {
                let p: SessionIdParams = params(p)?;
                tabs::set_unread(d, &p.session_id, false).await?;
                to_value(Empty {})
            }
            "session.markUnread" => {
                let p: SessionIdParams = params(p)?;
                tabs::set_unread(d, &p.session_id, true).await?;
                to_value(Empty {})
            }
            "client.focus" => {
                let p: ClientFocusParams = params(p)?;
                focus::set(d, client, p).await?;
                to_value(Empty {})
            }
            "session.restart" => {
                let p: SessionRestartParams = params(p)?;
                d.session(&p.session_id)
                    .await?
                    .restart(p.force.unwrap_or(false))
                    .await?;
                to_value(Empty {})
            }
            "session.resumeNow" => {
                let p: SessionIdParams = params(p)?;
                d.session(&p.session_id).await?.resume_now().await?;
                to_value(Empty {})
            }
            "session.retryInNewChat" => {
                let p: SessionIdParams = params(p)?;
                to_value(titles::retry_in_new_chat(d, &p.session_id).await?)
            }
            "session.backgroundTasks" => {
                let p: SessionIdParams = params(p)?;
                let sid = p.session_id.clone();
                let tasks = d
                    .store
                    .read_async(move |r| {
                        r.get_session(&sid)?;
                        mx_store::m3::background_tasks::list(r, &sid)
                    })
                    .await?;
                to_value(SessionBackgroundTasksResult { tasks })
            }
            "session.stopBackgroundTask" => {
                let p: SessionStopBackgroundTaskParams = params(p)?;
                d.session(&p.session_id).await?.stop_task(p.task_id).await?;
                to_value(Empty {})
            }
            "session.reorderQueued" => {
                let p: SessionReorderQueuedParams = params(p)?;
                d.session(&p.session_id)
                    .await?
                    .reorder_queued(p.message_ids)
                    .await?;
                to_value(Empty {})
            }
            "session.pauseQueue" => {
                let p: SessionPauseQueueParams = params(p)?;
                d.session(&p.session_id)
                    .await?
                    .pause_queue(p.paused)
                    .await?;
                to_value(Empty {})
            }
            "usage.get" => to_value(usage::get(d).await),
            "usage.stats" => {
                let p: UsageStatsParams = params(p)?;
                to_value(usage::stats(d, p.range).await?)
            }
            "snippets.list" => to_value(snippets::list(d).await?),
            "snippets.save" => {
                let p: SnippetSaveParams = params(p)?;
                to_value(snippets::save(d, p).await?)
            }
            "snippets.delete" => {
                let p: IdParams = params(p)?;
                snippets::delete(d, &p.id).await?;
                to_value(Empty {})
            }
            _ => Err(crate::error::ApiError::internal(format!(
                "{method} is not routed"
            ))),
        }
    };
    Some(r.await)
}

/// Chat's `hello.features` (each works end to end).
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![
        "sessionTabs",
        "sessionTitles",
        "sessionFork",
        "clientFocus",
        "fastMode",
        "autoMode",
        "usageLimits",
        "usageStats",
        "backgroundTasks",
        "planHandOff",
        "retryInNewChat",
        "snippets",
        "queueReorder",
        "linkWorkspaces",
        "caffeinate",
        "prompts",
        "sessionRestart",
    ]
}

pub fn start(d: &Arc<Daemon>) {
    usage::start(d);
    caffeinate::start(d);
    crate::session::start_waiting(d);
}

pub async fn shutdown(d: &Arc<Daemon>) {
    d.m3.chat.caffeinate.release().await;
}
