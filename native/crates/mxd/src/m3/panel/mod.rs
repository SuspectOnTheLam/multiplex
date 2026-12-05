//! Panel area (m3-parity §7.2; owner: panel): actions and the Run tab, PTY
//! metadata and restore snapshots, ports and localhost URLs, the file tree,
//! search and writes, artifacts, spotlight and process resources.
//!
//! - [`actions`] — `action.start/stop`, `workspace.runScript`, `Workspace.run`;
//! - [`terminals`] — PTY metadata (`ptyMeta`), `ptys` events, `pty.output`,
//!   `pty.clearScrollback`, repository terminals, big-terminal presets and
//!   restore snapshots (`ptyRestore`);
//! - [`urls`] and [`ports`] — localhost URLs in PTY output, listening ports
//!   and GUI apps of PTY process trees, `workspace.ports`;
//! - [`files`] — `workspace.listDir`, `workspace.search`, `workspace.writeFile`;
//! - [`watch`] — FS watching while a client subscribes to `workspace:<id>`
//!   (`fsChanged` and `artifacts` events);
//! - [`artifacts`] — `workspace.artifacts`, `workspace.importArtifact`;
//! - [`spotlight`] — `spotlight.start/stop`, syncing and orphan recovery;
//! - [`resources`] — `workspace.resources`.

pub mod actions;
pub mod artifacts;
pub mod files;
pub mod ports;
pub mod resources;
pub mod shellint;
pub mod spotlight;
pub mod terminals;
pub mod urls;
pub mod watch;

use std::sync::Arc;

use mx_proto::local::{IdParams, PtyIdParams, WorkspaceIdParams};
use mx_proto::m3::panel::{
    ActionStartParams, PtyOutputParams, WorkspaceImportArtifactParams, WorkspaceListDirParams,
    WorkspaceResourcesParams, WorkspaceSearchParams, WorkspaceWriteFileParams,
};
use mx_proto::{EventBody, Topic, Workspace};
use mx_store::Queries;
use serde_json::Value;

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Panel's daemon-wide state: runs, PTY metadata, ports, watchers,
/// spotlights and resource samples.
#[derive(Default)]
pub struct State {
    pub(crate) runs: actions::Runs,
    pub(crate) terms: terminals::Terms,
    pub(crate) ports: ports::Scanner,
    pub(crate) watch: watch::Watchers,
    pub(crate) spotlight: spotlight::Spotlights,
    pub(crate) resources: resources::Sampler,
}

/// Which terminal `terminal_output` reads (the `GetTerminalOutput` tool).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalSource {
    Run,
    Setup,
    /// "Terminal N".
    Terminal(u32),
}

fn call<P, R, F, Fut>(p: &Params, f: F) -> impl Future<Output = ApiResult<Value>>
where
    P: serde::de::DeserializeOwned,
    R: serde::Serialize,
    F: FnOnce(P) -> Fut,
    Fut: Future<Output = ApiResult<R>>,
{
    let parsed = params::<P>(p);
    async move {
        let p = parsed?;
        f(p).await.and_then(to_value)
    }
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        "workspace.runScript" => call(p, |p| actions::run_script(d, client, p)).await,
        "action.start" => {
            call(p, |p: ActionStartParams| {
                actions::start(d, client, p.workspace_id, p.action_id)
            })
            .await
        }
        "action.stop" => {
            call(p, |p: WorkspaceIdParams| async move {
                actions::stop(d, &p.workspace_id).await?;
                Ok(mx_proto::rpc::Empty {})
            })
            .await
        }
        "pty.output" => call(p, |p: PtyOutputParams| terminals::output(d, p)).await,
        "pty.clearScrollback" => {
            call(p, |p: PtyIdParams| async move {
                terminals::clear_scrollback(d, &p.pty_id)?;
                Ok(mx_proto::rpc::Empty {})
            })
            .await
        }
        "workspace.ports" => {
            call(p, |p: IdParams| async move {
                ports::workspace_ports(d, &p.id).await
            })
            .await
        }
        "workspace.listDir" => call(p, |p: WorkspaceListDirParams| files::list_dir(d, p)).await,
        "workspace.search" => call(p, |p: WorkspaceSearchParams| files::search(d, p)).await,
        "workspace.writeFile" => {
            call(p, |p: WorkspaceWriteFileParams| files::write_file(d, p)).await
        }
        "workspace.artifacts" => {
            call(
                p,
                |p: IdParams| async move { artifacts::list(d, &p.id).await },
            )
            .await
        }
        "workspace.importArtifact" => {
            call(p, |p: WorkspaceImportArtifactParams| {
                artifacts::import(d, p)
            })
            .await
        }
        "spotlight.start" => {
            call(p, |p: WorkspaceIdParams| async move {
                spotlight::start(d, &p.workspace_id).await
            })
            .await
        }
        "spotlight.stop" => {
            call(p, |p: WorkspaceIdParams| async move {
                spotlight::stop(d, &p.workspace_id).await?;
                Ok(mx_proto::rpc::Empty {})
            })
            .await
        }
        "workspace.resources" => call(p, |p: WorkspaceResourcesParams| resources::get(d, p)).await,
        _ => return None,
    })
}

