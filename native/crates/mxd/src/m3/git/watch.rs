//! The gitdir watcher (protocols.md §5.4.4 "Watcher"): for every live
//! worktree it watches `<gitdir>/HEAD` and the branch's refs, and after
//! 500 ms of quiet refreshes the workspace's stats, drops its cached PR and
//! asks the PR poller for an early look.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mx_proto::WorkspaceState;
use mx_store::Queries;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::daemon::Daemon;
use crate::error::blocking;

/// Quiet time before a burst of ref changes is acted on.
pub const DEBOUNCE: Duration = Duration::from_millis(500);
/// How often the set of watched worktrees is brought up to date.
const RESYNC: Duration = Duration::from_secs(15);

/// One workspace's watch.
struct Watch {
    _watcher: RecommendedWatcher,
    path: String,
    /// The branch the watcher's filter matches; a rename re-creates it.
    branch: String,
}

#[derive(Default)]
pub struct WatchState {
    watches: Mutex<HashMap<String, Watch>>,
    /// Workspaces whose refs moved since the poller last looked.
    poll_requests: Mutex<HashSet<String>>,
}

/// Whether the watcher asked for an early PR poll of `ws_id` (consumes it).
pub fn take_poll_request(d: &Daemon, ws_id: &str) -> bool {
    d.m3.git
        .watch
        .poll_requests
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(ws_id)
}

/// Whether a changed file matters for a workspace on `branch`: its gitdir's
/// `HEAD`, or the branch's local or remote-tracking ref. A remote's `HEAD`
/// (`refs/remotes/origin/HEAD`) is shared by every workspace and ignored.
pub fn relevant(path: &Path, branch: &str) -> bool {
    let s = path.to_string_lossy();
    if s.ends_with(".lock") {
        return false;
    }
    if path
        .file_name()
        .is_some_and(|n| n == "HEAD" || n == "ORIG_HEAD")
    {
        return !s.contains("/logs/") && !s.contains("/refs/");
    }
    !branch.is_empty()
        && (s.ends_with(&format!("/refs/heads/{branch}"))
            || s.contains("/refs/remotes/") && s.ends_with(&format!("/{branch}")))
}

/// Starts the watcher loop (once, at daemon start).
pub fn start(d: &Arc<Daemon>) {
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(debounce_loop(d.clone(), rx));
    let d = d.clone();
    tokio::spawn(async move {
        let mut shutdown = d.shutdown_signal();
        loop {
            resync(&d, &tx).await;
            tokio::select! {
                _ = tokio::time::sleep(RESYNC) => {}
                _ = shutdown.changed() => {
                    if *shutdown.borrow() { break; }
                }
            }
            if d.is_shutting_down() {
                break;
            }
        }
        d.m3.git
            .watch
            .watches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    });
}

/// Watches every ready worktree not watched yet; drops the others.
async fn resync(d: &Arc<Daemon>, tx: &mpsc::UnboundedSender<String>) {
    let Ok(all) = d.store.read_async(|r| r.list_workspaces(None)).await else {
        return;
    };
    // M4 git: each member of a project workspace is watched on its own
    // (keys `<workspaceId>#<repoId>`; the primary keeps the workspace id).
    let live: HashMap<String, (String, String)> = all
        .into_iter()
        .filter(|w| w.state == WorkspaceState::Ready)
        .flat_map(|w| crate::m4::git::member::watch_targets(&w))
        .filter(|(_, path, _)| Path::new(path).is_dir())
        .map(|(key, path, branch)| (key, (path, branch)))
        .collect();
    {
        let mut watches =
            d.m3.git
                .watch
                .watches
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        // A moved worktree or a renamed branch gets a new watcher.
        watches.retain(|id, w| {
            live.get(id)
                .is_some_and(|(p, b)| *p == w.path && *b == w.branch)
        });
    }
    for (id, (path, branch)) in live {
        let known =
            d.m3.git
                .watch
                .watches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&id);
        if known {
            continue;
        }
        let p = PathBuf::from(&path);
        let dirs = blocking(move || -> mx_git::Result<(PathBuf, PathBuf)> {
            Ok((mx_git::repo::git_dir(&p)?, mx_git::repo::common_dir(&p)?))
        })
        .await;
        let Ok((git_dir, common)) = dirs else {
            continue;
        };
        let (tx2, wid, br) = (tx.clone(), id.clone(), branch.clone());
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res
                && ev.paths.iter().any(|p| relevant(p, &br))
            {
                let _ = tx2.send(wid.clone());
            }
        });
        let Ok(mut watcher) = watcher else {
            continue;
        };
        let ok = watcher.watch(&git_dir, RecursiveMode::NonRecursive).is_ok();
        let refs = common.join("refs");
        let _ = watcher.watch(&refs, RecursiveMode::Recursive);
        if ok {
            d.m3.git
                .watch
                .watches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    id,
                    Watch {
                        _watcher: watcher,
                        path,
                        branch,
                    },
                );
        }
    }
}

async fn debounce_loop(d: Arc<Daemon>, mut rx: mpsc::UnboundedReceiver<String>) {
    let mut pending: HashSet<String> = HashSet::new();
    loop {
        let got = if pending.is_empty() {
            rx.recv().await
        } else {
            match tokio::time::timeout(DEBOUNCE, rx.recv()).await {
                Ok(v) => v,
                Err(_) => {
                    for id in pending.drain() {
                        changed(&d, &id).await;
                    }
                    continue;
                }
            }
        };
        match got {
            Some(id) => {
                pending.insert(id);
            }
            None => return,
        }
    }
}

/// A workspace's (or a member's: `key` is `<workspaceId>#<repoId>`) HEAD
/// or refs moved.
async fn changed(d: &Arc<Daemon>, key: &str) {
    let (ws_id, _) = crate::m4::git::member::split_key(key);
    tracing::debug!(workspace = key, "git refs changed");
    d.m2.workspace_changed(ws_id);
    crate::m2::prs::forget(d, key);
    d.m3.git
        .watch
        .poll_requests
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.to_owned());
    d.refresh_workspace_stats(ws_id).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_changes_matter() {
        let b = "feature/x";
        assert!(relevant(Path::new("/r/.git/worktrees/w/HEAD"), b));
        assert!(relevant(Path::new("/r/.git/refs/heads/feature/x"), b));
        assert!(relevant(
            Path::new("/r/.git/refs/remotes/origin/feature/x"),
            b
        ));
        assert!(!relevant(Path::new("/r/.git/refs/heads/feature/y"), b));
        assert!(!relevant(Path::new("/r/.git/refs/heads/feature/x.lock"), b));
        assert!(!relevant(Path::new("/r/.git/worktrees/w/index"), b));
        assert!(!relevant(Path::new("/r/.git/logs/HEAD"), b));
        assert!(!relevant(Path::new("/r/.git/refs/remotes/origin/HEAD"), b));
        assert!(relevant(Path::new("/r/.git/HEAD"), b));
    }
}
