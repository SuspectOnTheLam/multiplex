//! Lifecycle area (m3-parity §7.1; owner: lifecycle): repositories, workspace
//! creation sources, setup control, archive/restore/delete, env vars, GitHub
//! lists, disk, root moves.
//!
//! - [`repo`]: `repo.*` (add, update, reorder, remove, remotes, files to copy,
//!   settings import); [`icons`]: repo icons; [`clone`]: clone and quick
//!   start jobs; [`github`]: `github.*` through gh;
//! - [`create`]: `workspace.create` sources, fetch and draft attachments;
//!   [`setup`]: setup control; [`branch`]: auto-rename, `renameBranch`,
//!   folder aliases; [`env`]: `env.*` and the layered environment;
//!   [`disk`]: `disk.*`.

pub mod branch;
pub mod clone;
pub mod create;
pub mod disk;
pub mod env;
pub mod github;
pub mod icons;
pub mod repo;
pub mod setup;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mx_proto::local::{Empty, IdParams, RepoAddParams, RepoUpdateParams};
use mx_proto::m3::lifecycle::{
    BulkItemResult, BulkResult, DiskCleanupParams, DraftAddAttachmentParams,
    DraftRemoveAttachmentParams, EnvResolveParams, EnvScopeParams, EnvSetParams, GithubIssueParams,
    GithubIssueResult, GithubIssuesParams, GithubIssuesResult, GithubOwnersResult,
    GithubPullRequestsParams, GithubPullRequestsResult, GithubRepoAvailableParams,
    GithubReposParams, GithubReposResult, RepoCloneParams, RepoFilesToCopyPreviewParams,
    RepoQuickStartParams, RepoRemoveParams, RepoSetIconParams, WorkspaceArchiveParams,
    WorkspaceMoveRootParams, WorkspaceRenameBranchParams, WorkspaceRestoreParams,
    WorkspaceSetTargetBranchParams, WorkspaceSetupLogParams,
};
use mx_proto::m3::shared::{IdsParams, Job};
use mx_proto::{SessionStatus, Workspace, WorkspaceState};
use mx_store::{Queries, WorkspacePatch};
use serde_json::Value;

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Bulk archive/restore runs at most this many at a time.
pub const BULK_CONCURRENCY: usize = 3;

