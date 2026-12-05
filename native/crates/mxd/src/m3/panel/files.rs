//! The All files tree, search in files and the file tab's save (protocols
//! §5.4.2): `workspace.listDir`, `workspace.search`, `workspace.writeFile`.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use mx_proto::m3::panel::{
    DirEntry, DirEntryKind, SearchMatch, WorkspaceListDirParams, WorkspaceListDirResult,
    WorkspaceSearchParams, WorkspaceSearchResult, WorkspaceWriteFileParams,
    WorkspaceWriteFileResult,
};
use mx_proto::{ErrorData, ErrorObject, ErrorReason};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::m2::files::{FileIndex, check_relative};

/// `workspace.search` defaults and caps.
pub const DEFAULT_SEARCH_LIMIT: u32 = 2000;
pub const MAX_SEARCH_LIMIT: u32 = 10_000;
/// Longest preview line (characters).
pub const MAX_PREVIEW_CHARS: usize = 400;
/// Files larger than this are not searched.
const MAX_SEARCH_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Entries listed per folder.
const MAX_DIR_ENTRIES: usize = 5000;

/// Folders never shown or searched.
fn hidden_name(name: &str) -> bool {
    name == ".git"
}

/// The worktree's file index (cached by M2's `workspace.files`).
async fn file_index(d: &Arc<Daemon>, ws: &mx_proto::Workspace, root: &Path) -> Arc<FileIndex> {
    if let Some(i) = d.m2.files.get(&ws.id) {
        return i;
    }
    let (path, target) = (root.to_path_buf(), ws.target_branch.clone());
    match blocking(move || FileIndex::build(&path, &target)).await {
        Ok(i) => {
            let i = Arc::new(i);
            d.m2.files.put(&ws.id, i.clone());
            i
        }
        Err(e) => {
            tracing::debug!("file index: {}", e.message());
            Arc::new(FileIndex::empty(root))
        }
    }
}

/// Ignored entries among `rels` (worktree-relative), by `git check-ignore`.
fn ignored(root: &Path, rels: &[String]) -> HashSet<String> {
    if rels.is_empty() {
        return HashSet::new();
    }
    let mut input = Vec::new();
    for r in rels {
        input.extend_from_slice(r.as_bytes());
        input.push(0);
    }
    let out = mx_git::cmd::Cmd::git(root)
        .args(["check-ignore", "-z", "--stdin"])
        .stdin(input)
        .output();
    match out {
        Ok(o) => mx_git::cmd::split_nul(&o.stdout).into_iter().collect(),
        Err(_) => HashSet::new(),
    }
}

/// `workspace.listDir`: one folder of the worktree, folders first, then
/// files, each sorted case-insensitively. `.git` is never listed.
pub async fn list_dir(
    d: &Arc<Daemon>,
    p: WorkspaceListDirParams,
) -> ApiResult<WorkspaceListDirResult> {
    let (ws, _repo) = super::load(d, &p.id).await?;
    let root = super::worktree_of(&ws)?;
    let rel = p.path.trim_matches('/').to_owned();
    let index = file_index(d, &ws, &root).await;
    blocking(move || list_dir_blocking(&root, &rel, &index)).await
}

