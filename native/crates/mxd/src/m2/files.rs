//! `workspace.files` and `workspace.readFile` (protocols.md §2.5 M2).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use base64::Engine;
use mx_proto::local::{FileContent, FileMatch, WorkspaceFilesParams, WorkspaceFilesResult};

use super::fuzzy::Query;
use crate::error::{ApiError, ApiResult};

/// Candidates kept per workspace.
pub const MAX_FILES: usize = 200_000;
/// How long a file list is reused.
pub const CACHE_TTL: Duration = Duration::from_secs(10);
pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_LIMIT: u32 = 500;
/// `readFile` defaults and caps.
pub const DEFAULT_MAX_BYTES: u64 = 1024 * 1024;
pub const MAX_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Bytes sniffed for NUL to call a file binary.
const SNIFF: usize = 8 * 1024;
/// Changed files rank a little higher.
const CHANGED_BOOST: f64 = 8.0;

/// A workspace's file list at one moment.
pub struct FileIndex {
    root: PathBuf,
    pub files: Vec<String>,
    pub truncated: bool,
    pub changed: HashSet<String>,
    mtimes: OnceLock<HashMap<String, i64>>,
}

impl FileIndex {
    /// Lists the worktree (blocking git).
    pub fn build(root: &Path, target: &str) -> mx_git::Result<FileIndex> {
        let mut files = mx_git::files::list_files(root)?;
        let truncated = files.len() > MAX_FILES;
        files.truncate(MAX_FILES);
        let changed = mx_git::files::changed_paths(root, target).unwrap_or_default();
        Ok(FileIndex {
            root: root.to_path_buf(),
            files,
            truncated,
            changed,
            mtimes: OnceLock::new(),
        })
    }

    /// An index with no files (the worktree could not be listed).
    pub fn empty(root: &Path) -> FileIndex {
        FileIndex {
            root: root.to_path_buf(),
            files: Vec::new(),
            truncated: false,
            changed: HashSet::new(),
            mtimes: OnceLock::new(),
        }
    }

    fn mtimes(&self) -> &HashMap<String, i64> {
        self.mtimes.get_or_init(|| {
            self.files
                .iter()
                .map(|f| {
                    let t = std::fs::symlink_metadata(self.root.join(f))
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    (f.clone(), t)
                })
                .collect()
        })
    }

    /// Directory entries (`a/`, `a/b/`) derived from the file list.
    fn dirs(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for f in &self.files {
            let mut end = 0;
            while let Some(i) = f[end..].find('/') {
                end += i + 1;
                out.insert(f[..end].to_owned());
            }
        }
        out
    }

    fn is_changed(&self, path: &str) -> bool {
        if let Some(dir) = path.strip_suffix('/') {
            let prefix = format!("{dir}/");
            self.changed.iter().any(|c| c.starts_with(&prefix))
        } else {
            self.changed.contains(path)
        }
    }

    /// Answers a `workspace.files` query.
    pub fn query(&self, p: &WorkspaceFilesParams) -> WorkspaceFilesResult {
        let limit = p.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
        let dirs = if p.include_dirs.unwrap_or(false) {
            self.dirs()
        } else {
            BTreeSet::new()
        };
        let candidates = self.files.iter().chain(dirs.iter());
        match p.query.as_deref().and_then(Query::new) {
            Some(q) => {
                let mut hits: Vec<FileMatch> = candidates
                    .filter_map(|path| {
                        let m = q.score(path)?;
                        let changed = self.is_changed(path);
                        Some(FileMatch {
                            path: path.clone(),
                            score: m.score + if changed { CHANGED_BOOST } else { 0.0 },
                            indices: m.indices,
                            changed,
                        })
                    })
                    .collect();
                let total = hits.len() as u64;
                hits.sort_by(|a, b| {
                    b.score
                        .total_cmp(&a.score)
                        .then(a.path.chars().count().cmp(&b.path.chars().count()))
                        .then(a.path.cmp(&b.path))
                });
                hits.truncate(limit);
                WorkspaceFilesResult {
                    files: hits,
                    total,
                    truncated: self.truncated,
                }
            }
            None => {
                let total = (self.files.len() + dirs.len()) as u64;
                let mut changed: Vec<&String> = self
                    .files
                    .iter()
                    .filter(|f| self.changed.contains(*f))
                    .collect();
                changed.sort();
                let mut out: Vec<&String> = changed.into_iter().take(limit).collect();
                if out.len() < limit {
                    let mtimes = self.mtimes();
                    let mut rest: Vec<&String> = self
                        .files
                        .iter()
                        .filter(|f| !self.changed.contains(*f))
                        .collect();
                    rest.sort_by(|a, b| mtimes.get(*b).cmp(&mtimes.get(*a)).then(a.cmp(b)));
                    out.extend(rest.into_iter().take(limit - out.len()));
                }
                if out.len() < limit {
                    out.extend(dirs.iter().take(limit - out.len()));
                }
                WorkspaceFilesResult {
                    files: out
                        .into_iter()
                        .map(|path| FileMatch {
                            path: path.clone(),
                            score: 0.0,
                            indices: Vec::new(),
                            changed: self.is_changed(path),
                        })
                        .collect(),
                    total,
                    truncated: self.truncated,
                }
            }
        }
    }
}