/// Lifecycle's daemon-wide state.
#[derive(Default)]
pub struct State {
    /// Setup runs in progress, by workspace.
    pub setups: Mutex<HashMap<String, setup::Running>>,
    /// Creates (or restores) an archive is waiting on, with how many
    /// archives wait: their setup run is stopped or skipped and their
    /// pending task isn't sent. Each archive takes its mark back when it
    /// claims the workspace or gives up waiting; the create ending clears
    /// them all.
    pub interrupted_creates: Mutex<HashMap<String, usize>>,
    /// Held for reading by a create until its row is in and claimed, and
    /// for writing by `workspace.moveRoot` for its whole job: no workspace
    /// is created under the old root while the root moves.
    pub root_move: Arc<tokio::sync::RwLock<()>>,
    /// The cached GitHub login (`gh api user`).
    pub gh_login: Mutex<Option<String>>,
    /// Workspaces whose auto-rename ran in this daemon process.
    pub renamed: Mutex<HashSet<String>>,
    /// Per-repository locks: branch naming and the workspace row insert of
    /// concurrent creates in one repository are serialized, so two creates
    /// never pick the same branch.
    pub repo_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl State {
    /// The naming lock of a repository.
    pub fn repo_lock(&self, repo_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.repo_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(repo_id.to_owned())
            .or_default()
            .clone()
    }
}

macro_rules! call {
    ($p:expr, |$x:ident: $t:ty| $body:expr) => {
        match params::<$t>($p) {
            Ok($x) => $body.await.and_then(to_value),
            Err(e) => Err(e),
        }
    };
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        // ---- repos
        "repo.add" => call!(p, |x: RepoAddParams| repo::add(d, x)),
        "repo.update" => call!(p, |x: RepoUpdateParams| repo::update(d, x)),
        "repo.remove" => call!(p, |x: RepoRemoveParams| repo::remove(d, x)),
        "repo.branches" => call!(p, |x: IdParams| repo::branches(d, x)),
        "repo.reorder" => call!(p, |x: IdsParams| repo::reorder(d, x.ids)),
        "repo.remotes" => call!(p, |x: IdParams| repo::remotes(d, x.id)),
        "repo.filesToCopyPreview" => {
            call!(p, |x: RepoFilesToCopyPreviewParams| {
                repo::files_to_copy_preview(d, x)
            })
        }
        "repo.importSettings" => {
            call!(p, |x: IdParams| async move {
                repo::import_settings(d, &x.id).await
            })
        }
        "repo.setIcon" => call!(p, |x: RepoSetIconParams| icons::set_icon(d, x.id, x.source)),
        "repo.iconData" => call!(p, |x: IdParams| icons::icon_data(d, x.id)),
        "repo.faviconCandidates" => call!(p, |x: IdParams| icons::favicon_candidates(d, x.id)),
        "repo.clone" => call!(p, |x: RepoCloneParams| clone::start_clone(d, x)),
        "repo.quickStart" => call!(p, |x: RepoQuickStartParams| clone::start_quick_start(d, x)),
        // ---- GitHub
        "github.repos" => call!(p, |x: GithubReposParams| async move {
            github::repos(d, x)
                .await
                .map(|repos| GithubReposResult { repos })
        }),
        "github.owners" => call!(p, |_x: Empty| async move {
            github::owners(d)
                .await
                .map(|owners| GithubOwnersResult { owners })
        }),
        "github.repoAvailable" => call!(p, |x: GithubRepoAvailableParams| async move {
            github::repo_available(d, &x.owner, &x.name).await
        }),
        "github.pullRequests" => call!(p, |x: GithubPullRequestsParams| async move {
            github::list_prs(d, x)
                .await
                .map(|prs| GithubPullRequestsResult { prs })
        }),
        "github.issues" => call!(p, |x: GithubIssuesParams| async move {
            github::list_issues(d, x)
                .await
                .map(|issues| GithubIssuesResult { issues })
        }),
        "github.issue" => call!(p, |x: GithubIssueParams| async move {
            github::issue_detail(d, &x.repo_id, x.number)
                .await
                .map(|issue| GithubIssueResult { issue })
        }),
        // ---- drafts
        "draft.addAttachment" => call!(p, |x: DraftAddAttachmentParams| create::add_draft(
            d, x.name, x.source
        )),
        "draft.removeAttachment" => call!(p, |x: DraftRemoveAttachmentParams| async move {
            create::remove_draft(d, x.attachment_id)
                .await
                .map(|_| Empty {})
        }),
        // ---- workspaces
        "workspace.setupRun" => {
            call!(
                p,
                |x: IdParams| async move { setup::setup_run(d, &x.id).await }
            )
        }
        "workspace.setupStop" => call!(p, |x: IdParams| async move {
            setup::setup_stop(d, &x.id).await.map(|_| Empty {})
        }),
        "workspace.setupLog" => call!(p, |x: WorkspaceSetupLogParams| setup::setup_log(d, x)),
        "workspace.delete" => call!(p, |x: IdParams| async move {
            crate::workspace::delete(d, &x.id).await.map(|_| Empty {})
        }),
        "workspace.archiveMany" => call!(p, |x: IdsParams| bulk(d, x.ids, true)),
        "workspace.restoreMany" => call!(p, |x: IdsParams| bulk(d, x.ids, false)),
        "workspace.setTargetBranch" => {
            call!(p, |x: WorkspaceSetTargetBranchParams| async move {
                crate::workspace::set_target_branch(d, &x.id, x.branch).await
            })
        }
        "workspace.renameBranch" => call!(p, |x: WorkspaceRenameBranchParams| async move {
            branch::rename_branch(d, &x.id, x.branch).await
        }),
        "workspace.moveRoot" => call!(p, |x: WorkspaceMoveRootParams| move_root(d, x.new_root)),
        // ---- env
        "env.get" => call!(p, |x: EnvScopeParams| env::get(d, x)),
        "env.set" => call!(p, |x: EnvSetParams| env::set(d, x)),
        "env.resolve" => call!(p, |x: EnvResolveParams| env::resolve(d, x)),
        // ---- cities (shell's Passport)
        "cities.visited" => call!(p, |_x: Empty| crate::cities::visited(d)),
        // ---- disk
        "disk.scan" => call!(p, |_x: Empty| async move {
            Ok::<Job, ApiError>(disk::start_scan(d))
        }),
        "disk.cleanup" => call!(p, |x: DiskCleanupParams| async move {
            Ok::<Job, ApiError>(disk::start_cleanup(d, x))
        }),
        _ => return None,
    })
}

