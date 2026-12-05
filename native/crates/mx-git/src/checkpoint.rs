//! Checkpoints (protocols.md §2.8): git plumbing over a temp index, stored
//! at `refs/multiplex/checkpoints/<id>`.
//!
//! **Save** never touches HEAD, the index or files. It records:
//! - `head`: the commit HEAD pointed at (absent on an unborn branch);
//! - `branch`: the branch ref HEAD was attached to (`refs/heads/<b>`, which
//!   may be unborn), or `detached`;
//! - `index-tree`: the tree of the real index (what was staged);
//! - `worktree-tree`: every tracked and untracked, non-ignored file
//!   (untracked nested git repositories are left out);
//! - `busy` / `unmerged` (only when set): a merge, rebase, cherry-pick or
//!   revert was in progress, or the index had conflicts. Save still works
//!   then, so an agent can keep working on a conflict: the worktree tree
//!   holds the files as they are (conflict markers included), and since a
//!   conflicted index has no tree, `index-tree` is HEAD's tree.
//!
//! The checkpoint commit has the worktree tree as its tree, HEAD as its
//! first parent and an "index commit" (the index tree on top of HEAD) as its
//! second parent, so all three stay reachable from the ref and survive
//! `git gc`. The identity is neutral and the commit is never signed.
//!
//! **Restore** puts the worktree back exactly: HEAD is re-attached to the
//! saved branch (or detached at the saved commit) and only that branch ref is
//! moved to the saved head (or deleted again, for an unborn branch); a branch
//! the agent switched to keeps its commits. Then `read-tree --reset -u
//! <worktree-tree>` runs through a temp index that describes the current
//! files (so only changed files are rewritten and files created since are
//! removed), any remaining untracked, non-ignored file not in the snapshot is
//! removed, and the real index is set back to the saved index tree.
//!
//! Ignored files and untracked nested repositories are never deleted. If one
//! stands where the checkpoint has a file or directory (a file `out` in the
//! checkpoint, a directory `out/` holding ignored logs now), it is moved to
//! `.multiplex/restore-aside/<id>-<millis>/` first and reported in
//! [`Restored::moved_aside`].
//!
//! Save refuses when the directory is not the worktree's toplevel. Restore
//! also refuses while a merge, rebase, cherry-pick or revert is in progress
//! (`GIT_BUSY`), while the index has unmerged entries, and when the saved
//! branch is checked out in another worktree.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mx_proto::{DiffFile, DiffStats};

use crate::cmd::{Cmd, split_nul};
use crate::diff;
use crate::error::{Error, Result};
use crate::repo;
use crate::snapshot;
use crate::worktree;

/// Where checkpoint refs live.
pub const REF_PREFIX: &str = "refs/multiplex/checkpoints/";

/// Refs under this prefix may be bulk-deleted by [`delete_refs`].
pub const MULTIPLEX_REF_ROOT: &str = "refs/multiplex/";

/// Where restore moves ignored files and nested repositories that stand in
/// the way of the checkpoint, relative to the worktree.
pub const RESTORE_ASIDE_DIR: &str = ".multiplex/restore-aside";

const IDENTITY_NAME: &str = "Multiplex";
const IDENTITY_EMAIL: &str = "checkpoints@multiplex.local";

/// A saved checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub id: String,
    /// `refs/multiplex/checkpoints/<id>`.
    pub ref_name: String,
    /// The checkpoint commit (its tree is `worktree_tree`).
    pub commit: String,
    /// HEAD when saved; `None` on an unborn branch.
    pub head: Option<String>,
    /// The branch ref HEAD was attached to when saved (`refs/heads/<b>`,
    /// possibly unborn); `None` when HEAD was detached.
    pub branch: Option<String>,
    /// What was staged. When `unmerged`, HEAD's tree (the empty tree on an
    /// unborn branch).
    pub index_tree: String,
    pub worktree_tree: String,
    /// The operation in progress when saved: "merge", "rebase",
    /// "cherry-pick" or "revert".
    pub busy: Option<String>,
    /// The index had unmerged (conflicted) entries when saved, so it had no
    /// tree of its own.
    pub unmerged: bool,
}

