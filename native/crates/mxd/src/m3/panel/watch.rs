//! FS watching (protocols §5.4.2 "FS watch"): while a client subscribes to
//! `workspace:<id>`, the worktree is watched (FSEvents, `.git/` ignored),
//! debounced 300 ms, and published as `fsChanged` (plus `artifacts` when
//! something under `.multiplex/` changed). Spotlight reuses [`DirWatcher`].

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mx_proto::{EventBody, Topic};
use notify::{RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::daemon::Daemon;

/// Debounce of `fsChanged`.
pub const FS_DEBOUNCE: Duration = Duration::from_millis(300);
/// More changed paths than this in one batch is an overflow (re-list).
pub const MAX_BATCH_PATHS: usize = 500;

/// A batch of changes under a watched folder.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Batch {
    /// Root-relative paths, sorted.
    pub paths: Vec<String>,
    /// Too many changes, or the OS dropped events: re-read everything.
    pub overflow: bool,
}

/// Whether a root-relative path is ignored by watchers.
pub fn ignored_path(rel: &str, skip_scratch: bool) -> bool {
    let first = rel.split('/').next().unwrap_or("");
    first == ".git" || (skip_scratch && first == ".multiplex")
}

/// A recursive watcher with a debounced batch callback. Stops when dropped.
pub struct DirWatcher {
    _watcher: notify::RecommendedWatcher,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl DirWatcher {
    /// Watches `root`; `on_batch` gets each debounced batch of changes
    /// (paths relative to `root`, `.git/` dropped, and `.multiplex/` too
    /// when `skip_scratch`).
    pub fn start<F, Fut>(
        root: &Path,
        debounce: Duration,
        skip_scratch: bool,
        on_batch: F,
    ) -> notify::Result<DirWatcher>
    where
        F: Fn(Batch) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let (tx, mut rx) = mpsc::unbounded_channel::<(Vec<PathBuf>, bool)>();
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
                Ok(ev) => {
                    let rescan = ev.need_rescan();
                    let _ = tx.send((ev.paths, rescan));
                }
                Err(_) => {
                    let _ = tx.send((Vec::new(), true));
                }
            })?;
        watcher.watch(&root, RecursiveMode::Recursive)?;
        let task = tokio::spawn(async move {
            while let Some((paths, rescan)) = rx.recv().await {
                let mut set = BTreeSet::new();
                let mut overflow = rescan;
                collect(&root, paths, skip_scratch, &mut set);
                // Gather everything that arrives within the debounce window.
                let deadline = tokio::time::Instant::now() + debounce;
                loop {
                    match tokio::time::timeout_at(deadline, rx.recv()).await {
                        Ok(Some((paths, rescan))) => {
                            overflow |= rescan;
                            collect(&root, paths, skip_scratch, &mut set);
                        }
                        Ok(None) => return,
                        Err(_) => break,
                    }
                }
                if set.is_empty() && !overflow {
                    continue;
                }
                let overflow = overflow || set.len() > MAX_BATCH_PATHS;
                let paths = if overflow {
                    Vec::new()
                } else {
                    set.into_iter().collect()
                };
                on_batch(Batch { paths, overflow }).await;
            }
        });
        Ok(DirWatcher {
            _watcher: watcher,
            task,
        })
    }
}

fn collect(root: &Path, paths: Vec<PathBuf>, skip_scratch: bool, out: &mut BTreeSet<String>) {
    for p in paths {
        let rel = match p.strip_prefix(root) {
            Ok(r) => r.to_string_lossy().into_owned(),
            // FSEvents reports /private/var… for /var…; try the real path.
            Err(_) => match std::fs::canonicalize(&p)
                .ok()
                .and_then(|c| c.strip_prefix(root).ok().map(|r| r.to_path_buf()))
            {
                Some(r) => r.to_string_lossy().into_owned(),
                None => continue,
            },
        };
        if rel.is_empty() || ignored_path(&rel, skip_scratch) {
            continue;
        }
        out.insert(rel);
    }
}

