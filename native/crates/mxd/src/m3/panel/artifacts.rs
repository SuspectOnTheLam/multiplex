//! Artifacts (protocols §5.4.2): files the agent and the user keep under
//! `.multiplex/` (plans, notes, images, HTML), `workspace.artifacts` and
//! `workspace.importArtifact`.
//!
//! On archive ([`preserve`], via `stop_runs`) the artifacts are copied to
//! `<dataDir>/artifacts/<workspaceId>/.multiplex/`, so an archived
//! workspace still lists and reads them (`workspace.readFile` reads
//! `.multiplex/` paths from there).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use base64::Engine;
use mx_proto::local::AttachmentSource;
use mx_proto::m3::panel::{
    ArtifactEntry, ArtifactKind, WorkspaceArtifactsResult, WorkspaceImportArtifactParams,
};
use mx_proto::{EventBody, Topic, WorkspaceState};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};

pub const SCRATCH: &str = ".multiplex";
/// Folders of `.multiplex/` that hold no artifacts.
const SKIP_DIRS: [&str; 3] = ["tmp", "attachments", "restore-aside"];
/// The most artifacts listed.
const MAX_ARTIFACTS: usize = 500;
/// Largest imported or preserved file.
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// The most bytes preserved per workspace.
const MAX_PRESERVE_BYTES: u64 = 200 * 1024 * 1024;

/// Where an archived workspace's artifacts are kept.
pub fn preserved_root(d: &Daemon, ws_id: &str) -> PathBuf {
    d.paths.data_dir.join("artifacts").join(ws_id)
}

fn is_archived(state: WorkspaceState) -> bool {
    matches!(state, WorkspaceState::Archived | WorkspaceState::Archiving)
}

/// The kind of an artifact from its `.multiplex/`-relative path.
pub fn kind_of(rel: &str) -> ArtifactKind {
    let ext = Path::new(rel)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "heic" | "bmp" | "tiff" => {
            ArtifactKind::Image
        }
        "html" | "htm" => ArtifactKind::Html,
        "md" | "markdown" if rel.starts_with("plans/") => ArtifactKind::Plan,
        "md" | "markdown" => ArtifactKind::Markdown,
        "txt" | "log" | "json" | "csv" | "tsv" | "yaml" | "yml" | "toml" | "xml" => {
            ArtifactKind::Text
        }
        _ => ArtifactKind::File,
    }
}

/// The title of a Markdown file (first `# ` heading) or an HTML page
/// (`<title>`), from its first 8 KiB.
pub fn title_of(kind: ArtifactKind, head: &str) -> Option<String> {
    let t = match kind {
        ArtifactKind::Plan | ArtifactKind::Markdown => head
            .lines()
            .map(str::trim)
            .find_map(|l| l.strip_prefix("# "))
            .map(|t| t.trim().to_owned()),
        ArtifactKind::Html => {
            let lower = head.to_lowercase();
            let s = lower.find("<title>")? + "<title>".len();
            let e = lower[s..].find("</title>")? + s;
            Some(head.get(s..e)?.trim().to_owned())
        }
        _ => None,
    }?;
    (!t.is_empty()).then(|| t.chars().take(120).collect())
}

fn mtime_ms(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn read_head(path: &Path) -> String {
    use std::io::Read;
    let mut buf = vec![0u8; 8192];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut buf))
        .unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// Files considered by one scan before sorting; a safety bound for huge
/// trees (the newest [`MAX_ARTIFACTS`] of these are returned).
pub const SCAN_LIMIT: usize = 20_000;