/// `workspace.archive` (called by the router with the M3 params).
pub async fn archive(d: &Arc<Daemon>, p: WorkspaceArchiveParams) -> ApiResult<Workspace> {
    crate::workspace::archive_with(d, &p.id, p.discard_operation == Some(true)).await
}

/// `workspace.restore` (called by the router with the M3 params).
pub async fn restore(d: &Arc<Daemon>, p: WorkspaceRestoreParams) -> ApiResult<Workspace> {
    crate::workspace::restore_with(d, &p.id, p.new_branch == Some(true)).await
}

/// `workspace.archiveMany` / `workspace.restoreMany`: at most three at a
/// time; each result says whether its operation started.
async fn bulk(d: &Arc<Daemon>, ids: Vec<String>, archive: bool) -> ApiResult<BulkResult> {
    use futures_util::StreamExt;
    let results: Vec<BulkItemResult> = futures_util::stream::iter(ids.into_iter().map(|id| {
        let d = d.clone();
        async move {
            let r = if archive {
                crate::workspace::archive(&d, &id).await
            } else {
                crate::workspace::restore(&d, &id).await
            };
            BulkItemResult {
                ok: r.is_ok(),
                error: r.err().map(|e| super::jobs::result_error(&e)),
                id,
            }
        }
    }))
    .buffered(BULK_CONCURRENCY)
    .collect()
    .await;
    Ok(BulkResult { results })
}

