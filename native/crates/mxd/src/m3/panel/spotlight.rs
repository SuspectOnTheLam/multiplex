//! Spotlight (protocols §5.4.2): `spotlight.start/stop`, a debounced
//! (500 ms) watcher syncing the worktree into the repository root, restore
//! on stop and on graceful shutdown, and orphan recovery at daemon start.
//! The git side is `mx_git::spotlight`; the spotlight key is the repo id.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mx_git::spotlight as git;
use mx_proto::m3::panel::{SpotlightState, SpotlightStateKind};
use mx_proto::m3::shared::ToastLevel;
use mx_proto::{ErrorReason, Repo, Workspace};
use mx_store::Queries;

use super::watch::DirWatcher;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};

/// Debounce of worktree changes before a sync.
pub const SYNC_DEBOUNCE: Duration = Duration::from_millis(500);

struct Spot {
    repo_id: String,
    root: PathBuf,
    state: SpotlightState,
    _watcher: Option<DirWatcher>,
}

/// Active spotlights, by workspace id.
#[derive(Default)]
pub struct Spotlights {
    inner: Mutex<HashMap<String, Spot>>,
    /// Serializes git work on the roots. Held as an owned guard that moves
    /// into the blocking git call, so a cancelled caller (a dropped watcher
    /// or RPC future) can't release it while git still writes the root.
    git: Arc<tokio::sync::Mutex<()>>,
}

impl Spotlights {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Spot>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `Workspace.spotlight`, absent while off.
    pub fn state(&self, ws_id: &str) -> Option<SpotlightState> {
        self.lock().get(ws_id).map(|s| s.state.clone())
    }

    /// Runs `f` on the blocking pool while holding the git lock. The lock is
    /// released only when `f` returns, even if this future is dropped.
    async fn git_work<T, F>(&self, f: F) -> ApiResult<T>
    where
        F: FnOnce() -> ApiResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let guard = self.git.clone().lock_owned().await;
        blocking(move || {
            let r = f();
            drop(guard);
            r
        })
        .await
    }

    fn set(&self, ws_id: &str, f: impl FnOnce(&mut SpotlightState)) {
        if let Some(s) = self.lock().get_mut(ws_id) {
            f(&mut s.state);
        }
    }
}

fn kinded(kind: &str, message: impl Into<String>) -> ApiError {
    ApiError::kinded(ErrorReason::InvalidState, kind, message)
}

