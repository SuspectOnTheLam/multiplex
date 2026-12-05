//! Throwaway-index snapshots of a working tree.
//!
//! A snapshot copies the real index to a temp file (so unchanged files keep
//! their stat cache and are not re-hashed), records the index tree, clears
//! assume-unchanged and skip-worktree bits (skip-worktree only for files that
//! are present, so sparse-checkout entries are kept as they are), runs
//! `git add --all` (which honors .gitignore) and writes the worktree tree.
//! The real index, HEAD and the files are never touched.
//!
//! Untracked nested git repositories (a `git init sub`, a scaffolder's fresh
//! repo, a clone inside the worktree) are left out of the snapshot entirely:
//! git cannot index one without commits, and one with commits would only be
//! recorded as a bare gitlink, which says nothing about its files.

use std::fs;
use std::io;
use std::path::Path;

use crate::cmd::{Cmd, TempPath, split_nul};
use crate::error::{Error, Result};
use crate::repo;

/// The trees of a snapshot, plus the temp index that produced them (it now
/// describes the working tree and is deleted when this is dropped).
#[derive(Debug)]
pub(crate) struct Snapshot {
    /// Tree of the real index as it was (what is staged); `None` when the
    /// index has unmerged entries and so has no tree.
    pub index_tree: Option<String>,
    /// Tree of the whole working tree: tracked and untracked files, minus ignored ones.
    pub worktree_tree: String,
    pub temp_index: TempPath,
}

pub(crate) fn take(cwd: &Path) -> Result<Snapshot> {
    let real_index = repo::git_path(cwd, "index")?;
    let temp_index = TempPath::new("mx-index");
    match fs::copy(&real_index, temp_index.path()) {
        Ok(_) => {}
        // A repository with nothing staged yet has no index file.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io(format!("copying {}", real_index.display()), e)),
    }
    let tmp = temp_index.path();
    let index_tree = Cmd::git(cwd)
        .index_file(tmp)
        .arg("write-tree")
        .opt_text()?
        .filter(|t| !t.is_empty());
    clear_flags(cwd, tmp)?;
    let nested = untracked_nested_repos(cwd, tmp)?;
    add_all(cwd, tmp, &nested)?;
    let worktree_tree = Cmd::git(cwd).index_file(tmp).arg("write-tree").text()?;
    Ok(Snapshot {
        index_tree,
        worktree_tree,
        temp_index,
    })
}

/// Clear assume-unchanged everywhere, and skip-worktree on files that exist,
/// so `add --all` sees their real content.
fn clear_flags(cwd: &Path, index: &Path) -> Result<()> {
    let out = Cmd::git(cwd)
        .index_file(index)
        .args(["ls-files", "-v", "-z"])
        .run()?;
    let mut assumed = Vec::new();
    let mut skipped = Vec::new();
    for rec in split_nul(&out) {
        let Some((tag, path)) = rec.split_once(' ') else {
            continue;
        };
        let Some(tag) = tag.chars().next() else {
            continue;
        };
        if tag.is_ascii_lowercase() {
            assumed.push(path.to_string());
        }
        if tag.eq_ignore_ascii_case(&'s') && fs::symlink_metadata(cwd.join(path)).is_ok() {
            skipped.push(path.to_string());
        }
    }
    for (flag, paths) in [
        ("--no-assume-unchanged", assumed),
        ("--no-skip-worktree", skipped),
    ] {
        if paths.is_empty() {
            continue;
        }
        let mut input = Vec::new();
        for p in &paths {
            input.extend_from_slice(p.as_bytes());
            input.push(0);
        }
        Cmd::git(cwd)
            .index_file(index)
            .args(["update-index", "-z", flag, "--stdin"])
            .stdin(input)
            .run()?;
    }
    Ok(())
}

/// Untracked nested git repositories relative to `index`, as top-relative
/// paths without a trailing slash. `ls-files --others` (without
/// `--directory`) expands ordinary untracked directories into their files and
/// reports a directory holding a `.git` as a single `dir/` entry.
pub(crate) fn untracked_nested_repos(cwd: &Path, index: &Path) -> Result<Vec<String>> {
    let out = Cmd::git(cwd)
        .index_file(index)
        .args([
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--full-name",
            "--",
            ":(top)",
        ])
        .run()?;
    Ok(split_nul(&out)
        .into_iter()
        .filter_map(|p| p.strip_suffix('/').map(str::to_string))
        .filter(|p| !p.is_empty())
        .collect())
}

/// `git add --all` into the temp index, leaving out the untracked nested
/// repositories in `exclude`. Files that cannot be read (for example
/// permission denied) keep their previous entry instead of failing the whole
/// snapshot.
fn add_all(cwd: &Path, index: &Path, exclude: &[String]) -> Result<()> {
    let mut cmd = Cmd::git(cwd);
    cmd.index_file(index)
        .args([
            "-c",
            "advice.addEmbeddedRepo=false",
            "-c",
            "core.safecrlf=false",
            "-c",
            "advice.addIgnoredFile=false",
        ])
        .args(["add", "--all", "--ignore-errors"]);
    if !exclude.is_empty() {
        // NUL-separated pathspecs on stdin: no length limit, any byte in a name.
        let mut specs = b":(top)\0".to_vec();
        for path in exclude {
            specs.extend_from_slice(b":(top,exclude,literal)");
            specs.extend_from_slice(path.as_bytes());
            specs.push(0);
        }
        cmd.args(["--pathspec-from-file=-", "--pathspec-file-nul"])
            .stdin(specs);
    }
    let out = cmd.output()?;
    if out.success() {
        return Ok(());
    }
    // With --ignore-errors git still writes every entry it could index; only
    // per-file problems are tolerated here.
    let only_unindexable = out
        .stderr
        .lines()
        .filter(|l| !l.trim().is_empty())
        .all(|l| {
            l.contains("unable to index file")
                || l.contains("does not have a commit checked out")
                || l.contains("open(")
                || l.contains("Permission denied")
                || l.starts_with("warning:")
                || l.starts_with("fatal: adding files failed")
        });
    if only_unindexable {
        Ok(())
    } else {
        Err(cmd.failure(&out))
    }
}

/// The tree of the whole working tree (tracked and untracked, not ignored),
/// written without touching the real index.
pub fn worktree_tree(cwd: &Path) -> Result<String> {
    Ok(take(cwd)?.worktree_tree)
}
