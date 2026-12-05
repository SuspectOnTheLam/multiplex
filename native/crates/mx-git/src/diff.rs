//! The diff engine (protocols.md §2.5 `workspace.diff`, `workspace.diffTurn`).
//!
//! - Branch diff: merge-base(target, HEAD) → the current working tree,
//!   including untracked files (via a throwaway snapshot tree).
//! - Uncommitted diff: HEAD → the working tree, including untracked files.
//! - Between any two revisions or trees (checkpoints).
//!
//! The real index is never touched. Renames are detected (`-M`), and stats
//! use the same rename detection as the full diff, so they agree.

use std::path::Path;

use mx_proto::{DiffFile, DiffStats};

use crate::cmd::Cmd;
use crate::error::{Error, Result};
use crate::parse::{parse_numstat_z, parse_unified_diff};
use crate::repo::{self, check_rev};
use crate::snapshot;

/// A diff and where it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffResult {
    pub files: Vec<DiffFile>,
    pub stats: DiffStats,
    /// The commit (or, on an unborn branch, the empty tree) the diff starts from.
    pub base: String,
}

/// Options that keep `git diff` output parseable whatever the user's config says.
const DIFF_FLAGS: &[&str] = &[
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-relative",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "-M",
];

/// Unified diff between two revisions or trees, parsed.
pub fn diff(cwd: &Path, from: &str, to: &str) -> Result<Vec<DiffFile>> {
    check_rev(from)?;
    check_rev(to)?;
    let out = Cmd::git(cwd)
        .args([
            "-c",
            "core.quotePath=true",
            "-c",
            "diff.suppressBlankEmpty=false",
        ])
        .arg("diff")
        .args(DIFF_FLAGS)
        .args(["--unified=3", from, to, "--"])
        .run()?;
    Ok(parse_unified_diff(&String::from_utf8_lossy(&out)))
}

/// Line and file counts between two revisions or trees (`--numstat`).
pub fn diff_stats(cwd: &Path, from: &str, to: &str) -> Result<DiffStats> {
    check_rev(from)?;
    check_rev(to)?;
    let out = Cmd::git(cwd)
        .args([
            "diff",
            "--numstat",
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "-M",
            from,
            to,
            "--",
        ])
        .run()?;
    Ok(parse_numstat_z(&out))
}

/// The id of the empty tree in this repository's hash format.
pub fn empty_tree(cwd: &Path) -> Result<String> {
    Cmd::git(cwd)
        .args(["hash-object", "-t", "tree", "--stdin"])
        .stdin(Vec::new())
        .text()
}

/// The commit a branch diff starts from: merge-base(target, HEAD).
/// `NO_COMMITS` on an unborn branch, `NOT_FOUND` when the histories are unrelated.
pub fn branch_base(cwd: &Path, target: &str) -> Result<String> {
    let head = repo::head_commit(cwd)?.ok_or(Error::NoCommits)?;
    let target_commit = repo::resolve_commit(cwd, target)?;
    repo::merge_base(cwd, &target_commit, &head)?
        .ok_or_else(|| Error::not_found(format!("a common ancestor of {target} and HEAD")))
}

fn uncommitted_base(cwd: &Path) -> Result<String> {
    match repo::head_commit(cwd)? {
        Some(head) => Ok(head),
        None => empty_tree(cwd),
    }
}

fn full(cwd: &Path, base: String) -> Result<DiffResult> {
    let tree = snapshot::worktree_tree(cwd)?;
    let files = diff(cwd, &base, &tree)?;
    let stats = DiffStats::from_files(&files);
    Ok(DiffResult { files, stats, base })
}

/// Everything the workspace changed relative to `target` (a branch, `origin/x`
/// or a full ref; see [`repo::target_rev`]): merge-base → working tree,
/// including commits, staged, unstaged and untracked changes.
pub fn branch_diff(cwd: &Path, target: &str) -> Result<DiffResult> {
    let base = branch_base(cwd, target)?;
    full(cwd, base)
}

/// Stats of [`branch_diff`] without building the patch.
pub fn branch_stats(cwd: &Path, target: &str) -> Result<DiffStats> {
    let base = branch_base(cwd, target)?;
    let tree = snapshot::worktree_tree(cwd)?;
    diff_stats(cwd, &base, &tree)
}

/// Uncommitted changes: HEAD → working tree, including untracked files.
pub fn uncommitted_diff(cwd: &Path) -> Result<DiffResult> {
    let base = uncommitted_base(cwd)?;
    full(cwd, base)
}

/// Stats of [`uncommitted_diff`] without building the patch.
pub fn uncommitted_stats(cwd: &Path) -> Result<DiffStats> {
    let base = uncommitted_base(cwd)?;
    let tree = snapshot::worktree_tree(cwd)?;
    diff_stats(cwd, &base, &tree)
}

// ---------------------------------------------------------------------------
// M3 git: diff options, the commit scope and raw text (protocols.md §5.4.4)