/// Something restore moved out of the way instead of deleting it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedAside {
    /// Where it was, relative to the worktree (no trailing slash).
    pub path: String,
    /// Where it is now (absolute).
    pub moved_to: PathBuf,
}

/// The result of [`restore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    pub checkpoint: Checkpoint,
    /// Ignored files or directories and untracked nested repositories that
    /// stood where the checkpoint has a file or directory. Usually empty.
    pub moved_aside: Vec<MovedAside>,
}

/// The ref name for a checkpoint id.
pub fn ref_name(id: &str) -> String {
    format!("{REF_PREFIX}{id}")
}

fn validate_id(cwd: &Path, id: &str) -> Result<()> {
    let invalid = || Error::InvalidName {
        kind: "checkpoint",
        name: id.to_string(),
    };
    if id.is_empty()
        || id.starts_with('-')
        || id.contains('/')
        || id.chars().any(char::is_whitespace)
    {
        return Err(invalid());
    }
    if Cmd::git(cwd)
        .args(["check-ref-format", &ref_name(id)])
        .succeeds()?
    {
        Ok(())
    } else {
        Err(invalid())
    }
}

/// The operation in progress in this worktree, if any: "merge", "rebase",
/// "cherry-pick" or "revert".
pub fn busy_operation(cwd: &Path) -> Result<Option<&'static str>> {
    const MARKERS: [(&str, &str); 5] = [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ];
    let mut cmd = Cmd::git(cwd);
    cmd.args(["rev-parse", "--path-format=absolute"]);
    for (marker, _) in MARKERS {
        cmd.args(["--git-path", marker]);
    }
    let out = cmd.text()?;
    for (path, (_, op)) in out.lines().zip(MARKERS) {
        if fs::symlink_metadata(path).is_ok() {
            return Ok(Some(op));
        }
    }
    Ok(None)
}

/// Whether the real index has unmerged (conflicted) entries.
pub fn has_unmerged(cwd: &Path) -> Result<bool> {
    Ok(!Cmd::git(cwd)
        .args(["ls-files", "--unmerged", "-z"])
        .run()?
        .is_empty())
}

/// Check that `cwd` is the toplevel of a worktree (not a subdirectory of
/// one, nor a plain folder inside an enclosing repository). Returns its
/// realpath. `INVALID_STATE` otherwise; `NOT_A_GIT_REPO` outside any repo.
pub fn ensure_toplevel(cwd: &Path) -> Result<PathBuf> {
    let real = repo::realpath(cwd).map_err(|_| Error::NotAGitRepo {
        path: cwd.to_path_buf(),
    })?;
    let top = repo::toplevel(&real)?;
    if top != real {
        return Err(Error::NotWorktreeRoot {
            path: real,
            toplevel: top,
        });
    }
    Ok(real)
}

/// Check that a checkpoint may be restored in `cwd`: it is the worktree's
/// toplevel, no merge/rebase/cherry-pick/revert is in progress and nothing is
/// unmerged. Returns the realpath of `cwd`.
pub fn ensure_checkpointable(cwd: &Path) -> Result<PathBuf> {
    let real = ensure_toplevel(cwd)?;
    if let Some(operation) = busy_operation(&real)? {
        return Err(Error::GitBusy { operation });
    }
    if has_unmerged(&real)? {
        return Err(Error::Unmerged);
    }
    Ok(real)
}

fn identity(cmd: &mut Cmd) -> &mut Cmd {
    cmd.env("GIT_AUTHOR_NAME", IDENTITY_NAME)
        .env("GIT_AUTHOR_EMAIL", IDENTITY_EMAIL)
        .env("GIT_COMMITTER_NAME", IDENTITY_NAME)
        .env("GIT_COMMITTER_EMAIL", IDENTITY_EMAIL)
}