/// The artifacts under `<root>/.multiplex`, newest first, at most
/// [`MAX_ARTIFACTS`] (blocking).
pub fn scan(root: &Path) -> Vec<ArtifactEntry> {
    let scratch = root.join(SCRATCH);
    // Pass 1: names and metadata only.
    let mut found: Vec<(String, String, PathBuf, std::fs::Metadata)> = Vec::new();
    let mut stack = vec![(scratch.clone(), String::new(), 0usize)];
    'walk: while let Some((dir, rel, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if ft.is_dir() {
                if depth == 0 && SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                if depth < 5 {
                    stack.push((e.path(), child, depth + 1));
                }
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            found.push((child, name, e.path(), meta));
            if found.len() >= SCAN_LIMIT {
                break 'walk;
            }
        }
    }
    found.sort_by(|a, b| {
        mtime_ms(&b.3)
            .cmp(&mtime_ms(&a.3))
            .then_with(|| a.0.cmp(&b.0))
    });
    // Pass 2: titles for the newest ones only.
    let mut out = Vec::new();
    for (child, name, path, meta) in found {
        if out.len() >= MAX_ARTIFACTS {
            break;
        }
        let kind = kind_of(&child);
        let head = matches!(
            kind,
            ArtifactKind::Plan | ArtifactKind::Markdown | ArtifactKind::Html
        )
        .then(|| read_head(&path));
        // The seeded todo list counts once it has items.
        if child == "todos.md" && !head.as_deref().is_some_and(|h| h.contains("- [")) {
            continue;
        }
        out.push(ArtifactEntry {
            path: format!("{SCRATCH}/{child}"),
            title: head.as_deref().and_then(|h| title_of(kind, h)),
            name,
            kind,
            size: meta.len(),
            mtime: mtime_ms(&meta),
        });
    }
    out
}

/// `workspace.artifacts`.
pub async fn list(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<WorkspaceArtifactsResult> {
    let (ws, _repo) = super::load(d, ws_id).await?;
    let archived = is_archived(ws.state);
    let root = if archived {
        preserved_root(d, ws_id)
    } else {
        super::worktree_of(&ws)?
    };
    let artifacts = blocking(move || ApiResult::Ok(scan(&root))).await?;
    Ok(WorkspaceArtifactsResult {
        artifacts,
        archived,
    })
}

/// A file name safe to write: no separators, no leading dot, ≤ 120 chars.
pub fn safe_name(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || c == '/' || c == ':' {
                '-'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_owned();
    let cleaned: String = cleaned.chars().take(120).collect();
    if cleaned.is_empty() {
        "artifact".to_owned()
    } else {
        cleaned
    }
}

/// `dir/name`, or `dir/stem-2.ext`… when taken.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let p = Path::new(name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_owned());
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy()));
    (2..)
        .map(|n| dir.join(format!("{stem}-{n}{}", ext.as_deref().unwrap_or(""))))
        .find(|c| std::fs::symlink_metadata(c).is_err())
        .unwrap_or(first)
}

/// `workspace.importArtifact`: writes under `.multiplex/artifacts/imported/`.
pub async fn import(d: &Arc<Daemon>, p: WorkspaceImportArtifactParams) -> ApiResult<ArtifactEntry> {
    let (ws, _repo) = super::load(d, &p.id).await?;
    let root = super::worktree_of(&ws)?;
    let entry = blocking(move || -> ApiResult<ArtifactEntry> {
        let scratch = root.join(SCRATCH);
        if std::fs::symlink_metadata(&scratch).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(ApiError::invalid_state(".multiplex is a symlink"));
        }
        let dir = scratch.join("artifacts").join("imported");
        std::fs::create_dir_all(&dir)?;
        let name = safe_name(&p.name);
        let bytes = match p.source {
            AttachmentSource::Path { path } => {
                let meta = std::fs::metadata(&path)
                    .map_err(|_| ApiError::not_found(format!("{path} does not exist")))?;
                if !meta.is_file() {
                    return Err(ApiError::invalid_params(format!("{path} is not a file")));
                }
                if meta.len() > MAX_FILE_BYTES {
                    return Err(ApiError::invalid_params("the file is larger than 50 MB"));
                }
                std::fs::read(&path)?
            }
            AttachmentSource::Data { data_b64, .. } => base64::engine::general_purpose::STANDARD
                .decode(data_b64.as_bytes())
                .map_err(|e| ApiError::invalid_params(format!("dataB64: {e}")))?,
            AttachmentSource::Text { text } => text.into_bytes(),
        };
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(ApiError::invalid_params("the file is larger than 50 MB"));
        }
        let target = unique_path(&dir, &name);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        std::io::Write::write_all(&mut f, &bytes)?;
        let meta = std::fs::metadata(&target)?;
        let rel = target
            .strip_prefix(&root)
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file_name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(name);
        let kind = kind_of(rel.trim_start_matches(".multiplex/"));
        Ok(ArtifactEntry {
            title: title_of(kind, &read_head(&target)),
            path: rel,
            name: file_name,
            kind,
            size: meta.len(),
            mtime: mtime_ms(&meta),
        })
    })
    .await?;
    d.hub.publish(Topic::workspace(&p.id), EventBody::Artifacts);
    Ok(entry)
}

