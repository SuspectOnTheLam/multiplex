//! Spotlight (protocols §5.4.2): mirror a workspace's working tree into the
//! repository root, so tools that only know the root (a dev server, an IDE)
//! see the workspace's changes, and put the root back afterwards.
//!
//! - [`check_root`]: the root must be clean (no tracked changes, no
//!   untracked non-ignored files), on a branch, with no operation in
//!   progress.
//! - [`begin`]: records the root's HEAD as `refs/multiplex/spotlight/<key>/pre`
//!   and seeds a private index (`<gitdir>/multiplex-spotlight-<key>.index`)
//!   from it. The root's real index and HEAD are never touched.
//! - [`sync`]: snapshots the worktree into a tree and applies it to the
//!   root's files with `read-tree -u --reset` on the private index, then
//!   removes untracked non-ignored files the tree doesn't have.
//! - [`restore`]: applies the `pre` tree the same way, deletes the private
//!   index and the ref. Works without the private index (after a crash).

use std::path::{Path, PathBuf};

use crate::cmd::{Cmd, TempPath, split_nul};
use crate::error::{Error, Result};
use crate::{checkpoint, repo, snapshot};

/// Why the root can't be spotlighted (`data.kind` of the error).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootProblem {
    /// Tracked changes or untracked files.
    Dirty,
    /// HEAD is not on a branch.
    DetachedHead,
    /// A merge, rebase, cherry-pick or revert is in progress.
    OperationInProgress,
}

impl RootProblem {
    pub fn kind(self) -> &'static str {
        match self {
            RootProblem::Dirty => "rootDirty",
            RootProblem::DetachedHead => "detachedHead",
            RootProblem::OperationInProgress => "operationInProgress",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            RootProblem::Dirty => {
                "The repository root has uncommitted changes. Commit or stash them first."
            }
            RootProblem::DetachedHead => {
                "The repository root is not on a branch. Check out a branch first."
            }
            RootProblem::OperationInProgress => {
                "A merge, rebase or cherry-pick is in progress in the repository root."
            }
        }
    }
}

/// The ref holding the root's HEAD from before the spotlight.
pub fn pre_ref(key: &str) -> String {
    format!("refs/multiplex/spotlight/{key}/pre")
}

fn index_path(root: &Path, key: &str) -> Result<PathBuf> {
    repo::git_path(root, &format!("multiplex-spotlight-{key}.index"))
}

/// Whether the root may be spotlighted.
pub fn check_root(root: &Path) -> Result<Option<RootProblem>> {
    if checkpoint::busy_operation(root)?.is_some() {
        return Ok(Some(RootProblem::OperationInProgress));
    }
    if repo::head_ref(root)?.is_none() {
        return Ok(Some(RootProblem::DetachedHead));
    }
    let status = Cmd::git(root)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
        ])
        .run()?;
    if !split_nul(&status).is_empty() {
        return Ok(Some(RootProblem::Dirty));
    }
    Ok(None)
}

/// Whether a spotlight of `key` was left behind (its `pre` ref exists).
pub fn is_pending(root: &Path, key: &str) -> Result<bool> {
    Ok(Cmd::git(root)
        .args(["rev-parse", "--verify", "--quiet", &pre_ref(key)])
        .opt_text()?
        .is_some())
}

/// Records the root's HEAD and seeds the private index.
pub fn begin(root: &Path, key: &str) -> Result<String> {
    let head = repo::head_commit(root)?
        .ok_or_else(|| Error::Unexpected("the repository root has no commits".into()))?;
    Cmd::git(root)
        .args([
            "update-ref",
            "-m",
            "multiplex spotlight",
            &pre_ref(key),
            &head,
        ])
        .run()?;
    let index = index_path(root, key)?;
    let _ = std::fs::remove_file(&index);
    Cmd::git(root)
        .index_file(&index)
        .args(["read-tree", &head])
        .run()?;
    Ok(head)
}

/// Makes the root's files match `tree`, given that `index` describes what
/// was applied before (or the root's current files).
fn apply_tree(root: &Path, index: &Path, tree: &str) -> Result<()> {
    Cmd::git(root)
        .index_file(index)
        .args(["read-tree", "-u", "--reset", tree])
        .run()?;
    // Untracked, non-ignored files the tree doesn't have.
    let out = Cmd::git(root)
        .index_file(index)
        .args([
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--full-name",
        ])
        .run()?;
    for rel in split_nul(&out) {
        let path = root.join(&rel);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if !m.is_dir() => {
                let _ = std::fs::remove_file(&path);
                prune_empty_dirs(root, path.parent());
            }
            _ => {}
        }
    }
    Ok(())
}

fn prune_empty_dirs(root: &Path, mut dir: Option<&Path>) {
    while let Some(d) = dir {
        if d == root || !d.starts_with(root) {
            return;
        }
        if std::fs::remove_dir(d).is_err() {
            return;
        }
        dir = d.parent();
    }
}