fn commit_tree(cwd: &Path, tree: &str, parents: &[&str], message: &str) -> Result<String> {
    let mut cmd = Cmd::git(cwd);
    identity(&mut cmd).args(["commit-tree", "--no-gpg-sign", tree]);
    for p in parents {
        cmd.args(["-p", p]);
    }
    cmd.stdin(message.as_bytes().to_vec()).text()
}

struct Meta<'a> {
    id: &'a str,
    head: Option<&'a str>,
    branch: Option<&'a str>,
    index_tree: &'a str,
    worktree_tree: &'a str,
    busy: Option<&'a str>,
    unmerged: bool,
}

fn message(m: &Meta<'_>) -> String {
    let mut text = format!(
        "multiplex checkpoint {}\n\nhead: {}\nbranch: {}\nindex-tree: {}\nworktree-tree: {}\n",
        m.id,
        m.head.unwrap_or("none"),
        m.branch.unwrap_or("detached"),
        m.index_tree,
        m.worktree_tree,
    );
    if let Some(op) = m.busy {
        text.push_str(&format!("busy: {op}\n"));
    }
    if m.unmerged {
        text.push_str("unmerged: true\n");
    }
    text
}

/// HEAD's tree, or the (written) empty tree on an unborn branch.
fn head_tree(cwd: &Path, head: Option<&str>) -> Result<String> {
    match head {
        Some(h) => Cmd::git(cwd)
            .args(["rev-parse", "--verify", &format!("{h}^{{tree}}")])
            .text(),
        None => Cmd::git(cwd)
            .args(["hash-object", "-w", "-t", "tree", "--stdin"])
            .stdin(Vec::new())
            .text(),
    }
}

/// Save a checkpoint of `cwd` (which must be a worktree's toplevel) as
/// `refs/multiplex/checkpoints/<id>`, replacing an existing one with that id.
///
/// Works during a merge, rebase, cherry-pick or revert and with a conflicted
/// index (see the module docs); only restore refuses those states.
pub fn save(cwd: &Path, id: &str) -> Result<Checkpoint> {
    let cwd = ensure_toplevel(cwd)?;
    validate_id(&cwd, id)?;
    let head = repo::head_commit(&cwd)?;
    let branch = repo::head_ref(&cwd)?;
    let busy = busy_operation(&cwd)?.map(str::to_string);
    let snap = snapshot::take(&cwd)?;
    let worktree_tree = snap.worktree_tree.clone();
    let snap_index_tree = snap.index_tree.clone();
    drop(snap);
    let (index_tree, unmerged) = match snap_index_tree {
        Some(tree) => (tree, false),
        None if has_unmerged(&cwd)? => (head_tree(&cwd, head.as_deref())?, true),
        None => {
            return Err(Error::Unexpected(
                "git write-tree could not write the index".into(),
            ));
        }
    };

    let head_parent: Vec<&str> = head.as_deref().into_iter().collect();
    let index_commit = commit_tree(
        &cwd,
        &index_tree,
        &head_parent,
        &format!("multiplex checkpoint {id} (index)\n"),
    )?;
    let mut parents = head_parent.clone();
    parents.push(&index_commit);
    let commit = commit_tree(
        &cwd,
        &worktree_tree,
        &parents,
        &message(&Meta {
            id,
            head: head.as_deref(),
            branch: branch.as_deref(),
            index_tree: &index_tree,
            worktree_tree: &worktree_tree,
            busy: busy.as_deref(),
            unmerged,
        }),
    )?;
    let ref_name = ref_name(id);
    Cmd::git(&cwd)
        .args([
            "update-ref",
            "-m",
            "multiplex checkpoint",
            &ref_name,
            &commit,
        ])
        .run()?;
    Ok(Checkpoint {
        id: id.to_string(),
        ref_name,
        commit,
        head,
        branch,
        index_tree,
        worktree_tree,
        busy,
        unmerged,
    })
}

fn valid_branch_ref(cwd: &Path, name: &str) -> Result<bool> {
    Ok(name.starts_with("refs/heads/")
        && !name.contains(char::is_whitespace)
        && Cmd::git(cwd).args(["check-ref-format", name]).succeeds()?)
}