/// The FS watchers of subscribed workspaces.
#[derive(Default)]
pub struct Watchers {
    map: Mutex<HashMap<String, DirWatcher>>,
}

impl Watchers {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, DirWatcher>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn clear(&self) {
        self.lock().clear();
    }

    pub fn is_watching(&self, ws_id: &str) -> bool {
        self.lock().contains_key(ws_id)
    }
}

/// Starts watching a workspace's worktree if it is not watched yet.
pub fn ensure(d: &Arc<Daemon>, ws_id: &str) {
    if d.m3.panel.watch.is_watching(ws_id) {
        return;
    }
    let d = d.clone();
    let ws_id = ws_id.to_owned();
    tokio::spawn(async move {
        let Ok((ws, _)) = super::load(&d, &ws_id).await else {
            return;
        };
        let Ok(root) = super::worktree_of(&ws) else {
            return;
        };
        let weak = Arc::downgrade(&d);
        let id = ws_id.clone();
        let watcher = DirWatcher::start(&root, FS_DEBOUNCE, false, move |batch| {
            let weak = weak.clone();
            let id = id.clone();
            async move {
                if let Some(d) = weak.upgrade() {
                    publish_batch(&d, &id, batch).await;
                }
            }
        });
        match watcher {
            Ok(w) => {
                // Still wanted? (The client may have gone meanwhile.)
                if d.hub.has_subscribers(&Topic::workspace(ws_id.clone())) {
                    d.m3.panel.watch.lock().entry(ws_id).or_insert(w);
                }
            }
            Err(e) => tracing::warn!(workspace = %ws_id, "watching the worktree: {e}"),
        }
    });
}

async fn publish_batch(d: &Arc<Daemon>, ws_id: &str, batch: Batch) {
    d.m2.workspace_changed(ws_id);
    let artifacts = batch.overflow || batch.paths.iter().any(|p| p.starts_with(".multiplex/"));
    let topic = Topic::workspace(ws_id);
    let visible: Vec<String> = batch
        .paths
        .into_iter()
        .filter(|p| !p.starts_with(".multiplex/tmp/"))
        .collect();
    if batch.overflow || !visible.is_empty() {
        d.hub.publish(
            topic.clone(),
            EventBody::FsChanged {
                paths: visible,
                overflow: batch.overflow,
            },
        );
    }
    if artifacts {
        d.hub.publish(topic, EventBody::Artifacts);
    }
}

/// Stops watching a workspace nobody subscribes to any more.
pub fn release_if_unwatched(d: &Arc<Daemon>, ws_id: &str) {
    // The disconnecting client may still be counted; check after it left.
    let d = d.clone();
    let ws_id = ws_id.to_owned();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if !d.hub.has_subscribers(&Topic::workspace(ws_id.clone())) {
            d.m3.panel.watch.lock().remove(&ws_id);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_git_and_scratch() {
        assert!(ignored_path(".git/index", false));
        assert!(ignored_path(".git", false));
        assert!(!ignored_path(".github/workflows/ci.yml", false));
        assert!(!ignored_path(".multiplex/plans/a.md", false));
        assert!(ignored_path(".multiplex/plans/a.md", true));
        assert!(!ignored_path("src/main.rs", true));
    }

    #[tokio::test]
    async fn batches_changes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _w = DirWatcher::start(dir.path(), Duration::from_millis(150), false, move |b| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(b);
            }
        })
        .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        std::fs::write(dir.path().join(".git/HEAD"), "x").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/b.txt"), "b").unwrap();
        let mut seen = BTreeSet::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !(seen.contains("a.txt") && seen.contains("sub/b.txt")) {
            let b = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("a batch")
                .unwrap();
            assert!(b.paths.iter().all(|p| !p.starts_with(".git")), "{b:?}");
            seen.extend(b.paths);
        }
    }
}
