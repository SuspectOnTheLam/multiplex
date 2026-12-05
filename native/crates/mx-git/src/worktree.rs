//! Linked worktrees: add, remove, list, and the shared `info/exclude`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::cmd::Cmd;
use crate::error::{Error, IoContext, Result, summarize};
use crate::repo;

/// The per-worktree scratch dir (protocols.md §2.1).
pub const SCRATCH_DIR: &str = ".multiplex";

/// One entry of `git worktree list`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    /// The checked-out commit; `None` for a bare repo or an unborn branch.
    pub head: Option<String>,
    /// Short branch name; `None` when detached or bare.
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub locked: bool,
    pub prunable: bool,
}

/// The result of [`add_worktree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedWorktree {
    /// Realpath of the new worktree.
    pub path: PathBuf,
    pub branch: String,
    /// The commit the branch was created at.
    pub commit: String,
    /// Set when `git worktree add` exited non-zero but left a valid worktree
    /// (for example a failing post-checkout hook or LFS smudge). Its stderr.
    pub warning: Option<String>,
}

/// All worktrees of the repository containing `repo`, main checkout first.
pub fn list_worktrees(repo: &Path) -> Result<Vec<WorktreeInfo>> {
    let out = Cmd::git(repo)
        .args(["worktree", "list", "--porcelain", "-z"])
        .run()?;
    let mut list = Vec::new();
    let mut cur: Option<WorktreeInfo> = None;
    for field in out.split(|b| *b == 0) {
        let field = String::from_utf8_lossy(field);
        if field.is_empty() {
            if let Some(w) = cur.take() {
                list.push(w);
            }
            continue;
        }
        let (key, value) = field.split_once(' ').unwrap_or((&field, ""));
        if key == "worktree" {
            if let Some(w) = cur.take() {
                list.push(w);
            }
            cur = Some(WorktreeInfo {
                path: PathBuf::from(value),
                ..Default::default()
            });
            continue;
        }
        let Some(w) = cur.as_mut() else { continue };
        match key {
            "HEAD" => w.head = Some(value.to_string()).filter(|h| !h.chars().all(|c| c == '0')),
            "branch" => {
                w.branch = Some(
                    value
                        .strip_prefix("refs/heads/")
                        .unwrap_or(value)
                        .to_string(),
                )
            }
            "bare" => w.bare = true,
            "detached" => w.detached = true,
            "locked" => w.locked = true,
            "prunable" => w.prunable = true,
            _ => {}
        }
    }
    if let Some(w) = cur {
        list.push(w);
    }
    Ok(list)
}

/// Where `branch` is checked out, if anywhere (prunable entries ignored).
pub fn branch_checked_out_at(repo: &Path, branch: &str) -> Result<Option<PathBuf>> {
    Ok(list_worktrees(repo)?
        .into_iter()
        .find(|w| !w.prunable && w.branch.as_deref() == Some(branch))
        .map(|w| w.path))
}

/// `BRANCH_CHECKED_OUT` if `branch` is checked out in any worktree.
pub fn ensure_branch_not_checked_out(repo: &Path, branch: &str) -> Result<()> {
    match branch_checked_out_at(repo, branch)? {
        Some(path) => Err(Error::BranchCheckedOut {
            branch: branch.to_string(),
            path,
        }),
        None => Ok(()),
    }
}

fn ensure_path_free(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(format!("checking {}", path.display()), e)),
        Ok(meta) if meta.is_dir() => {
            let empty = fs::read_dir(path)
                .ctx(|| format!("reading {}", path.display()))?
                .next()
                .is_none();
            if empty {
                Ok(())
            } else {
                Err(Error::PathOccupied {
                    path: path.to_path_buf(),
                })
            }
        }
        Ok(_) => Err(Error::PathOccupied {
            path: path.to_path_buf(),
        }),
    }
}