/// `workspace.moveRoot`: moves every live worktree under the new root with
/// `git worktree move` (archived ones just get their new path), then saves
/// the setting.
///
/// For the whole job no workspace can be created (the root lock) and every
/// workspace under the old root is claimed, so no create, retry, archive,
/// restore, setup rerun or branch rename runs meanwhile. Refused while an
/// agent works or waits for the user, or a setup script runs. Each live
/// workspace's actions, spotlight and terminals are stopped before its
/// folder moves, and its idle agents restart at the new path on their next
/// message.
async fn move_root(d: &Arc<Daemon>, new_root: String) -> ApiResult<Job> {
    let new_root = crate::paths::expand_home(new_root.trim());
    if !new_root.is_absolute() {
        return Err(ApiError::invalid_params("newRoot must be an absolute path"));
    }
    // Creates hold the lock for reading until their row is claimed: wait
    // for those in flight; new ones are refused from here on.
    let root_lock = tokio::time::timeout(
        crate::workspace::CLAIM_WAIT,
        d.m3.lifecycle.root_move.clone().write_owned(),
    )
    .await
    .map_err(|_| {
        ApiError::invalid_state(
            "a workspace is being created or the workspaces folder is already moving; try again when it's done",
        )
    })?;
    let settings = d.settings().await?;
    let old_root = crate::paths::workspaces_root(&settings.workspaces_root)
        .map_err(|e| ApiError::invalid_state(format!("workspaces root unusable: {e}")))?;
    if old_root == new_root {
        return Err(ApiError::invalid_params(
            "that is already the workspaces folder",
        ));
    }
    if crate::paths::is_inside(&old_root, &new_root) {
        return Err(ApiError::invalid_params(
            "the new folder can't be inside the current one",
        ));
    }
    // Claim every workspace under the old root for the whole job. One being
    // created, archived or restored is refused at once; one finishing its
    // last step (a create sending its task) is waited for.
    let all = d.store.read_async(|r| r.list_workspaces(None)).await?;
    let under: Vec<&Workspace> = all
        .iter()
        .filter(|w| Path::new(&w.path).starts_with(&old_root))
        .collect();
    if let Some(w) = under.iter().find(|w| busy_state(w.state)) {
        return Err(ApiError::invalid_state(format!(
            "{} is being created or archived; try again when it's done",
            w.title
        )));
    }
    let mut claims = Vec::new();
    for ws in under {
        let claim = d
            .claim_workspace_wait(&ws.id, crate::workspace::CLAIM_WAIT)
            .await
            .map_err(|_| {
                ApiError::invalid_state(format!(
                    "another operation is running on {}; try again when it's done",
                    ws.title
                ))
            })?;
        claims.push(claim);
    }
    // Read again under the claims: nothing changes them from here on.
    let (workspaces, sessions) = d
        .store
        .read_async(|r| Ok((r.list_workspaces(None)?, r.list_sessions(None)?)))
        .await?;
    let workspaces: Vec<Workspace> = workspaces
        .into_iter()
        .filter(|w| Path::new(&w.path).starts_with(&old_root))
        .collect();
    if let Some(w) = workspaces.iter().find(|w| busy_state(w.state)) {
        return Err(ApiError::invalid_state(format!(
            "{} is being created or archived; try again when it's done",
            w.title
        )));
    }
    let live_ids: HashSet<&str> = workspaces
        .iter()
        .filter(|w| w.state != WorkspaceState::Archived)
        .map(|w| w.id.as_str())
        .collect();
    let title_of = |id: &str| {
        workspaces
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.title.clone())
            .unwrap_or_default()
    };
    for s in sessions
        .iter()
        .filter(|s| live_ids.contains(s.workspace_id.as_str()))
    {
        let busy = !matches!(s.status, SessionStatus::Idle | SessionStatus::Error)
            || match d.live_session(&s.id) {
                Some(h) => h.is_busy().await,
                None => false,
            };
        if busy {
            return Err(ApiError::invalid_state(format!(
                "an agent is working or waiting for you in {}; stop it before moving the workspaces folder",
                title_of(&s.workspace_id)
            )));
        }
    }
    if let Some(id) = live_ids.iter().find(|id| setup::is_running(d, id)) {
        return Err(ApiError::invalid_state(format!(
            "the setup script is running in {}; stop it before moving the workspaces folder",
            title_of(id)
        )));
    }
    Ok(super::jobs::spawn_with(
        d,
        "rootMove",
        "Moving workspaces",
        false,
        move |ctx| async move {
            // Released when the job ends.
            let _root_lock = root_lock;
            let _claims = claims;
            let d = ctx.daemon().clone();
            std::fs::create_dir_all(&new_root)?;
            let repos: HashMap<String, mx_proto::Repo> = d
                .store
                .read_async(|r| {
                    Ok(r.list_repos()?
                        .into_iter()
                        .map(|r| (r.id.clone(), r))
                        .collect())
                })
                .await?;
            let total = workspaces.len().max(1) as f64;
            // One failure doesn't stop the others; the new root is saved
            // either way (a workspace keeps working at its recorded path)
            // and the job reports what stayed behind.
            let mut not_moved: Vec<String> = Vec::new();
            for (i, ws) in workspaces.iter().enumerate() {
                let old = PathBuf::from(&ws.path);
                let Ok(rel) = old.strip_prefix(&old_root) else {
                    continue;
                };
                let new = new_root.join(rel);
                ctx.progress(format!("Moving {}", ws.title), Some(i as f64 / total));
                let live = ws.state != WorkspaceState::Archived && old.is_dir();
                let ws_sessions: Vec<&str> = sessions
                    .iter()
                    .filter(|s| s.workspace_id == ws.id)
                    .map(|s| s.id.as_str())
                    .collect();
                if live {
                    let Some(repo) = repos.get(&ws.repo_id) else {
                        continue;
                    };
                    if let Err(why) = release_worktree(&d, &ws.id, &ws_sessions).await {
                        not_moved.push(format!("{} ({why})", ws.title));
                        continue;
                    }
                    let (rp, o, n) = (PathBuf::from(&repo.path), old.clone(), new.clone());
                    let moved = crate::error::blocking(move || -> ApiResult<()> {
                        if let Some(parent) = n.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        mx_git::cmd::Cmd::git(&rp)
                            .args(["worktree", "move"])
                            .arg(&o)
                            .arg(&n)
                            .run()?;
                        Ok(())
                    })
                    .await;
                    if let Err(e) = moved {
                        tracing::warn!(workspace = %ws.id, "not moved: {}", e.message());
                        not_moved.push(format!("{} ({})", ws.title, e.message()));
                        continue;
                    }
                    remove_dangling_aliases(&old, &new);
                }
                let id = ws.id.clone();
                let path = new.to_string_lossy().into_owned();
                d.store
                    .write_async(move |w| {
                        w.update_workspace(
                            &id,
                            WorkspacePatch {
                                path: Some(path),
                                ..Default::default()
                            },
                        )
                    })
                    .await?;
                d.state_changed();
                if live {
                    // A query started while the folder moved has the old
                    // path: stop it (when idle) so the next message starts
                    // one here.
                    for sid in &ws_sessions {
                        if let Some(h) = d.live_session(sid) {
                            let _ = h.stop_agent().await;
                        }
                    }
                    if let Err(e) = branch::ensure_alias(&d, &ws.id).await {
                        tracing::warn!(workspace = %ws.id, "alias not recreated: {}", e.message());
                    }
                }
            }
            let root = new_root.to_string_lossy().into_owned();
            d.store
                .write_async(move |w| {
                    w.update_settings(&mx_proto::SettingsPatch {
                        workspaces_root: Some(root),
                        ..Default::default()
                    })
                })
                .await?;
            d.state_changed();
            // File watchers follow a path, not the folder: watch the moved
            // worktrees again (only those a client still watches).
            d.m3.panel.watch.clear();
            for ws in workspaces
                .iter()
                .filter(|w| w.state != WorkspaceState::Archived)
            {
                crate::m3::panel::watch::ensure(&d, &ws.id);
            }
            if !not_moved.is_empty() {
                return Err(ApiError::invalid_state(format!(
                    "the workspaces folder changed, but {} workspace{} stayed in the old folder: {}",
                    not_moved.len(),
                    if not_moved.len() == 1 { "" } else { "s" },
                    not_moved.join("; ")
                )));
            }
            Ok(None)
        },
    ))
}