/// Read a checkpoint back from its ref. `NOT_FOUND` if there is none.
///
/// A checkpoint written before `branch` was recorded is taken to belong to
/// the branch HEAD is attached to now (detached if HEAD is detached).
pub fn load(cwd: &Path, id: &str) -> Result<Checkpoint> {
    validate_id(cwd, id)?;
    let ref_name = ref_name(id);
    let commit = Cmd::git(cwd)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{ref_name}^{{commit}}"),
        ])
        .opt_text()?
        .filter(|c| !c.is_empty())
        .ok_or_else(|| Error::not_found(format!("checkpoint {id}")))?;
    let body = Cmd::git(cwd).args(["cat-file", "commit", &commit]).text()?;
    // The metadata is the message body after the subject line.
    let message = body.split_once("\n\n").map(|(_, m)| m).unwrap_or("");
    let fields: HashMap<&str, &str> = message
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(": "))
        .map(|(k, v)| (k, v.trim()))
        .collect();
    let bad = || Error::Unexpected(format!("checkpoint {id} has no checkpoint metadata"));
    let field = |name: &str| fields.get(name).map(|v| v.to_string());
    let head = field("head").ok_or_else(bad)?;
    let index_tree = field("index-tree").ok_or_else(bad)?;
    let worktree_tree = field("worktree-tree").ok_or_else(bad)?;
    let branch = match fields.get("branch") {
        Some(&"detached") => None,
        Some(b) if valid_branch_ref(cwd, b)? => Some(b.to_string()),
        Some(b) => {
            return Err(Error::Unexpected(format!(
                "checkpoint {id} records an invalid branch {b:?}"
            )));
        }
        None => repo::head_ref(cwd)?,
    };
    Ok(Checkpoint {
        id: id.to_string(),
        ref_name,
        commit,
        head: Some(head).filter(|h| h != "none"),
        branch,
        index_tree,
        worktree_tree,
        busy: field("busy"),
        unmerged: fields.get("unmerged") == Some(&"true"),
    })
}

/// Ids of all checkpoints in the repository, sorted.
pub fn list(cwd: &Path) -> Result<Vec<String>> {
    let out = Cmd::git(cwd)
        .args(["for-each-ref", "--format=%(refname)", REF_PREFIX])
        .text()?;
    Ok(out
        .lines()
        .filter_map(|r| r.strip_prefix(REF_PREFIX))
        .map(str::to_string)
        .collect())
}

/// Put the worktree back exactly as it was at checkpoint `id`: same branch
/// and HEAD, same staged state, same files. Files created since are removed;
/// ignored files and nested repositories are never deleted (see the module
/// docs for the rare case where one is moved aside).
pub fn restore(cwd: &Path, id: &str) -> Result<Restored> {
    restore_inner(cwd, id, true)
}

/// Put the files and the index of `cwd` back as they were at checkpoint
/// `id` (steps 0, 2, 3 and 4 of [`restore`]) **without** touching refs or
/// HEAD: whatever branch `cwd` is on stays there, at its commit. Used to
/// start a new worktree (already on its own branch at the checkpoint's
/// commit) from another worktree's checkpoint, whose saved branch is
/// usually checked out over there.
pub fn restore_files(cwd: &Path, id: &str) -> Result<Restored> {
    restore_inner(cwd, id, false)
}