/// `spotlight.start`.
pub async fn start(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<SpotlightState> {
    let (ws, repo) = super::load(d, ws_id).await?;
    let worktree = super::worktree_of(&ws)?;
    // A project workspace's folder is not a worktree of one repository
    // (its actions run in the members' worktrees).
    if ws.project_id.is_some() {
        return Err(kinded(
            "projectWorkspace",
            "Spotlight works with single-repository workspaces.",
        ));
    }
    {
        let g = d.m3.panel.spotlight.lock();
        if let Some(s) = g.get(ws_id) {
            return Ok(s.state.clone());
        }
        if g.values().any(|s| s.repo_id == repo.id) {
            return Err(kinded(
                "otherWorkspace",
                "Another workspace of this repository is in spotlight. Stop it first.",
            ));
        }
    }
    let root = PathBuf::from(&repo.path);
    {
        let (root, key) = (root.clone(), repo.id.clone());
        let problem =
            d.m3.panel
                .spotlight
                .git_work(move || -> ApiResult<Option<git::RootProblem>> {
                    // A spotlight left behind is restored first.
                    if git::is_pending(&root, &key)? {
                        git::restore(&root, &key)?;
                    }
                    Ok(git::check_root(&root)?)
                })
                .await?;
        if let Some(p) = problem {
            return Err(kinded(p.kind(), p.message()));
        }
    }
    {
        let mut g = d.m3.panel.spotlight.lock();
        // Another start of this repo won the race while the root was checked.
        if let Some(s) = g.get(ws_id) {
            return Ok(s.state.clone());
        }
        if g.values().any(|s| s.repo_id == repo.id) {
            return Err(kinded(
                "otherWorkspace",
                "Another workspace of this repository is in spotlight. Stop it first.",
            ));
        }
        g.insert(
            ws_id.to_owned(),
            Spot {
                repo_id: repo.id.clone(),
                root: root.clone(),
                state: SpotlightState {
                    state: SpotlightStateKind::Starting,
                    ..Default::default()
                },
                _watcher: None,
            },
        );
    }
    super::publish_workspace(d, ws_id).await;
    let first = {
        let (root, wt, key) = (root.clone(), worktree.clone(), repo.id.clone());
        d.m3.panel
            .spotlight
            .git_work(move || -> ApiResult<()> {
                git::begin(&root, &key)?;
                git::sync(&root, &wt, &key)?;
                Ok(())
            })
            .await
    };
    if let Err(e) = first {
        let (root, key) = (root.clone(), repo.id.clone());
        let _ =
            d.m3.panel
                .spotlight
                .git_work(move || Ok(git::restore(&root, &key)?))
                .await;
        d.m3.panel.spotlight.lock().remove(ws_id);
        super::publish_workspace(d, ws_id).await;
        return Err(kinded(
            "syncFailed",
            format!("Couldn't sync to the repository root: {}", e.message()),
        ));
    }
    let watcher = start_watcher(d, &ws, &repo, worktree);
    let state = {
        let mut g = d.m3.panel.spotlight.lock();
        let Some(spot) = g.get_mut(ws_id) else {
            return Err(ApiError::invalid_state("the spotlight was stopped"));
        };
        if spot.state.state == SpotlightStateKind::Stopping {
            return Err(ApiError::invalid_state("the spotlight was stopped"));
        }
        spot.state = SpotlightState {
            state: SpotlightStateKind::On,
            last_sync_at: Some(crate::now_ms()),
            ..Default::default()
        };
        spot._watcher = watcher;
        spot.state.clone()
    };
    super::publish_workspace(d, ws_id).await;
    Ok(state)
}

fn start_watcher(
    d: &Arc<Daemon>,
    ws: &Workspace,
    repo: &Repo,
    worktree: PathBuf,
) -> Option<DirWatcher> {
    let weak = Arc::downgrade(d);
    let ws_id = ws.id.clone();
    let root = PathBuf::from(&repo.path);
    let key = repo.id.clone();
    let wt = worktree.clone();
    let r = DirWatcher::start(&worktree, SYNC_DEBOUNCE, true, move |_batch| {
        let weak = weak.clone();
        let (ws_id, root, key, wt) = (ws_id.clone(), root.clone(), key.clone(), wt.clone());
        async move {
            if let Some(d) = weak.upgrade() {
                sync_now(&d, &ws_id, root, wt, key).await;
            }
        }
    });
    match r {
        Ok(w) => Some(w),
        Err(e) => {
            tracing::warn!(workspace = %ws.id, "spotlight watcher: {e}");
            None
        }
    }
}

/// Whether a sync may still run for the workspace: in spotlight and not
/// being stopped (or failed to restore).
fn may_sync(d: &Daemon, ws_id: &str) -> bool {
    d.m3.panel.spotlight.state(ws_id).is_some_and(|s| {
        s.state != SpotlightStateKind::Stopping && s.error_kind.as_deref() != Some("restoreFailed")
    })
}

async fn sync_now(d: &Arc<Daemon>, ws_id: &str, root: PathBuf, wt: PathBuf, key: String) {
    if !may_sync(d, ws_id) {
        return;
    }
    let spot = &d.m3.panel.spotlight;
    let guard = spot.git.clone().lock_owned().await;
    // Stopped while waiting for the lock?
    if !may_sync(d, ws_id) {
        return;
    }
    spot.set(ws_id, |s| s.state = SpotlightStateKind::Syncing);
    super::publish_workspace(d, ws_id).await;
    // The guard moves into the blocking call: if the watcher is dropped
    // (stop) while git writes the root, `stop` waits for the write to end
    // before it restores.
    let r = blocking(move || {
        let r = git::sync(&root, &wt, &key);
        drop(guard);
        r
    })
    .await;
    spot.set(ws_id, |s| {
        if s.state == SpotlightStateKind::Stopping {
            return;
        }
        match &r {
            Ok(_) => {
                s.state = SpotlightStateKind::On;
                s.last_sync_at = Some(crate::now_ms());
                s.error = None;
                s.error_kind = None;
            }
            Err(e) => {
                s.state = SpotlightStateKind::Error;
                s.error = Some(e.message().to_owned());
                s.error_kind = Some("syncFailed".to_owned());
            }
        }
    });
    super::publish_workspace(d, ws_id).await;
}

/// `spotlight.stop`: restores the root. Not in spotlight is not an error.
pub async fn stop(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<()> {
    let (root, key) = {
        let mut g = d.m3.panel.spotlight.lock();
        let Some(spot) = g.get_mut(ws_id) else {
            return Ok(());
        };
        spot.state.state = SpotlightStateKind::Stopping;
        // Dropping the watcher stops further syncs.
        spot._watcher = None;
        (spot.root.clone(), spot.repo_id.clone())
    };
    super::publish_workspace(d, ws_id).await;
    // Waits for an in-flight sync to finish writing the root.
    let r =
        d.m3.panel
            .spotlight
            .git_work(move || Ok(git::restore(&root, &key)?))
            .await;
    match r {
        Ok(()) => {
            d.m3.panel.spotlight.lock().remove(ws_id);
            super::publish_workspace(d, ws_id).await;
            Ok(())
        }
        Err(e) => {
            d.m3.panel.spotlight.set(ws_id, |s| {
                s.state = SpotlightStateKind::Error;
                s.error = Some(e.message().to_owned());
                s.error_kind = Some("restoreFailed".to_owned());
            });
            super::publish_workspace(d, ws_id).await;
            Err(kinded(
                "restoreFailed",
                format!("Couldn't restore the repository root: {}", e.message()),
            ))
        }
    }
}

/// Graceful shutdown: every spotlight restores its root.
pub async fn shutdown(d: &Arc<Daemon>) {
    let ids: Vec<String> = d.m3.panel.spotlight.lock().keys().cloned().collect();
    for id in ids {
        if let Err(e) = stop(d, &id).await {
            tracing::warn!(workspace = %id, "spotlight restore at shutdown: {}", e.message());
        }
    }
}

/// At daemon start: a spotlight left behind by a crash is restored, with a
/// toast.
pub fn start_recovery(d: &Arc<Daemon>) {
    let d = d.clone();
    tokio::spawn(async move {
        let Ok(repos) = d.store.read_async(|r| r.list_repos()).await else {
            return;
        };
        for repo in repos {
            let root = PathBuf::from(&repo.path);
            if !root.is_dir() {
                continue;
            }
            let key = repo.id.clone();
            let r = blocking(move || -> ApiResult<bool> {
                if !git::is_pending(&root, &key)? {
                    return Ok(false);
                }
                git::restore(&root, &key)?;
                Ok(true)
            })
            .await;
            match r {
                Ok(true) => {
                    let name = repo.display_name.clone().unwrap_or(repo.name.clone());
                    // Clients connect after the daemon starts: wait for one.
                    for _ in 0..240 {
                        if d.hub.has_subscribers(&mx_proto::Topic::Notifications) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    crate::m3::toast::send(
                        &d,
                        crate::m3::toast::toast(
                            ToastLevel::Warning,
                            format!("Restored {name} after spotlight"),
                            Some(
                                "Multiplex stopped while a workspace was in spotlight, so the \
                                 repository root was put back as it was before."
                                    .to_owned(),
                            ),
                        ),
                    );
                }
                Ok(false) => {}
                Err(e) => tracing::warn!(repo = %repo.id, "spotlight recovery: {}", e.message()),
            }
        }
    });
}