/// File lists per workspace, reused for [`CACHE_TTL`].
#[derive(Default)]
pub struct FileCache {
    map: Mutex<HashMap<String, (Instant, Arc<FileIndex>)>>,
}

impl FileCache {
    pub fn get(&self, workspace_id: &str) -> Option<Arc<FileIndex>> {
        let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.get(workspace_id)
            .filter(|(t, _)| t.elapsed() < CACHE_TTL)
            .map(|(_, i)| i.clone())
    }

    pub fn put(&self, workspace_id: &str, index: Arc<FileIndex>) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(workspace_id.to_owned(), (Instant::now(), index));
    }

    pub fn invalidate(&self, workspace_id: &str) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(workspace_id);
    }
}

/// A worktree-relative path a client may read: relative, no `..`, no
/// empty or `.` tricks. Returns the normalized relative path.
pub fn check_relative(path: &str) -> ApiResult<PathBuf> {
    let p = Path::new(path);
    if path.is_empty() || path.contains('\0') || p.is_absolute() {
        return Err(ApiError::invalid_params(
            "path must be relative to the worktree",
        ));
    }
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => {
                return Err(ApiError::invalid_params(
                    "path must stay inside the worktree",
                ));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(ApiError::invalid_params("path names no file"));
    }
    Ok(out)
}

/// The MIME type of a file name, from its extension.
pub fn mime_for(name: &str) -> Option<&'static str> {
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "tif" | "tiff" => "image/tiff",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "xml" => "application/xml",
        "yaml" | "yml" => "application/yaml",
        "toml" => "application/toml",
        "js" | "mjs" | "cjs" => "text/javascript",
        "ts" | "tsx" | "jsx" => "text/typescript",
        "rs" | "swift" | "py" | "go" | "rb" | "java" | "kt" | "c" | "h" | "cc" | "cpp" | "hpp"
        | "m" | "mm" | "sh" | "zsh" | "bash" | "sql" => "text/plain",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => return None,
    })
}