/// Copies the worktree's artifacts to the preserved folder (archive).
pub async fn preserve(d: &Arc<Daemon>, ws_id: &str) {
    let Ok((ws, _repo)) = super::load(d, ws_id).await else {
        return;
    };
    let src = PathBuf::from(&ws.path);
    if !src.join(SCRATCH).is_dir() {
        return;
    }
    let dest = preserved_root(d, ws_id);
    let r = blocking(move || -> ApiResult<()> {
        let mut budget = MAX_PRESERVE_BYTES;
        for a in scan(&src) {
            if a.size > MAX_FILE_BYTES || a.size > budget {
                continue;
            }
            let to = dest.join(&a.path);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(src.join(&a.path), &to)?;
            budget -= a.size;
        }
        Ok(())
    })
    .await;
    if let Err(e) = r {
        tracing::warn!(workspace = %ws_id, "keeping artifacts: {}", e.message());
    }
}

/// The folder `workspace.readFile` reads `rel` from: the worktree, or for
/// an archived workspace and a `.multiplex/` path, the preserved artifacts.
pub async fn read_root(d: &Arc<Daemon>, ws_id: &str, rel: &str) -> ApiResult<PathBuf> {
    let wid = ws_id.to_owned();
    let ws = d
        .store
        .read_async(move |r| mx_store::Queries::get_workspace(r, &wid))
        .await?;
    if is_archived(ws.state) && rel.trim_start_matches("./").starts_with(".multiplex/") {
        let root = preserved_root(d, ws_id);
        if root.is_dir() {
            return Ok(root);
        }
        return Err(ApiError::not_found(format!("{rel} was not kept")));
    }
    Ok(crate::m2::live_workspace(d, ws_id).await?.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_titles() {
        assert_eq!(kind_of("plans/feature.md"), ArtifactKind::Plan);
        assert_eq!(kind_of("notes.md"), ArtifactKind::Markdown);
        assert_eq!(kind_of("artifacts/screenshots/a.PNG"), ArtifactKind::Image);
        assert_eq!(kind_of("artifacts/report.html"), ArtifactKind::Html);
        assert_eq!(kind_of("data.json"), ArtifactKind::Text);
        assert_eq!(kind_of("build.zip"), ArtifactKind::File);
        assert_eq!(
            title_of(ArtifactKind::Plan, "intro\n# Add login\n\n1. x"),
            Some("Add login".into())
        );
        assert_eq!(
            title_of(ArtifactKind::Html, "<html><head><TITLE> Report </TITLE>"),
            Some("Report".into())
        );
        assert_eq!(title_of(ArtifactKind::Image, "# x"), None);
    }

    #[test]
    fn scans_scratch() {
        let dir = tempfile::tempdir().unwrap();
        let s = dir.path().join(".multiplex");
        for sub in ["plans", "tmp", "attachments", "artifacts/imported"] {
            std::fs::create_dir_all(s.join(sub)).unwrap();
        }
        std::fs::write(s.join("plans/p.md"), "# The plan\n").unwrap();
        std::fs::write(s.join("tmp/setup-1.log"), "log").unwrap();
        std::fs::write(s.join("attachments/x.png"), "png").unwrap();
        std::fs::write(s.join("artifacts/imported/shot.png"), "png").unwrap();
        std::fs::write(s.join("todos.md"), "# Todos\n").unwrap();
        let mut paths: Vec<String> = scan(dir.path()).into_iter().map(|a| a.path).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                ".multiplex/artifacts/imported/shot.png",
                ".multiplex/plans/p.md"
            ]
        );
        std::fs::write(s.join("todos.md"), "# Todos\n- [ ] one\n").unwrap();
        assert!(
            scan(dir.path())
                .iter()
                .any(|a| a.path == ".multiplex/todos.md")
        );
    }

    #[test]
    fn names() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name(".hidden"), "hidden");
        assert_eq!(safe_name(""), "artifact");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.png"), "x").unwrap();
        assert_eq!(unique_path(dir.path(), "a.png"), dir.path().join("a-2.png"));
        assert_eq!(unique_path(dir.path(), "b.png"), dir.path().join("b.png"));
    }
}
