//! The worktree's files for `@` mentions and quick open (protocols.md
//! `workspace.files`): tracked plus untracked-but-not-ignored files, minus
//! `.multiplex/`, and the set of paths the branch changed.

use std::collections::HashSet;
use std::path::Path;

use crate::cmd::{Cmd, split_nul};
use crate::diff;
use crate::error::Result;
use crate::status::SCRATCH_DIR;

/// `git ls-files -co --exclude-standard -z`, without `.multiplex/`, sorted
/// and deduplicated (a deleted-but-tracked file still lists).
pub fn list_files(cwd: &Path) -> Result<Vec<String>> {
    let out = Cmd::git(cwd)
        .args([
            "-c",
            "core.quotePath=false",
            "ls-files",
            "-co",
            "--exclude-standard",
            "-z",
        ])
        .run()?;
    let mut files: Vec<String> = split_nul(&out)
        .into_iter()
        .filter(|p| !p.starts_with(SCRATCH_DIR))
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// Paths the branch changed relative to `target`: merge-base → working
/// tree (committed, staged and unstaged), plus untracked files. Empty when
/// there is no common ancestor.
pub fn changed_paths(cwd: &Path, target: &str) -> Result<HashSet<String>> {
    let mut set = HashSet::new();
    if let Ok(base) = diff::branch_base(cwd, target) {
        let out = Cmd::git(cwd)
            .args([
                "-c",
                "core.quotePath=false",
                "diff",
                "--name-only",
                "--no-renames",
                "-z",
                &base,
                "--",
            ])
            .run()?;
        set.extend(split_nul(&out));
    }
    let out = Cmd::git(cwd)
        .args([
            "-c",
            "core.quotePath=false",
            "ls-files",
            "-o",
            "--exclude-standard",
            "-z",
        ])
        .run()?;
    set.extend(split_nul(&out));
    set.retain(|p| !p.starts_with(SCRATCH_DIR));
    Ok(set)
}
