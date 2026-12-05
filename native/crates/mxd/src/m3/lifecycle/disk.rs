//! Disk usage (feature `disk`; protocols §5.4.1): `disk.scan` and
//! `disk.cleanup` jobs, for Settings › Disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mx_proto::m3::lifecycle::{
    DiskCategory, DiskCleanupItem, DiskCleanupJobResult, DiskCleanupParams, DiskReport,
    FolderOwner, WorkspaceFolderUsage,
};
use mx_proto::m3::shared::Job;
use mx_proto::{Workspace, WorkspaceState};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::m3::jobs;

/// Bytes under `path` (files only; symlinks are not followed).
pub fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

/// A project workspace's folder (`<root>/<project>/<dir>/`): not a
/// worktree itself, but holding member worktrees (a `.git` file each).
fn is_project_folder(p: &Path) -> bool {
    if p.join(".git").exists() {
        return false;
    }
    std::fs::read_dir(p).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink())
                && e.path().join(".git").is_file()
        })
    })
}

/// Which workspace owns each folder under the workspaces root.
fn classify(root: &Path, workspaces: &[Workspace]) -> Vec<(PathBuf, FolderOwner, Option<String>)> {
    let by_path: HashMap<PathBuf, &Workspace> = workspaces
        .iter()
        .map(|w| (PathBuf::from(&w.path), w))
        .collect();
    let mut out = Vec::new();
    let Ok(repos) = std::fs::read_dir(root) else {
        return out;
    };
    for repo_dir in repos.flatten() {
        if !repo_dir.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(repo_dir.path()) else {
            continue;
        };
        for e in entries.flatten() {
            // Aliases are symlinks: not folders of their own.
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            let (owner, id) = match by_path.get(&p) {
                Some(w) if w.state == WorkspaceState::Archived => {
                    (FolderOwner::Archived, Some(w.id.clone()))
                }
                Some(w) => (FolderOwner::Active, Some(w.id.clone())),
                None if p.join(".git").is_file() => (FolderOwner::Orphaned, None),
                None if is_project_folder(&p) => (FolderOwner::Orphaned, None),
                None => (FolderOwner::Unknown, None),
            };
            out.push((p, owner, id));
        }
    }
    out
}

/// The report (blocking).
pub fn scan(data_dir: &Path, root: Option<&Path>, workspaces: &[Workspace]) -> DiskReport {
    let mut categories = Vec::new();
    let mut add = |id: &str, label: &str, bytes: u64| {
        categories.push(DiskCategory {
            id: id.to_owned(),
            label: label.to_owned(),
            bytes,
        })
    };
    add("logs", "Logs", dir_size(&data_dir.join("logs")));
    add(
        "caches",
        "Caches",
        dir_size(&data_dir.join("cache")) + dir_size(&data_dir.join("icons")),
    );
    add(
        "draftAttachments",
        "Draft attachments",
        dir_size(&data_dir.join("drafts")),
    );
    add(
        "archivedScratch",
        "Kept files of archived workspaces",
        dir_size(&data_dir.join("archived")),
    );
    add("database", "Database", {
        ["multiplex.db", "multiplex.db-wal", "multiplex.db-shm"]
            .iter()
            .map(|f| dir_size(&data_dir.join(f)))
            .sum()
    });
    let mut folders = Vec::new();
    if let Some(root) = root {
        for (p, owner, id) in classify(root, workspaces) {
            folders.push(WorkspaceFolderUsage {
                bytes: dir_size(&p),
                path: p.to_string_lossy().into_owned(),
                owner,
                workspace_id: id,
            });
        }
    }
    folders.sort_by_key(|f| std::cmp::Reverse(f.bytes));
    let ws_total: u64 = folders.iter().map(|f| f.bytes).sum();
    let orphaned: u64 = folders
        .iter()
        .filter(|f| f.owner == FolderOwner::Orphaned)
        .map(|f| f.bytes)
        .sum();
    add("workspaces", "Workspaces", ws_total - orphaned);
    add("orphanedWorkspaces", "Orphaned workspace folders", orphaned);
    DiskReport {
        total_bytes: categories.iter().map(|c| c.bytes).sum(),
        categories,
        workspace_folders: folders,
    }
}

async fn inputs(d: &Daemon) -> ApiResult<(PathBuf, Option<PathBuf>, Vec<Workspace>)> {
    let (settings, workspaces) = d
        .store
        .read_async(|r| Ok((r.get_settings()?, r.list_workspaces(None)?)))
        .await?;
    let root = crate::paths::workspaces_root(&settings.workspaces_root).ok();
    Ok((d.paths.data_dir.clone(), root, workspaces))
}