/// A lifecycle operation is under way in this state.
fn busy_state(s: WorkspaceState) -> bool {
    matches!(
        s,
        WorkspaceState::Initializing | WorkspaceState::SettingUp | WorkspaceState::Archiving
    )
}

/// Lets go of a worktree before it moves: its idle agents stop (they start
/// again at the new path on the next message), its actions and spotlight
/// stop, and its terminals close. Fails when an agent started working
/// since the move was accepted.
async fn release_worktree(d: &Arc<Daemon>, ws_id: &str, sessions: &[&str]) -> Result<(), String> {
    for sid in sessions {
        if let Some(h) = d.live_session(sid)
            && h.stop_agent().await.is_err()
        {
            return Err("an agent started working".to_owned());
        }
    }
    if let Err(e) = crate::m3::panel::spotlight::stop(d, ws_id).await {
        return Err(e.message().to_owned());
    }
    crate::m3::panel::actions::forget(d, ws_id).await;
    d.ptys.close_workspace(ws_id).await;
    Ok(())
}

/// Aliases of a moved worktree point at its old path: drop them.
fn remove_dangling_aliases(old: &Path, _new: &Path) {
    let Some(parent) = old.parent() else { return };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_type().is_ok_and(|t| t.is_symlink())
            && std::fs::read_link(e.path()).is_ok_and(|t| t == old)
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub fn features(_d: &Daemon) -> Vec<&'static str> {
    use mx_proto::features::m3::*;
    vec![
        REPO_META,
        CLONE,
        QUICK_START,
        GITHUB,
        CREATE_FROM,
        DRAFT_ATTACHMENTS,
        ENV,
        SETUP_CONTROL,
        WORKSPACE_DELETE,
        RESTORE_NEW_BRANCH,
        BULK_ARCHIVE,
        TARGET_BRANCH,
        BRANCH_RENAME,
        DISK,
        ROOT_MOVE,
        CITIES,
    ]
}

pub fn start(d: &Arc<Daemon>) {
    let d2 = d.clone();
    tokio::spawn(async move {
        setup::recover(&d2).await;
        create::prune_drafts(&d2);
    });
    tokio::spawn(branch::poller(d.clone()));
}

pub async fn shutdown(_d: &Arc<Daemon>) {}