/// Whether `path` is a working worktree of `repo` with `branch` checked out.
fn is_valid_worktree(repo: &Path, path: &Path, branch: &str) -> bool {
    let Ok(real) = fs::canonicalize(path) else {
        return false;
    };
    let Ok(top) = repo::toplevel(&real) else {
        return false;
    };
    if top != real {
        return false;
    }
    let registered = list_worktrees(repo)
        .map(|l| {
            l.iter().any(|w| {
                fs::canonicalize(&w.path)
                    .map(|p| p == real)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    registered && repo::current_branch(&real).ok().flatten().as_deref() == Some(branch)
}

/// `git worktree add -b <branch> <path> <commit>`.
///
/// Refuses with `BRANCH_EXISTS` when the local branch exists and with
/// `PATH_OCCUPIED` when `path` exists and is not an empty directory. Parent
/// directories are created. A non-zero exit that still left a valid worktree
/// is reported as [`AddedWorktree::warning`], not an error. A failed add is
/// cleaned up (the half-made worktree and the new branch are removed).
pub fn add_worktree(repo: &Path, path: &Path, branch: &str, commit: &str) -> Result<AddedWorktree> {
    repo::validate_branch_name(repo, branch)?;
    let commit = repo::resolve_commit(repo, commit)?;
    if repo::local_branch_exists(repo, branch)? {
        return Err(Error::BranchExists {
            branch: branch.to_string(),
        });
    }
    ensure_path_free(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).ctx(|| format!("creating {}", parent.display()))?;
    }
    let mut cmd = Cmd::git(repo);
    cmd.args(["worktree", "add", "--quiet", "-b", branch])
        .arg(path)
        .arg(&commit);
    let out = cmd.output()?;
    let warning = if out.success() {
        None
    } else if is_valid_worktree(repo, path, branch) {
        Some(summarize(&out.stderr))
    } else {
        // Someone else created the branch or the folder in the meantime.
        if out.stderr.contains("a branch named") {
            return Err(Error::BranchExists {
                branch: branch.to_string(),
            });
        }
        if out.stderr.contains("already exists") {
            return Err(Error::PathOccupied {
                path: path.to_path_buf(),
            });
        }
        // Undo whatever was left behind; the branch did not exist before.
        let registered = list_worktrees(repo)
            .map(|l| l.iter().any(|w| w.branch.as_deref() == Some(branch)))
            .unwrap_or(false);
        if registered {
            let _ = Cmd::git(repo)
                .args(["worktree", "remove", "--force"])
                .arg(path)
                .output();
        }
        let _ = Cmd::git(repo).args(["worktree", "prune"]).output();
        if repo::local_branch_exists(repo, branch).unwrap_or(false)
            && branch_checked_out_at(repo, branch).ok().flatten().is_none()
        {
            let _ = Cmd::git(repo).args(["branch", "-D", branch]).output();
        }
        return Err(cmd.failure(&out));
    };
    Ok(AddedWorktree {
        path: repo::realpath(path)?,
        branch: branch.to_string(),
        commit,
        warning,
    })
}

/// `git worktree add <path> <branch>` for a branch that already exists (for
/// restoring an archived workspace). `BRANCH_CHECKED_OUT` if it is checked
/// out elsewhere, `NOT_FOUND` if it does not exist.
pub fn add_worktree_for_branch(repo: &Path, path: &Path, branch: &str) -> Result<AddedWorktree> {
    repo::validate_branch_name(repo, branch)?;
    if !repo::local_branch_exists(repo, branch)? {
        return Err(Error::not_found(format!("branch {branch}")));
    }
    ensure_branch_not_checked_out(repo, branch)?;
    ensure_path_free(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).ctx(|| format!("creating {}", parent.display()))?;
    }
    let commit = repo::resolve_commit(repo, &format!("refs/heads/{branch}"))?;
    let mut cmd = Cmd::git(repo);
    cmd.args(["worktree", "add", "--quiet"])
        .arg(path)
        .arg(branch);
    let out = cmd.output()?;
    let warning = if out.success() {
        None
    } else if is_valid_worktree(repo, path, branch) {
        Some(summarize(&out.stderr))
    } else {
        let _ = Cmd::git(repo).args(["worktree", "prune"]).output();
        return Err(cmd.failure(&out));
    };
    Ok(AddedWorktree {
        path: repo::realpath(path)?,
        branch: branch.to_string(),
        commit,
        warning,
    })
}

/// Whether `path/.git` is a gitfile pointing into `common`'s worktrees dir.
fn is_linked_worktree_of(path: &Path, common: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path.join(".git")) else {
        return false;
    };
    let Some(gitdir) = text.trim().strip_prefix("gitdir:") else {
        return false;
    };
    let gitdir = PathBuf::from(gitdir.trim());
    let gitdir = if gitdir.is_absolute() {
        gitdir
    } else {
        path.join(gitdir)
    };
    let worktrees = common.join("worktrees");
    let gitdir_real = fs::canonicalize(&gitdir).unwrap_or(gitdir);
    let worktrees_real = fs::canonicalize(&worktrees).unwrap_or(worktrees);
    gitdir_real.starts_with(worktrees_real)
}

/// `git worktree remove --force <path>` then `git worktree prune`.
///
/// If the folder survives (git no longer knew it, or it held files git would
/// not delete) it is deleted only when it is still recognizably a linked
/// worktree of this repository, or an empty directory. Never touches the main
/// checkout. Removing a path that does not exist just prunes.
pub fn remove_worktree(repo: &Path, path: &Path) -> Result<()> {
    let main = repo::main_checkout(repo)?;
    if let Ok(real) = fs::canonicalize(path)
        && real == main
    {
        return Err(Error::InvalidName {
            kind: "worktree (the main checkout)",
            name: path.display().to_string(),
        });
    }
    let common = repo::common_dir(&main)?;
    let mut cmd = Cmd::git(&main);
    cmd.args(["worktree", "remove", "--force"]).arg(path);
    let out = cmd.output()?;
    Cmd::git(&main).args(["worktree", "prune"]).run()?;
    if fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    let empty_dir = fs::read_dir(path)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false);
    if empty_dir {
        return fs::remove_dir(path).ctx(|| format!("removing {}", path.display()));
    }
    if is_linked_worktree_of(path, &common) {
        fs::remove_dir_all(path).ctx(|| format!("removing {}", path.display()))?;
        Cmd::git(&main).args(["worktree", "prune"]).run()?;
        return Ok(());
    }
    if out.success() {
        // git reported success but something else recreated the folder.
        return Err(Error::PathOccupied {
            path: path.to_path_buf(),
        });
    }
    Err(cmd.failure(&out))
}