fn restore_inner(cwd: &Path, id: &str, move_head: bool) -> Result<Restored> {
    let cwd = ensure_checkpointable(cwd)?;
    let cp = load(&cwd, id)?;
    let objects = [
        (cp.index_tree.as_str(), "tree"),
        (cp.worktree_tree.as_str(), "tree"),
    ]
    .into_iter()
    .chain(cp.head.as_deref().map(|h| (h, "commit")));
    for (oid, kind) in objects {
        if !Cmd::git(&cwd)
            .args(["cat-file", "-e", &format!("{oid}^{{{kind}}}")])
            .succeeds()?
        {
            return Err(Error::not_found(format!("{kind} {oid} of checkpoint {id}")));
        }
    }
    let current_ref = repo::head_ref(&cwd)?;
    if move_head {
        check_head_target(&cwd, &cp, current_ref.as_deref())?;
    }

    // A temp index describing the files as they are now. read-tree -u from it
    // rewrites only what differs and removes what the snapshot lacks.
    let current = snapshot::take(&cwd)?;
    let tmp = current.temp_index.path();

    // 0. Ignored files and nested repos that read-tree would delete because
    //    the checkpoint has a file or directory where they are.
    let moved_aside = move_obstructions_aside(&cwd, tmp, &cp)?;

    // 1. The saved branch (or a detached HEAD) back at the saved commit.
    if move_head {
        restore_head(&cwd, &cp, current_ref.as_deref())?;
    }

    // 2. Files back to the saved worktree tree.
    Cmd::git(&cwd)
        .index_file(tmp)
        .args(["read-tree", "--reset", "-u", &cp.worktree_tree])
        .run()?;

    // 3. Anything untracked and not ignored that the snapshot lacks.
    let leftovers = Cmd::git(&cwd)
        .index_file(tmp)
        .args(["ls-files", "-z", "--others", "--exclude-standard"])
        .run()?;
    for rel in split_nul(&leftovers) {
        if rel.ends_with('/') {
            continue; // a nested repository; never delete those
        }
        let path = cwd.join(&rel);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.is_dir() => {
                fs::remove_file(&path)
                    .map_err(|e| Error::io(format!("removing {}", path.display()), e))?;
                prune_empty_dirs(&cwd, path.parent());
            }
            _ => {}
        }
    }
    drop(current);

    // 4. The real index back to what was staged; keep stat info where it matches.
    Cmd::git(&cwd)
        .args(["read-tree", "--reset", &cp.index_tree])
        .run()?;
    let _ = Cmd::git(&cwd)
        .args(["update-index", "-q", "--refresh"])
        .output()?;
    Ok(Restored {
        checkpoint: cp,
        moved_aside,
    })
}

/// Refuse up front when HEAD cannot be put back: a detached checkpoint with
/// no commit, or a saved branch that another worktree has checked out.
fn check_head_target(cwd: &Path, cp: &Checkpoint, current_ref: Option<&str>) -> Result<()> {
    let Some(branch) = cp.branch.as_deref() else {
        return match cp.head {
            Some(_) => Ok(()),
            None => Err(Error::InvalidState(format!(
                "checkpoint {} has neither a branch nor a commit to restore",
                cp.id
            ))),
        };
    };
    if current_ref == Some(branch) {
        return Ok(());
    }
    let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    for wt in worktree::list_worktrees(cwd)? {
        if wt.prunable || wt.branch.as_deref() != Some(short) {
            continue;
        }
        let same = repo::realpath(&wt.path).is_ok_and(|p| p == cwd);
        if !same {
            return Err(Error::BranchCheckedOut {
                branch: short.to_string(),
                path: wt.path,
            });
        }
    }
    Ok(())
}

/// Step 1 of restore. Only the saved branch ref (never whatever HEAD points
/// at now) is moved, and HEAD is re-attached to it; a detached checkpoint
/// detaches HEAD at the saved commit.
fn restore_head(cwd: &Path, cp: &Checkpoint, current_ref: Option<&str>) -> Result<()> {
    let reason = format!("multiplex: restore checkpoint {}", cp.id);
    match (cp.branch.as_deref(), cp.head.as_deref()) {
        (Some(branch), head) => {
            let attached = current_ref == Some(branch);
            match head {
                // Through HEAD when attached, so HEAD's reflog records it too.
                Some(h) => {
                    let target = if attached { "HEAD" } else { branch };
                    Cmd::git(cwd)
                        .args(["update-ref", "-m", &reason, target, h])
                        .run()?;
                }
                // Back to an unborn branch: delete the branch ref itself.
                None => {
                    if repo::try_resolve_commit(cwd, branch)?.is_some() {
                        Cmd::git(cwd)
                            .args(["update-ref", "-m", &reason, "-d", branch])
                            .run()?;
                    }
                }
            }
            if !attached {
                Cmd::git(cwd)
                    .args(["symbolic-ref", "-m", &reason, "HEAD", branch])
                    .run()?;
            }
        }
        (None, Some(h)) => {
            Cmd::git(cwd)
                .args(["update-ref", "--no-deref", "-m", &reason, "HEAD", h])
                .run()?;
        }
        (None, None) => {
            return Err(Error::InvalidState(format!(
                "checkpoint {} has neither a branch nor a commit to restore",
                cp.id
            )));
        }
    }
    Ok(())
}

