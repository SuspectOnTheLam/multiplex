//! Stacked branches (M4 stacked-prs, protocols.md §6.4.2): a branch based on
//! another branch. Ancestry ("does this branch contain its parent's tip?"),
//! ahead/behind against the parent, the parent's old tip (fork point) and
//! rebasing a branch onto its parent's new tip with `rebase --onto`, which
//! stops cleanly on a conflict (the rebase is aborted and the conflicted
//! files are reported).

use std::path::Path;

use mx_proto::ErrorReason;

use crate::checkpoint::{busy_operation, has_unmerged};
use crate::cmd::Cmd;
use crate::error::{Error, Result};
use crate::repo::{self, check_rev};

/// How a branch relates to its parent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Relation {
    /// The parent's tip is not contained in the branch.
    pub needs_restack: bool,
    /// Commits on the branch that the parent does not have.
    pub ahead: u32,
    /// Commits on the parent that the branch does not have.
    pub behind: u32,
}

/// The relation of `branch` to `parent` (both revisions resolvable in `cwd`).
pub fn relation(cwd: &Path, parent: &str, branch: &str) -> Result<Relation> {
    check_rev(parent)?;
    check_rev(branch)?;
    let parent_tip = repo::resolve_commit(cwd, parent)?;
    let tip = repo::resolve_commit(cwd, branch)?;
    let needs_restack = !repo::is_ancestor(cwd, &parent_tip, &tip)?;
    let (behind, ahead) = ahead_behind(cwd, &parent_tip, &tip)?;
    Ok(Relation {
        needs_restack,
        ahead,
        behind,
    })
}

/// `(behind, ahead)` of `b` relative to `a` (`git rev-list --left-right
/// --count a...b`).
pub fn ahead_behind(cwd: &Path, a: &str, b: &str) -> Result<(u32, u32)> {
    check_rev(a)?;
    check_rev(b)?;
    let text = Cmd::git(cwd)
        .args(["rev-list", "--left-right", "--count", &format!("{a}...{b}")])
        .text()?;
    let mut it = text
        .split_whitespace()
        .map(|n| n.parse::<u32>().unwrap_or(0));
    Ok((it.next().unwrap_or(0), it.next().unwrap_or(0)))
}

/// Where `branch` left `parent`: the parent's old tip as its reflog
/// remembers it (`merge-base --fork-point`), else the merge base. `None`
/// for unrelated histories.
pub fn fork_point(cwd: &Path, parent: &str, branch: &str) -> Result<Option<String>> {
    check_rev(parent)?;
    check_rev(branch)?;
    let out = Cmd::git(cwd)
        .args(["merge-base", "--fork-point", parent, branch])
        .output()?;
    if out.success() {
        let t = out.text();
        if !t.is_empty() {
            return Ok(Some(t));
        }
    }
    repo::merge_base(cwd, parent, branch)
}

/// What [`restack`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restacked {
    /// The branch already contains the parent's tip.
    UpToDate,
    /// Rebased; the new HEAD.
    Rebased { head: String },
    /// The rebase stopped on conflicts in these files and was aborted: the
    /// worktree is back where it was.
    Conflict { files: Vec<String> },
}

/// Rebases the branch checked out in `cwd` onto `parent`'s tip, replaying
/// only the commits after `old_base` (the parent's tip when the branch was
/// last based on it; default the [`fork_point`]). Refuses a worktree with
/// uncommitted changes (`INVALID_STATE` `kind: "dirty"`) or an operation in
/// progress. A conflict aborts the rebase and is reported, not an error.
pub fn restack(cwd: &Path, parent: &str, old_base: Option<&str>) -> Result<Restacked> {
    check_rev(parent)?;
    if let Some(b) = old_base {
        check_rev(b)?;
    }
    if let Some(op) = busy_operation(cwd)? {
        return Err(Error::GitBusy { operation: op });
    }
    if has_unmerged(cwd)? {
        return Err(Error::Unmerged);
    }
    if repo::is_dirty(cwd)? {
        return Err(Error::op(
            ErrorReason::InvalidState,
            Some("dirty"),
            "the worktree has uncommitted changes; commit or stash them first",
            None,
        ));
    }
    let parent_tip = repo::resolve_commit(cwd, parent)?;
    let head = repo::head_commit(cwd)?.ok_or(Error::NoCommits)?;
    if repo::is_ancestor(cwd, &parent_tip, &head)? {
        return Ok(Restacked::UpToDate);
    }
    let upstream = match old_base.filter(|b| !b.is_empty()) {
        Some(b) => repo::resolve_commit(cwd, b)?,
        None => fork_point(cwd, &parent_tip, &head)?.ok_or_else(|| {
            Error::InvalidState(format!("{parent} and this branch share no history"))
        })?,
    };
    let out = Cmd::git(cwd)
        .args([
            "-c",
            "rebase.updateRefs=false",
            "-c",
            "core.editor=true",
            "rebase",
            "--no-autostash",
            "--onto",
            &parent_tip,
            &upstream,
        ])
        .output()?;
    if out.success() && busy_operation(cwd)?.is_none() {
        return Ok(Restacked::Rebased {
            head: repo::head_commit(cwd)?.unwrap_or_default(),
        });
    }
    let files = conflicted(cwd).unwrap_or_default();
    if busy_operation(cwd)?.is_some() {
        Cmd::git(cwd).args(["rebase", "--abort"]).run()?;
    }
    if files.is_empty() {
        return Err(Error::op(
            ErrorReason::GitFailed,
            None,
            format!(
                "git rebase failed: {}",
                crate::error::summarize(&out.stderr)
            ),
            Some(format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                out.stderr
            )),
        ));
    }
    Ok(Restacked::Conflict { files })
}

/// The unmerged paths of a stopped rebase.
fn conflicted(cwd: &Path) -> Result<Vec<String>> {
    let out = Cmd::git(cwd)
        .args(["diff", "--name-only", "--diff-filter=U", "-z"])
        .run()?;
    let mut files = crate::cmd::split_nul(&out);
    files.sort();
    files.dedup();
    Ok(files)
}

/// The ref remembering a stacked branch's base: its parent's tip when the
/// branch was created or last restacked (`refs/multiplex/stack/<key>`).
pub fn base_ref(key: &str) -> String {
    format!("refs/multiplex/stack/{key}")
}

/// Records `commit` as the base of the stacked branch `key` (a workspace
/// id). Refs are shared by every worktree of the repository.
pub fn set_base(cwd: &Path, key: &str, commit: &str) -> Result<()> {
    check_rev(commit)?;
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(Error::InvalidName {
            kind: "stack key",
            name: key.to_owned(),
        });
    }
    Cmd::git(cwd)
        .args(["update-ref", &base_ref(key), commit])
        .run()?;
    Ok(())
}

/// The recorded base of `key`, when there is one.
pub fn base(cwd: &Path, key: &str) -> Result<Option<String>> {
    repo::try_resolve_commit(cwd, &base_ref(key))
}

/// Forgets the recorded base of `key`.
pub fn clear_base(cwd: &Path, key: &str) -> Result<()> {
    if base(cwd, key)?.is_some() {
        Cmd::git(cwd)
            .args(["update-ref", "-d", &base_ref(key)])
            .run()?;
    }
    Ok(())
}