fn list_dir_blocking(
    root: &Path,
    rel: &str,
    index: &FileIndex,
) -> ApiResult<WorkspaceListDirResult> {
    let root_real = std::fs::canonicalize(root)?;
    let dir = if rel.is_empty() {
        root_real.clone()
    } else {
        let r = check_relative(rel)?;
        let full = std::fs::canonicalize(root_real.join(&r)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ApiError::not_found(format!("{rel} does not exist"))
            } else {
                e.into()
            }
        })?;
        if !full.starts_with(&root_real) {
            return Err(ApiError::invalid_params(
                "path must stay inside the worktree",
            ));
        }
        if !full.is_dir() {
            return Err(ApiError::invalid_params(format!("{rel} is not a folder")));
        }
        full
    };
    let prefix = if rel.is_empty() {
        String::new()
    } else {
        format!("{rel}/")
    };
    let mut raw: Vec<(String, DirEntryKind, Option<u64>)> = Vec::new();
    for e in std::fs::read_dir(&dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if hidden_name(&name) {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let (kind, size) = if ft.is_symlink() {
            // A link to a folder lists as a folder (it can be expanded).
            match std::fs::metadata(e.path()) {
                Ok(m) if m.is_dir() => (DirEntryKind::Dir, None),
                _ => (DirEntryKind::Symlink, None),
            }
        } else if ft.is_dir() {
            (DirEntryKind::Dir, None)
        } else {
            (DirEntryKind::File, e.metadata().ok().map(|m| m.len()))
        };
        raw.push((name, kind, size));
        if raw.len() >= MAX_DIR_ENTRIES {
            break;
        }
    }
    let rels: Vec<String> = raw
        .iter()
        .map(|(n, k, _)| {
            if *k == DirEntryKind::Dir {
                format!("{prefix}{n}/")
            } else {
                format!("{prefix}{n}")
            }
        })
        .collect();
    let ignored = ignored(root, &rels);
    let mut entries: Vec<DirEntry> = raw
        .into_iter()
        .zip(rels)
        .map(|((name, kind, size), path)| {
            let bare = path.trim_end_matches('/');
            let is_ignored = ignored.contains(&path) || ignored.contains(bare);
            let changed = if kind == DirEntryKind::Dir {
                let p = format!("{bare}/");
                index.changed.iter().any(|c| c.starts_with(&p))
            } else {
                index.changed.contains(bare)
            };
            DirEntry {
                name,
                path,
                kind,
                size,
                changed,
                ignored: is_ignored,
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        let da = a.kind == DirEntryKind::Dir;
        let db = b.kind == DirEntryKind::Dir;
        db.cmp(&da)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(WorkspaceListDirResult { entries })
}

// ---- search -----------------------------------------------------------------------

fn regex_error(message: String) -> ApiError {
    let mut e = ErrorObject::invalid_params(message);
    e.data = serde_json::to_value(ErrorData::new(ErrorReason::InvalidState).with("kind", "regex"))
        .ok()
        .map(|mut v| {
            // -32602 carries `kind` without a `reason` (protocols §5).
            if let Some(o) = v.as_object_mut() {
                o.remove("reason");
            }
            v
        });
    ApiError(e)
}

/// Builds the matcher of a search.
pub fn matcher(p: &WorkspaceSearchParams) -> ApiResult<RegexMatcher> {
    let mut b = RegexMatcherBuilder::new();
    b.case_insensitive(!p.case_sensitive.unwrap_or(false))
        .word(p.whole_word.unwrap_or(false))
        .fixed_strings(!p.regex.unwrap_or(false))
        .line_terminator(Some(b'\n'));
    b.build(&p.query).map_err(|e| regex_error(e.to_string()))
}

fn utf16_len(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

/// The preview of a matched line (≤ 400 characters, around the first
/// match) and the UTF-16 ranges of the matches inside it.
pub fn preview_line(line: &str, byte_ranges: &[(usize, usize)]) -> (String, Vec<[u32; 2]>, u32) {
    let line = line.trim_end_matches(['\n', '\r']);
    let first = byte_ranges
        .first()
        .map(|r| r.0)
        .unwrap_or(0)
        .min(line.len());
    // Start a little before the first match when the line is long.
    let chars_before = line[..first].chars().count();
    let start_char = if line.chars().count() > MAX_PREVIEW_CHARS && chars_before > 40 {
        chars_before - 40
    } else {
        0
    };
    let start_byte = line
        .char_indices()
        .nth(start_char)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let preview: String = line[start_byte..].chars().take(MAX_PREVIEW_CHARS).collect();
    let end_byte = start_byte + preview.len();
    let mut ranges = Vec::new();
    for &(s, e) in byte_ranges {
        if s < start_byte || s >= end_byte {
            continue;
        }
        let e = e.min(end_byte);
        if !line.is_char_boundary(s) || !line.is_char_boundary(e) {
            continue;
        }
        let a = utf16_len(&line[start_byte..s]);
        let b = a + utf16_len(&line[s..e]);
        ranges.push([a, b]);
    }
    let column = utf16_len(&line[..first]) + 1;
    (preview, ranges, column)
}

/// Searches the worktree (blocking).
pub fn search_blocking(root: &Path, p: &WorkspaceSearchParams) -> ApiResult<WorkspaceSearchResult> {
    let limit = p
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT) as usize;
    let matcher = matcher(p)?;
    let mut overrides = ignore::overrides::OverrideBuilder::new(root);
    for g in p.include.iter().flatten().filter(|g| !g.trim().is_empty()) {
        overrides
            .add(g.trim())
            .map_err(|e| ApiError::invalid_params(format!("include {g:?}: {e}")))?;
    }
    for g in p.exclude.iter().flatten().filter(|g| !g.trim().is_empty()) {
        overrides
            .add(&format!("!{}", g.trim()))
            .map_err(|e| ApiError::invalid_params(format!("exclude {g:?}: {e}")))?;
    }
    let overrides = overrides
        .build()
        .map_err(|e| ApiError::invalid_params(e.to_string()))?;
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .require_git(false)
        .overrides(overrides)
        .max_filesize(Some(MAX_SEARCH_FILE_BYTES))
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy();
            !(n == ".git" || (e.depth() == 1 && n == ".multiplex"))
        })
        .sort_by_file_path(|a, b| a.cmp(b))
        .build();
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(0))
        .line_number(true)
        .build();
    let mut matches: Vec<SearchMatch> = Vec::new();
    let mut files = 0u32;
    let mut truncated = false;
    'walk: for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().into_owned();
        let before = matches.len();
        let mut hit_cap = false;
        let res = searcher.search_path(
            &matcher,
            path,
            UTF8(|line_no, line| {
                let mut ranges = Vec::new();
                let _ = matcher.find_iter(line.as_bytes(), |m| {
                    if m.start() < m.end() {
                        ranges.push((m.start(), m.end()));
                    }
                    true
                });
                if ranges.is_empty() {
                    return Ok(true);
                }
                let (preview, ranges, column) = preview_line(line, &ranges);
                matches.push(SearchMatch {
                    path: rel.clone(),
                    line: line_no as u32,
                    column,
                    preview,
                    ranges,
                });
                if matches.len() >= limit {
                    hit_cap = true;
                    return Ok(false);
                }
                Ok(true)
            }),
        );
        if let Err(e) = res {
            tracing::debug!("search {}: {e}", path.display());
        }
        if matches.len() > before {
            files += 1;
        }
        if hit_cap {
            truncated = true;
            break 'walk;
        }
    }
    Ok(WorkspaceSearchResult {
        matches,
        file_count: files,
        truncated,
    })
}