/// Ignored entries (`dir/` for a wholly ignored directory) and untracked
/// nested repositories, relative to `index`, as (top-relative path without
/// trailing slash, is a directory).
fn protected_entries(cwd: &Path, index: &Path) -> Result<Vec<(String, bool)>> {
    let ignored = Cmd::git(cwd)
        .index_file(index)
        .args([
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--full-name",
            "--",
            ":(top)",
        ])
        .run()?;
    let mut entries: Vec<(String, bool)> = split_nul(&ignored)
        .into_iter()
        .filter_map(|p| match p.strip_suffix('/') {
            Some("") => None,
            Some(dir) => Some((dir.to_string(), true)),
            None => Some((p, false)),
        })
        .collect();
    entries.extend(
        snapshot::untracked_nested_repos(cwd, index)?
            .into_iter()
            .map(|p| (p, true)),
    );
    Ok(entries)
}

/// Whether `kind` (from `ls-tree`) is a directory on disk once checked out.
fn is_dir_kind(kind: &str) -> bool {
    kind == "tree" || kind == "commit"
}

/// The protected entries that `read-tree --reset -u <tree>` would delete:
/// those below a path the tree has as a file, a directory where the tree has
/// a file, and a file where the tree has a directory. Sorted, outermost
/// first, without entries inside another one listed.
fn obstructions(cwd: &Path, index: &Path, tree: &str) -> Result<Vec<String>> {
    let protected = protected_entries(cwd, index)?;
    if protected.is_empty() {
        return Ok(Vec::new());
    }
    let listing = Cmd::git(cwd)
        .args(["ls-tree", "-r", "-t", "-z", "--full-tree", tree])
        .run()?;
    // "<mode> SP <type> SP <oid> TAB <path>"
    let target: HashMap<String, bool> = split_nul(&listing)
        .into_iter()
        .filter_map(|rec| {
            let (meta, path) = rec.split_once('\t')?;
            let kind = meta.split(' ').nth(1)?;
            Some((path.to_string(), is_dir_kind(kind)))
        })
        .collect();
    let is_file_in_target = |p: &str| target.get(p) == Some(&false);
    let mut hits: Vec<String> = protected
        .into_iter()
        .filter(|(path, is_dir)| {
            let below_a_file = path
                .match_indices('/')
                .any(|(i, _)| is_file_in_target(&path[..i]));
            let kind_clash = match target.get(path.as_str()) {
                Some(&target_is_dir) => target_is_dir != *is_dir,
                None => false,
            };
            below_a_file || kind_clash
        })
        .map(|(path, _)| path)
        .collect();
    hits.sort();
    hits.dedup();
    let mut outermost: Vec<String> = Vec::new();
    let mut taken: HashSet<String> = HashSet::new();
    for path in hits {
        let inside_taken = path
            .match_indices('/')
            .any(|(i, _)| taken.contains(&path[..i]));
        if !inside_taken {
            taken.insert(path.clone());
            outermost.push(path);
        }
    }
    Ok(outermost)
}