/// The plain text of a workspace terminal (scrollback + screen), at most
/// `max_lines` lines (§4.6; used by agent's `GetTerminalOutput`).
pub async fn terminal_output(
    d: &Arc<Daemon>,
    ws_id: &str,
    source: TerminalSource,
    max_lines: usize,
) -> ApiResult<String> {
    terminals::source_output(d, ws_id, source, max_lines)
}

/// Stops every action running in a workspace and keeps its artifacts for
/// the archived view (§4.6; lifecycle calls it on archive, before the
/// worktree goes).
pub async fn stop_runs(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<()> {
    if let Err(e) = spotlight::stop(d, ws_id).await {
        tracing::warn!(workspace = %ws_id, "spotlight stop on archive: {}", e.message());
    }
    actions::forget(d, ws_id).await;
    terminals::drop_restored(d, ws_id);
    artifacts::preserve(d, ws_id).await;
    Ok(())
}

pub fn features(_d: &Daemon) -> Vec<&'static str> {
    use mx_proto::features::m3;
    vec![
        m3::ACTIONS,
        m3::PTY_META,
        m3::PORTS,
        m3::FILE_TREE,
        m3::FILE_SEARCH,
        m3::FILE_WRITE,
        m3::ARTIFACTS,
        m3::SPOTLIGHT,
        m3::RESOURCES,
        m3::REPO_TERMINAL,
        m3::PTY_RESTORE,
    ]
}

pub fn start(d: &Arc<Daemon>) {
    terminals::start(d);
    ports::start(d);
    spotlight::start_recovery(d);
}

pub async fn shutdown(d: &Arc<Daemon>) {
    // Snapshots first: the PTYs are closed right after this returns.
    terminals::save_snapshots(d).await;
    spotlight::shutdown(d).await;
    d.m3.panel.watch.clear();
}

/// A client subscribed to `topics`: `workspace:<id>` starts FS watching.
pub fn subscribed(d: &Arc<Daemon>, _client: &Arc<Client>, topics: &[Topic]) {
    for t in topics {
        if let Topic::Workspace(id) = t {
            watch::ensure(d, id);
        }
    }
}

/// A client unsubscribed or disconnected: watchers nobody needs stop.
pub fn unsubscribed(d: &Arc<Daemon>, _client: &Arc<Client>, topics: &[Topic]) {
    for t in topics {
        if let Topic::Workspace(id) = t {
            watch::release_if_unwatched(d, id);
        }
    }
}

// ---- live workspace fields ------------------------------------------------------

/// Fills the live-only `Workspace.run` and `Workspace.spotlight` (protocols
/// §5.2). The state publisher and `state.get` call it.
pub fn decorate(d: &Daemon, workspaces: &mut [Workspace]) {
    for ws in workspaces.iter_mut() {
        ws.run = d.m3.panel.runs.get(&ws.id);
        ws.spotlight = d.m3.panel.spotlight.state(&ws.id);
    }
    // M4 git: live `members[].pr` / `stats` of project workspaces.
    crate::m4::git::member::decorate(d, workspaces);
}

/// Publishes a `state` upsert of one workspace with its live fields, at the
/// current revision (the global revision is not bumped for live fields).
pub(crate) async fn publish_workspace(d: &Arc<Daemon>, ws_id: &str) {
    let wid = ws_id.to_owned();
    let read = d
        .store
        .read_async(move |r| Ok((r.current_revision()?, r.find_workspace(&wid)?)))
        .await;
    let Ok((revision, Some(mut ws))) = read else {
        return;
    };
    decorate(d, std::slice::from_mut(&mut ws));
    d.hub.publish(
        Topic::State,
        EventBody::Upsert {
            revision,
            repos: None,
            workspaces: Some(vec![ws]),
            sessions: None,
            settings: None,
            sections: None,
            // M4 foundation
            projects: None,
        },
    );
}

/// A workspace and its repository.
pub(crate) async fn load(
    d: &Daemon,
    ws_id: &str,
) -> ApiResult<(mx_proto::Workspace, mx_proto::Repo)> {
    let wid = ws_id.to_owned();
    d.store
        .read_async(move |r| {
            let ws = r.get_workspace(&wid)?;
            let repo = r.get_repo(&ws.repo_id)?;
            Ok((ws, repo))
        })
        .await
        .map_err(Into::into)
}

/// The worktree of a live workspace.
pub(crate) fn worktree_of(ws: &mx_proto::Workspace) -> ApiResult<std::path::PathBuf> {
    use mx_proto::WorkspaceState as S;
    if matches!(ws.state, S::Archived | S::Archiving) {
        return Err(ApiError::invalid_state("the workspace is archived"));
    }
    let path = std::path::PathBuf::from(&ws.path);
    if !path.is_dir() {
        return Err(ApiError::invalid_state("the workspace has no worktree"));
    }
    Ok(path)
}