/// `git branch -D <branch>` (or `-d` when not forced). `NOT_FOUND` if absent,
/// `BRANCH_CHECKED_OUT` if checked out somewhere.
pub fn delete_branch(repo: &Path, branch: &str, force: bool) -> Result<()> {
    repo::validate_branch_name(repo, branch)?;
    if !repo::local_branch_exists(repo, branch)? {
        return Err(Error::not_found(format!("branch {branch}")));
    }
    ensure_branch_not_checked_out(repo, branch)?;
    Cmd::git(repo)
        .args(["branch", if force { "-D" } else { "-d" }, branch])
        .run()
        .map(|_| ())
}

/// Append `pattern` to the repository's shared `info/exclude` unless it is
/// already there (with or without a leading `/`). Returns whether it was added.
pub fn add_exclude(cwd: &Path, pattern: &str) -> Result<bool> {
    let path = repo::common_dir(cwd)?.join("info").join("exclude");
    let existing = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(Error::io(format!("reading {}", path.display()), e)),
    };
    let bare = pattern.trim_start_matches('/');
    let present = existing
        .lines()
        .map(str::trim)
        .any(|l| l.trim_start_matches('/') == bare);
    if present {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).ctx(|| format!("creating {}", dir.display()))?;
    }
    let mut line = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        line.push('\n');
    }
    line.push_str(pattern);
    line.push('\n');
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ctx(|| format!("opening {}", path.display()))?;
    f.write_all(line.as_bytes())
        .ctx(|| format!("writing {}", path.display()))?;
    Ok(true)
}

/// Exclude the `.multiplex/` scratch dir through the shared `info/exclude`
/// (never `.gitignore`). Idempotent.
pub fn exclude_scratch_dir(cwd: &Path) -> Result<bool> {
    add_exclude(cwd, &format!("{SCRATCH_DIR}/"))
}