/// `disk.scan`.
pub fn start_scan(d: &Arc<Daemon>) -> Job {
    jobs::spawn(d, "diskScan", "Measuring disk usage", |ctx| async move {
        let (data, root, workspaces) = inputs(ctx.daemon()).await?;
        ctx.progress("Measuring folders…", None);
        let report = crate::error::blocking(move || {
            Ok::<_, ApiError>(scan(&data, root.as_deref(), &workspaces))
        })
        .await?;
        Ok(Some(serde_json::to_value(report)?))
    })
}

/// `disk.cleanup`. Orphaned folders are only removed when listed in
/// `paths` and still orphaned (linked worktrees of no workspace).
pub fn start_cleanup(d: &Arc<Daemon>, p: DiskCleanupParams) -> Job {
    jobs::spawn(
        d,
        "diskCleanup",
        "Cleaning up disk space",
        move |ctx| async move {
            let d = ctx.daemon().clone();
            let (data, root, workspaces) = inputs(&d).await?;
            let mut freed = 0u64;
            for item in &p.items {
                if ctx.is_cancelled() {
                    break;
                }
                match item {
                    DiskCleanupItem::Logs => {
                        ctx.progress("Removing old logs…", None);
                        freed += remove_children(&data.join("logs"), |name| {
                            // Keep the live logs; drop rotated ones.
                            name.contains(".log.") || name.ends_with(".old")
                        });
                    }
                    DiskCleanupItem::Caches => {
                        ctx.progress("Clearing caches…", None);
                        freed += remove_children(&data.join("cache"), |_| true);
                    }
                    DiskCleanupItem::DraftAttachments => {
                        ctx.progress("Removing old draft attachments…", None);
                        freed += super::create::prune_drafts(&d);
                    }
                    DiskCleanupItem::ArchivedScratch => {
                        ctx.progress("Removing kept files of archived workspaces…", None);
                        // Only for workspaces that are still archived or gone.
                        let live: std::collections::HashSet<String> = workspaces
                            .iter()
                            .filter(|w| w.state != WorkspaceState::Archived)
                            .map(|w| w.id.clone())
                            .collect();
                        freed +=
                            remove_children(&data.join("archived"), |name| !live.contains(name));
                    }
                    DiskCleanupItem::OrphanedWorkspaces => {
                        let Some(root) = &root else { continue };
                        let wanted: Vec<String> = p.paths.clone().unwrap_or_default();
                        for (path, owner, _) in classify(root, &workspaces) {
                            if owner != FolderOwner::Orphaned
                                || !wanted.iter().any(|w| Path::new(w) == path)
                                || !crate::paths::is_inside(root, &path)
                            {
                                continue;
                            }
                            ctx.progress(format!("Removing {}…", path.display()), None);
                            let bytes = dir_size(&path);
                            if std::fs::remove_dir_all(&path).is_ok() {
                                freed += bytes;
                            }
                        }
                    }
                }
            }
            Ok(Some(serde_json::to_value(DiskCleanupJobResult {
                freed_bytes: freed,
            })?))
        },
    )
}

/// Removes the entries of `dir` whose name passes `keep_out`; returns bytes.
fn remove_children(dir: &Path, remove: impl Fn(&str) -> bool) -> u64 {
    let mut freed = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !remove(&name) {
            continue;
        }
        let p = e.path();
        let bytes = dir_size(&p);
        let r = if e.file_type().is_ok_and(|t| t.is_dir()) {
            std::fs::remove_dir_all(&p)
        } else {
            std::fs::remove_file(&p)
        };
        if r.is_ok() {
            freed += bytes;
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_scan() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("logs")).unwrap();
        std::fs::write(data.join("logs/daemon.log"), vec![0u8; 100]).unwrap();
        let root = dir.path().join("ws");
        std::fs::create_dir_all(root.join("repo/tacoma")).unwrap();
        std::fs::write(root.join("repo/tacoma/a"), vec![0u8; 10]).unwrap();
        std::fs::create_dir_all(root.join("repo/orphan")).unwrap();
        std::fs::write(root.join("repo/orphan/.git"), "gitdir: x").unwrap();
        std::os::unix::fs::symlink(root.join("repo/tacoma"), root.join("repo/alias")).unwrap();
        // A project folder whose workspace row is gone: its member
        // worktrees sit one level deeper.
        std::fs::create_dir_all(root.join("proj/oslo/api")).unwrap();
        std::fs::write(root.join("proj/oslo/api/.git"), "gitdir: y").unwrap();
        let r = scan(&data, Some(&root), &[]);
        assert!(
            r.workspace_folders
                .iter()
                .any(|f| { f.owner == FolderOwner::Orphaned && f.path.ends_with("proj/oslo") })
        );
        assert_eq!(
            r.categories.iter().find(|c| c.id == "logs").unwrap().bytes,
            100
        );
        assert_eq!(r.workspace_folders.len(), 3, "the alias is not a folder");
        assert!(
            r.workspace_folders
                .iter()
                .any(|f| f.owner == FolderOwner::Orphaned)
        );
        assert_eq!(dir_size(&root.join("repo/alias")), 0);
    }
}
