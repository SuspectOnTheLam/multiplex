//! M2 local-API features (protocols.md §2.5 "M2 methods", m2-ui.md §4.7):
//! the models catalog, workspace files and attachments, slash commands, the
//! git panel (status, commit, push, sync), pull requests (status, merge and
//! the background poller), agent status and the cloud account.
//!
//! [`M2`] holds the caches these share; it lives on the [`Daemon`].

pub mod agent;
pub mod attachments;
pub mod commands;
pub mod files;
pub mod fuzzy;
pub mod git;
pub mod models;
pub mod prs;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use mx_proto::local::{AgentStatus, MergeMethod, ModelsListResult, WorkspacePrStatusResult};
use mx_proto::{Workspace, WorkspaceState, features};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// Overrides the `gh` binary (tests point it at a fake).
pub const GH_PATH_ENV: &str = "MULTIPLEX_GH_PATH";

/// The `hello.features` this daemon implements. `remoteControl` only when
/// relay connections are allowed (§4).
pub fn features() -> Vec<String> {
    features::ALL
        .iter()
        .filter(|f| **f != features::REMOTE_CONTROL || crate::cloud::relay::dev_flag())
        .map(|f| (*f).to_owned())
        .collect()
}

/// Caches shared by the M2 handlers.
#[derive(Default)]
pub struct M2 {
    /// `models.list` (6 h for the agent's list, shorter for fallbacks).
    pub models: Mutex<Option<(ModelsListResult, Instant)>>,
    /// `workspace.files` candidates per workspace (10 s).
    pub files: files::FileCache,
    /// Per workspace: when the last fetch was tried and when one last worked.
    pub fetches: Mutex<HashMap<String, (Instant, Option<i64>)>>,
    /// `workspace.prStatus` per workspace (30 s).
    pub prs: Mutex<HashMap<String, (Instant, WorkspacePrStatusResult)>>,
    /// Allowed merge methods per repo (1 h).
    pub merge_methods: Mutex<HashMap<String, (Instant, Vec<MergeMethod>)>>,
    /// gh calls are serialized per repo.
    pub gh_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Set when gh is missing or signed out: the poller pauses until a
    /// `workspace.prStatus` call succeeds again.
    pub gh_unusable: std::sync::atomic::AtomicBool,
    /// When the poller last checked each workspace.
    pub polled: Mutex<HashMap<String, Instant>>,
    /// `agent.status` (5 min).
    pub agent: Mutex<Option<(AgentStatus, Instant)>>,
    /// Text attachments made so far per workspace (for `pasted-text-<n>`).
    pub pasted: Mutex<HashMap<String, u32>>,
}

impl M2 {
    /// The per-repo gh lock.
    pub fn gh_lock(&self, repo_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.gh_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(repo_id.to_owned())
            .or_default()
            .clone()
    }

    /// Forgets everything cached for a workspace (stats refresh, commits).
    pub fn workspace_changed(&self, workspace_id: &str) {
        self.files.invalidate(workspace_id);
    }
}

/// A workspace with a worktree on disk (most M2 methods need one).
pub async fn live_workspace(d: &Arc<Daemon>, id: &str) -> ApiResult<(Workspace, PathBuf)> {
    let wid = id.to_owned();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    if matches!(
        ws.state,
        WorkspaceState::Archived | WorkspaceState::Archiving
    ) {
        return Err(ApiError::invalid_state("the workspace is archived"));
    }
    let path = PathBuf::from(&ws.path);
    if !path.is_dir() {
        return Err(ApiError::invalid_state("the workspace has no worktree"));
    }
    Ok((ws, path))
}

/// The environment network commands (git fetch/push, gh) run with: the
/// login shell's, so credentials helpers and the SSH agent work.
pub async fn net_env(d: &Daemon) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = d.shell_env().await.child_env().into_iter().collect();
    // M3 git: token auth (GH_TOKEN and an HTTPS credential helper).
    env.extend(crate::m3::git::auth::token_env(d).await);
    env
}

/// How to run gh: the login shell's PATH, `GH_*`, `HOME` and the SSH agent;
/// [`GH_PATH_ENV`] overrides the binary.
pub async fn gh_config(d: &Daemon) -> mx_git::GhConfig {
    let env = d.shell_env().await.child_env();
    let mut gh = mx_git::GhConfig {
        program: std::env::var_os(GH_PATH_ENV).map(PathBuf::from),
        env: env
            .into_iter()
            .filter(|(k, _)| {
                k == "PATH"
                    || k == "HOME"
                    || k.starts_with("GH_")
                    || k.starts_with("GITHUB_")
                    || k == "SSH_AUTH_SOCK"
            })
            .collect(),
        ..Default::default()
    };
    // M3 git: token auth (GH_TOKEN and an HTTPS credential helper).
    gh.env.extend(crate::m3::git::auth::token_env(d).await);
    gh
}