/// Options of an M3 `workspace.diff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffOptions {
    /// `-w`: ignore whitespace changes.
    pub ignore_whitespace: bool,
    /// Context lines around each change (default 3, at most [`MAX_CONTEXT`]).
    pub context: u32,
}

/// The most context lines a diff may ask for.
pub const MAX_CONTEXT: u32 = 100;

impl Default for DiffOptions {
    fn default() -> Self {
        DiffOptions {
            ignore_whitespace: false,
            context: 3,
        }
    }
}

fn diff_cmd(cwd: &Path, from: &str, to: &str, opts: DiffOptions, paths: &[String]) -> Result<Cmd> {
    check_rev(from)?;
    check_rev(to)?;
    let mut cmd = Cmd::git(cwd);
    cmd.args([
        "-c",
        "core.quotePath=true",
        "-c",
        "diff.suppressBlankEmpty=false",
    ])
    .arg("diff")
    .args(DIFF_FLAGS)
    .arg(format!("--unified={}", opts.context.min(MAX_CONTEXT)));
    if opts.ignore_whitespace {
        cmd.arg("--ignore-all-space");
    }
    cmd.args([from, to, "--"]);
    for p in paths {
        // Literal pathspecs: a file named like magic is still just a file.
        cmd.arg(format!(":(literal){p}"));
    }
    Ok(cmd)
}

/// [`diff`] with options.
pub fn diff_with(cwd: &Path, from: &str, to: &str, opts: DiffOptions) -> Result<Vec<DiffFile>> {
    let out = diff_cmd(cwd, from, to, opts, &[])?.run()?;
    Ok(parse_unified_diff(&String::from_utf8_lossy(&out)))
}

fn full_with(cwd: &Path, base: String, opts: DiffOptions) -> Result<DiffResult> {
    let tree = snapshot::worktree_tree(cwd)?;
    let files = diff_with(cwd, &base, &tree, opts)?;
    let stats = DiffStats::from_files(&files);
    Ok(DiffResult { files, stats, base })
}

/// [`branch_diff`] with options.
pub fn branch_diff_with(cwd: &Path, target: &str, opts: DiffOptions) -> Result<DiffResult> {
    let base = branch_base(cwd, target)?;
    full_with(cwd, base, opts)
}

/// [`uncommitted_diff`] with options.
pub fn uncommitted_diff_with(cwd: &Path, opts: DiffOptions) -> Result<DiffResult> {
    let base = uncommitted_base(cwd)?;
    full_with(cwd, base, opts)
}

/// One commit's changes: its first parent (the empty tree for a root
/// commit) → the commit.
pub fn commit_diff(cwd: &Path, commit: &str, opts: DiffOptions) -> Result<DiffResult> {
    let commit = repo::resolve_commit(cwd, commit)?;
    let base = match repo::try_resolve_commit(cwd, &format!("{commit}^"))? {
        Some(parent) => parent,
        None => empty_tree(cwd)?,
    };
    let files = diff_with(cwd, &base, &commit, opts)?;
    let stats = DiffStats::from_files(&files);
    Ok(DiffResult { files, stats, base })
}

/// Unified diff text from `from` to the worktree (`to` = `None`) or a
/// revision, limited to `paths` when given, cut at `max_bytes` (on a line
/// boundary, with a closing note).
pub fn diff_text(
    cwd: &Path,
    from: &str,
    to: Option<&str>,
    paths: &[String],
    max_bytes: usize,
) -> Result<String> {
    let tree;
    let to = match to {
        Some(t) => t,
        None => {
            tree = snapshot::worktree_tree(cwd)?;
            tree.as_str()
        }
    };
    let out = diff_cmd(cwd, from, to, DiffOptions::default(), paths)?.run()?;
    Ok(cut_text(&String::from_utf8_lossy(&out), max_bytes))
}

/// `text` cut to at most `max_bytes` on a line boundary, with a note.
pub fn cut_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = match text[..end].rfind('\n') {
        Some(i) => &text[..=i],
        None => &text[..end],
    };
    format!(
        "{cut}\n[diff truncated: {} of {} bytes shown]\n",
        cut.len(),
        text.len()
    )
}

/// The commit a branch diff starts from: merge-base(target, HEAD), as
/// [`branch_base`] (public for `diff_text`).
pub fn base_for_branch(cwd: &Path, target: &str) -> Result<String> {
    branch_base(cwd, target)
}

/// The commit an uncommitted diff starts from (HEAD, or the empty tree).
pub fn base_for_uncommitted(cwd: &Path) -> Result<String> {
    uncommitted_base(cwd)
}

#[cfg(test)]
mod m3_tests {
    use super::*;

    #[test]
    fn cutting() {
        assert_eq!(cut_text("abc\n", 10), "abc\n");
        let t = cut_text("line1\nline2\nline3\n", 9);
        assert!(t.starts_with("line1\n\n[diff truncated: 6 of 18"), "{t}");
        let t = cut_text("ééé", 3);
        assert!(t.starts_with('é'));
    }
}