/// `workspace.search`.
pub async fn search(d: &Arc<Daemon>, p: WorkspaceSearchParams) -> ApiResult<WorkspaceSearchResult> {
    if p.query.is_empty() {
        return Err(ApiError::invalid_params("query must not be empty"));
    }
    let (ws, _repo) = super::load(d, &p.id).await?;
    let root = super::worktree_of(&ws)?;
    blocking(move || search_blocking(&root, &p)).await
}

// ---- write ------------------------------------------------------------------------

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Writes a worktree file (blocking): atomic replace, permissions kept.
/// With `expected_mtime`, a file changed on disk since is a `conflict`.
pub fn write_blocking(
    root: &Path,
    p: &WorkspaceWriteFileParams,
) -> ApiResult<WorkspaceWriteFileResult> {
    let rel = check_relative(&p.path)?;
    if rel.components().any(|c| c.as_os_str() == ".git") {
        return Err(ApiError::invalid_params(
            "files under .git can't be written",
        ));
    }
    let root_real = std::fs::canonicalize(root)?;
    let target = root_real.join(&rel);
    let parent = target
        .parent()
        .ok_or_else(|| ApiError::invalid_params("path names no file"))?;
    let parent_real = std::fs::canonicalize(parent)
        .map_err(|_| ApiError::not_found(format!("the folder of {} does not exist", p.path)))?;
    if !parent_real.starts_with(&root_real) {
        return Err(ApiError::invalid_params(
            "path must stay inside the worktree",
        ));
    }
    let name = target
        .file_name()
        .ok_or_else(|| ApiError::invalid_params("path names no file"))?;
    let target: PathBuf = parent_real.join(name);
    let existing = std::fs::symlink_metadata(&target).ok();
    if let Some(m) = &existing
        && (m.file_type().is_symlink() || m.is_dir())
    {
        return Err(ApiError::invalid_params(format!(
            "{} is not a regular file",
            p.path
        )));
    }
    if let Some(expected) = p.expected_mtime {
        let current = existing.as_ref().map(mtime_ms);
        if current != Some(expected) {
            return Err(ApiError::kinded(
                ErrorReason::InvalidState,
                "conflict",
                format!("{} changed on disk", p.path),
            ));
        }
    }
    let tmp = parent_real.join(format!(
        ".{}.mx-{}.tmp",
        name.to_string_lossy(),
        uuid::Uuid::new_v4().simple()
    ));
    let write = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(p.text.as_bytes())?;
        f.sync_all()?;
        if let Some(m) = &existing {
            std::fs::set_permissions(&tmp, m.permissions())?;
        }
        std::fs::rename(&tmp, &target)
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    let meta = std::fs::metadata(&target)?;
    Ok(WorkspaceWriteFileResult {
        mtime: mtime_ms(&meta),
        size: meta.len(),
    })
}

/// `workspace.writeFile`.
pub async fn write_file(
    d: &Arc<Daemon>,
    p: WorkspaceWriteFileParams,
) -> ApiResult<WorkspaceWriteFileResult> {
    let (ws, _repo) = super::load(d, &p.id).await?;
    let root = super::worktree_of(&ws)?;
    let r = blocking(move || write_blocking(&root, &p)).await?;
    d.m2.workspace_changed(&ws.id);
    d.refresh_workspace_stats(&ws.id).await;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_and_ranges() {
        let (p, r, c) = preview_line("let x = foo(foo);\n", &[(8, 11), (12, 15)]);
        assert_eq!(p, "let x = foo(foo);");
        assert_eq!(r, vec![[8, 11], [12, 15]]);
        assert_eq!(c, 9);
        // UTF-16 offsets: "é" is one unit, "😀" two.
        let (_, r, c) = preview_line("é😀ab", &[(6, 8)]);
        assert_eq!(r, vec![[3, 5]]);
        assert_eq!(c, 4);
        let long = format!("{}needle{}", "x".repeat(500), "y".repeat(500));
        let (p, r, _) = preview_line(&long, &[(500, 506)]);
        assert_eq!(p.chars().count(), MAX_PREVIEW_CHARS);
        assert_eq!(r, vec![[40, 46]]);
        assert_eq!(&p[40..46], "needle");
    }
}