/// Move the [`obstructions`] for `cp` to `.multiplex/restore-aside/…`.
fn move_obstructions_aside(cwd: &Path, index: &Path, cp: &Checkpoint) -> Result<Vec<MovedAside>> {
    let paths = obstructions(cwd, index, &cp.worktree_tree)?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let scratch = worktree::SCRATCH_DIR;
    if let Some(p) = paths
        .iter()
        .find(|p| *p == scratch || p.starts_with(&format!("{scratch}/")))
    {
        return Err(Error::InvalidState(format!(
            "restoring checkpoint {} would replace {p}; move it away first",
            cp.id
        )));
    }
    // Keep the moved files out of every snapshot and out of step 3's cleanup.
    worktree::exclude_scratch_dir(cwd)?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let base = cwd.join(RESTORE_ASIDE_DIR);
    let mut aside = base.join(format!("{}-{millis}", cp.id));
    let mut n = 1;
    while fs::symlink_metadata(&aside).is_ok() {
        aside = base.join(format!("{}-{millis}-{n}", cp.id));
        n += 1;
    }
    let mut moved = Vec::with_capacity(paths.len());
    for path in paths {
        let from = cwd.join(&path);
        let to = aside.join(&path);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| Error::io(format!("creating {}", parent.display()), e))?;
        }
        fs::rename(&from, &to)
            .map_err(|e| Error::io(format!("moving {} to {}", from.display(), to.display()), e))?;
        moved.push(MovedAside { path, moved_to: to });
    }
    Ok(moved)
}

/// Remove now-empty directories from `dir` up to (not including) `root`.
fn prune_empty_dirs(root: &Path, mut dir: Option<&Path>) {
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) || fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

/// Delete one checkpoint. Deleting a missing one is not an error.
pub fn delete(cwd: &Path, id: &str) -> Result<()> {
    validate_id(cwd, id)?;
    delete_ref_list(cwd, &[ref_name(id)])
}

/// Delete every ref whose full name starts with `prefix`, which must be
/// inside `refs/multiplex/` (for example `refs/multiplex/checkpoints/session-<sid>-`).
/// Returns how many were deleted.
pub fn delete_refs(cwd: &Path, prefix: &str) -> Result<usize> {
    if !prefix.starts_with(MULTIPLEX_REF_ROOT) {
        return Err(Error::InvalidName {
            kind: "ref prefix (must be inside refs/multiplex/)",
            name: prefix.into(),
        });
    }
    let out = Cmd::git(cwd)
        .args(["for-each-ref", "--format=%(refname)", MULTIPLEX_REF_ROOT])
        .text()?;
    let refs: Vec<String> = out
        .lines()
        .filter(|r| r.starts_with(prefix))
        .map(str::to_string)
        .collect();
    delete_ref_list(cwd, &refs)?;
    Ok(refs.len())
}

/// Delete every checkpoint whose id starts with `id_prefix`.
pub fn delete_checkpoints(cwd: &Path, id_prefix: &str) -> Result<usize> {
    delete_refs(cwd, &format!("{REF_PREFIX}{id_prefix}"))
}

fn delete_ref_list(cwd: &Path, refs: &[String]) -> Result<()> {
    if refs.is_empty() {
        return Ok(());
    }
    let mut input = String::new();
    for r in refs {
        input.push_str("delete ");
        input.push_str(r);
        input.push('\n');
    }
    Cmd::git(cwd)
        .args(["update-ref", "--stdin"])
        .stdin(input)
        .run()
        .map(|_| ())
}

/// The files that changed between two checkpoints (worktree trees).
pub fn diff(cwd: &Path, from_id: &str, to_id: &str) -> Result<Vec<DiffFile>> {
    let (from, to) = (load(cwd, from_id)?, load(cwd, to_id)?);
    diff::diff(cwd, &from.worktree_tree, &to.worktree_tree)
}

/// Stats between two checkpoints (for `turn_ended.stats`).
pub fn diff_stats(cwd: &Path, from_id: &str, to_id: &str) -> Result<DiffStats> {
    let (from, to) = (load(cwd, from_id)?, load(cwd, to_id)?);
    diff::diff_stats(cwd, &from.worktree_tree, &to.worktree_tree)
}