/// Applies the worktree's current files to the root. Returns the tree.
pub fn sync(root: &Path, worktree: &Path, key: &str) -> Result<String> {
    let tree = snapshot::take(worktree)?.worktree_tree;
    let index = index_path(root, key)?;
    if !index.exists() {
        seed_from_files(root, &index)?;
    }
    apply_tree(root, &index, &tree)?;
    Ok(tree)
}

/// A private index describing the root's files as they are now.
fn seed_from_files(root: &Path, index: &Path) -> Result<()> {
    let tree = snapshot::take(root)?.worktree_tree;
    Cmd::git(root)
        .index_file(index)
        .args(["read-tree", &tree])
        .run()?;
    Ok(())
}

/// Puts the root back to the `pre` commit's files and forgets the
/// spotlight. A no-op when none is pending.
pub fn restore(root: &Path, key: &str) -> Result<()> {
    let pre = pre_ref(key);
    let Some(commit) = Cmd::git(root)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{pre}^{{commit}}"),
        ])
        .opt_text()?
    else {
        return Ok(());
    };
    let index = index_path(root, key)?;
    let temp;
    let used: &Path = if index.exists() {
        &index
    } else {
        temp = TempPath::new("mx-spotlight-index");
        seed_from_files(root, temp.path())?;
        temp.path()
    };
    apply_tree(root, used, &format!("{commit}^{{tree}}"))?;
    // The real index may have picked up stat changes; refresh quietly.
    let _ = Cmd::git(root)
        .args(["update-index", "-q", "--refresh"])
        .output();
    let _ = std::fs::remove_file(&index);
    Cmd::git(root).args(["update-ref", "-d", &pre]).run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap().join("root");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        std::fs::write(root.join("gone.txt"), "x\n").unwrap();
        std::fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let wt = root.parent().unwrap().join("wt");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                wt.to_str().unwrap(),
            ],
        );
        (tmp, root, wt)
    }

    #[test]
    fn spotlight_round_trip() {
        let (_tmp, root, wt) = setup();
        assert_eq!(check_root(&root).unwrap(), None);
        begin(&root, "r1").unwrap();
        assert!(is_pending(&root, "r1").unwrap());

        std::fs::write(wt.join("a.txt"), "changed\n").unwrap();
        std::fs::remove_file(wt.join("gone.txt")).unwrap();
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join("src/new.txt"), "new\n").unwrap();
        sync(&root, &wt, "r1").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "changed\n"
        );
        assert!(!root.join("gone.txt").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("src/new.txt")).unwrap(),
            "new\n"
        );
        // The root's HEAD and index are untouched: the changes show as
        // working-tree changes.
        assert_eq!(git(&root, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");

        // A second sync removes a file the worktree dropped again, and a
        // stray file created in the root; ignored files stay.
        std::fs::remove_file(wt.join("src/new.txt")).unwrap();
        std::fs::write(root.join("stray.txt"), "s").unwrap();
        std::fs::create_dir_all(root.join("ignored")).unwrap();
        std::fs::write(root.join("ignored/cache"), "c").unwrap();
        sync(&root, &wt, "r1").unwrap();
        assert!(!root.join("src/new.txt").exists());
        assert!(!root.join("src").exists());
        assert!(!root.join("stray.txt").exists());
        assert!(root.join("ignored/cache").exists());

        restore(&root, "r1").unwrap();
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "a\n");
        assert!(root.join("gone.txt").exists());
        assert!(!is_pending(&root, "r1").unwrap());
        assert_eq!(check_root(&root).unwrap(), None);
        // Restoring twice is harmless.
        restore(&root, "r1").unwrap();
    }

    #[test]
    fn restore_without_private_index() {
        let (_tmp, root, wt) = setup();
        begin(&root, "r2").unwrap();
        std::fs::write(wt.join("added.txt"), "x").unwrap();
        sync(&root, &wt, "r2").unwrap();
        assert!(root.join("added.txt").exists());
        // A crash lost the private index.
        let _ = std::fs::remove_file(index_path(&root, "r2").unwrap());
        restore(&root, "r2").unwrap();
        assert!(!root.join("added.txt").exists());
        assert_eq!(check_root(&root).unwrap(), None);
    }

    #[test]
    fn root_checks() {
        let (_tmp, root, _wt) = setup();
        std::fs::write(root.join("a.txt"), "dirty\n").unwrap();
        assert_eq!(check_root(&root).unwrap(), Some(RootProblem::Dirty));
        git(&root, &["checkout", "-q", "--", "a.txt"]);
        std::fs::write(root.join("untracked.txt"), "u").unwrap();
        assert_eq!(check_root(&root).unwrap(), Some(RootProblem::Dirty));
        std::fs::remove_file(root.join("untracked.txt")).unwrap();
        let head = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["checkout", "-q", "--detach", &head]);
        assert_eq!(check_root(&root).unwrap(), Some(RootProblem::DetachedHead));
        assert_eq!(RootProblem::DetachedHead.kind(), "detachedHead");
    }
}