/// Reads a file of the worktree `root` (blocking).
pub fn read_file(
    root: &Path,
    rel: &str,
    max_bytes: Option<u64>,
    as_base64: bool,
) -> ApiResult<FileContent> {
    let rel_path = check_relative(rel)?;
    let root_real = std::fs::canonicalize(root)?;
    let full = root_real.join(&rel_path);
    let real = match std::fs::canonicalize(&full) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found(format!("{rel} does not exist")));
        }
        Err(e) => return Err(e.into()),
    };
    if !real.starts_with(&root_real) {
        return Err(ApiError::invalid_params(
            "path must stay inside the worktree",
        ));
    }
    let meta = std::fs::metadata(&real)?;
    if meta.is_dir() {
        return Err(ApiError::invalid_params(format!("{rel} is a directory")));
    }
    if !meta.is_file() {
        return Err(ApiError::invalid_params(format!(
            "{rel} is not a regular file"
        )));
    }
    let max = max_bytes
        .unwrap_or(DEFAULT_MAX_BYTES)
        .clamp(1, MAX_MAX_BYTES);
    let size = meta.len();
    let truncated = size > max;
    let mut buf = Vec::with_capacity(size.min(max) as usize);
    std::fs::File::open(&real)?
        .take(max)
        .read_to_end(&mut buf)?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let sniff = &buf[..buf.len().min(SNIFF)];
    let mut binary = sniff.contains(&0);
    let mut text = None;
    if !binary {
        // A cut file ends at the last line boundary (or, with no newline, at
        // the last whole character).
        let body: &[u8] = if truncated {
            match buf.iter().rposition(|b| *b == b'\n') {
                Some(i) => &buf[..=i],
                None => &buf,
            }
        } else {
            &buf
        };
        match std::str::from_utf8(body) {
            Ok(s) => text = Some(s.to_owned()),
            Err(e) if truncated && e.error_len().is_none() => {
                text = Some(String::from_utf8_lossy(&body[..e.valid_up_to()]).into_owned())
            }
            Err(_) => binary = true,
        }
    }
    let data_b64 =
        (as_base64 && !truncated).then(|| base64::engine::general_purpose::STANDARD.encode(&buf));
    Ok(FileContent {
        path: rel_path.to_string_lossy().into_owned(),
        size,
        mtime,
        binary,
        truncated,
        text,
        data_b64,
        mime: mime_for(rel).map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths_only() {
        assert!(check_relative("a/b.txt").is_ok());
        assert_eq!(check_relative("./a//b").unwrap(), PathBuf::from("a/b"));
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a/..", ".", "a\0b"] {
            assert!(check_relative(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn reads_text_binary_and_truncates_at_lines() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("a.md"), "line 1\nline 2\nline 3\n").unwrap();
        std::fs::write(root.join("bin.dat"), [1u8, 0, 2, 3]).unwrap();
        std::fs::write(root.join("bad.txt"), [0xffu8, 0xfe, b'a']).unwrap();
        std::fs::write(root.join("é.txt"), "ééé").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        let f = read_file(&root, "a.md", None, false).unwrap();
        assert_eq!(f.text.as_deref(), Some("line 1\nline 2\nline 3\n"));
        assert_eq!((f.binary, f.truncated, f.size), (false, false, 21));
        assert_eq!(f.mime.as_deref(), Some("text/markdown"));
        let f = read_file(&root, "a.md", Some(10), false).unwrap();
        assert!(f.truncated);
        assert_eq!(f.text.as_deref(), Some("line 1\n"));
        assert!(f.data_b64.is_none());
        let f = read_file(&root, "é.txt", Some(3), false).unwrap();
        assert_eq!(f.text.as_deref(), Some("é"), "cut at a whole character");
        let f = read_file(&root, "bin.dat", None, true).unwrap();
        assert!(f.binary && f.text.is_none());
        assert_eq!(f.data_b64.as_deref(), Some("AQACAw=="));
        assert!(read_file(&root, "bad.txt", None, false).unwrap().binary);
        assert!(
            read_file(&root, "missing", None, false)
                .unwrap_err()
                .is(mx_proto::ErrorReason::NotFound)
        );
        assert_eq!(
            read_file(&root, "sub", None, false).unwrap_err().0.code,
            -32602
        );
        // A symlink out of the worktree is refused.
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), root.join("link")).unwrap();
        assert_eq!(
            read_file(&root, "link", None, false).unwrap_err().0.code,
            -32602
        );
    }

    #[test]
    fn query_ranks_and_lists_changed_first() {
        let idx = FileIndex {
            root: PathBuf::from("/nonexistent"),
            files: vec![
                "docs/app-model.md".into(),
                "src/AppModel.swift".into(),
                "src/main.rs".into(),
            ],
            truncated: false,
            changed: ["src/main.rs".to_owned()].into_iter().collect(),
            mtimes: OnceLock::new(),
        };
        let r = idx.query(&WorkspaceFilesParams {
            id: "w".into(),
            query: Some("appmod".into()),
            ..Default::default()
        });
        assert_eq!(r.total, 2);
        assert_eq!(r.files[0].path, "src/AppModel.swift");
        assert_eq!(r.files[0].indices, vec![4, 5, 6, 7, 8, 9]);
        let r = idx.query(&WorkspaceFilesParams {
            id: "w".into(),
            include_dirs: Some(true),
            ..Default::default()
        });
        assert_eq!(r.total, 5);
        assert_eq!(r.files[0].path, "src/main.rs");
        assert!(r.files[0].changed);
        assert!(r.files.iter().any(|f| f.path == "src/" && f.changed));
        let r = idx.query(&WorkspaceFilesParams {
            id: "w".into(),
            query: Some("src".into()),
            include_dirs: Some(true),
            limit: Some(1),
        });
        assert_eq!(r.files.len(), 1);
        assert_eq!(r.files[0].path, "src/");
    }
}
