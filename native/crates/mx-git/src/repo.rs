//! Repository inspection: toplevel, commits, branches, remotes, revisions.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cmd::{Cmd, lines, split_nul};
use crate::error::{Error, IoContext, Result};

/// What `repo.add` needs to know about a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    /// Realpath of the main checkout.
    pub path: PathBuf,
    /// The main checkout's folder name.
    pub name: String,
    pub default_branch: String,
    /// `remote.origin.url`, if there is one.
    pub remote_url: Option<String>,
    /// `owner/name` from the origin URL, or the lowercased name (protocols.md §2.3 ports).
    pub repo_key: String,
}

/// Local and remote branches (`repo.branches`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Branches {
    /// Short names: `main`, `feature/x`.
    pub local: Vec<String>,
    /// `<remote>/<branch>`: `origin/main`. Symbolic refs (`origin/HEAD`) are left out.
    pub remote: Vec<String>,
    pub default: String,
}

/// Where a branch name is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BranchPresence {
    pub local: bool,
    /// On any remote.
    pub remote: bool,
}

impl BranchPresence {
    pub fn any(self) -> bool {
        self.local || self.remote
    }
}

/// Reject revisions that git would read as options.
pub(crate) fn check_rev(rev: &str) -> Result<()> {
    if rev.is_empty() || rev.starts_with('-') || rev.contains('\0') {
        return Err(Error::InvalidName {
            kind: "revision",
            name: rev.to_string(),
        });
    }
    Ok(())
}

/// The realpath of the working tree containing `path` (`rev-parse --show-toplevel`).
/// `NOT_A_GIT_REPO` if it is not in one, or is a bare repository.
pub fn toplevel(path: &Path) -> Result<PathBuf> {
    let not_repo = || Error::NotAGitRepo {
        path: path.to_path_buf(),
    };
    if !path.is_dir() {
        return Err(not_repo());
    }
    let out = Cmd::git(path)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    let top = out.text();
    if !out.success() || top.is_empty() {
        return Err(not_repo());
    }
    std::fs::canonicalize(&top).ctx(|| format!("resolving {top}"))
}

/// Realpath of `path` (which must exist).
pub fn realpath(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path).ctx(|| format!("resolving {}", path.display()))
}

/// The main checkout of the repository containing `path`, even when `path`
/// is inside a linked worktree.
pub fn main_checkout(path: &Path) -> Result<PathBuf> {
    let top = toplevel(path)?;
    let out = Cmd::git(&top)
        .args(["worktree", "list", "--porcelain", "-z"])
        .run()?;
    let first = split_nul(&out)
        .into_iter()
        .find_map(|rec| rec.strip_prefix("worktree ").map(PathBuf::from))
        .ok_or_else(|| Error::Unexpected("empty `git worktree list`".into()))?;
    realpath(&first)
}

/// Absolute path of a file in the git dir (`rev-parse --git-path`). Per-worktree
/// names (`index`, `MERGE_HEAD`) resolve in the worktree's own git dir, shared
/// ones (`info/exclude`, `refs`) in the common dir.
pub fn git_path(cwd: &Path, name: &str) -> Result<PathBuf> {
    let p = Cmd::git(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-path", name])
        .text()?;
    Ok(PathBuf::from(p))
}

/// The worktree's own git dir (`.git` or `.git/worktrees/<name>`).
pub fn git_dir(cwd: &Path) -> Result<PathBuf> {
    let p = Cmd::git(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-dir"])
        .text()?;
    Ok(PathBuf::from(p))
}

/// The repository's common dir (shared by all worktrees).
pub fn common_dir(cwd: &Path) -> Result<PathBuf> {
    let p = Cmd::git(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .text()?;
    Ok(PathBuf::from(p))
}

/// Whether HEAD points at a commit.
pub fn has_commits(repo: &Path) -> Result<bool> {
    Ok(head_commit(repo)?.is_some())
}

/// The commit HEAD points at, or `None` on an unborn branch.
pub fn head_commit(repo: &Path) -> Result<Option<String>> {
    try_resolve_commit(repo, "HEAD")
}

/// The full ref HEAD points to (for example `refs/heads/main`, which may be
/// unborn), or `None` when HEAD is detached.
pub fn head_ref(repo: &Path) -> Result<Option<String>> {
    let out = Cmd::git(repo)
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .opt_text()?;
    Ok(out.filter(|b| !b.is_empty()))
}

/// The checked-out branch's short name, or `None` when detached.
pub fn current_branch(repo: &Path) -> Result<Option<String>> {
    let out = Cmd::git(repo)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .opt_text()?;
    Ok(out.filter(|b| !b.is_empty()))
}

/// origin's default branch if known (`refs/remotes/origin/HEAD`), else the
/// current branch, else `main`.
pub fn default_branch(repo: &Path) -> Result<String> {
    let remote_head = Cmd::git(repo)
        .args([
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ])
        .opt_text()?;
    if let Some(b) = remote_head
        .as_deref()
        .and_then(|h| h.strip_prefix("origin/"))
        .filter(|b| !b.is_empty())
    {
        return Ok(b.to_string());
    }
    Ok(current_branch(repo)?.unwrap_or_else(|| "main".to_string()))
}

/// `remote.origin.url`, if set.
pub fn origin_url(repo: &Path) -> Result<Option<String>> {
    let url = Cmd::git(repo)
        .args(["config", "--get", "remote.origin.url"])
        .opt_text()?;
    Ok(url.filter(|u| !u.is_empty()))
}

/// The folder name of a checkout.
pub fn repo_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_string())
}

/// The `repoKey` used for ports: lowercased `owner/name` from the origin URL,
/// else the lowercased repo name.
pub fn repo_key(repo: &Path) -> Result<String> {
    let main = main_checkout(repo)?;
    Ok(mx_proto::repo_key(
        origin_url(&main)?.as_deref(),
        &repo_name(&main),
    ))
}

/// Everything `repo.add` needs. Fails with `NOT_A_GIT_REPO` or `NO_COMMITS`.
pub fn inspect(path: &Path) -> Result<RepoInfo> {
    let main = main_checkout(path)?;
    if !has_commits(&main)? {
        return Err(Error::NoCommits);
    }
    let name = repo_name(&main);
    let remote_url = origin_url(&main)?;
    let repo_key = mx_proto::repo_key(remote_url.as_deref(), &name);
    Ok(RepoInfo {
        default_branch: default_branch(&main)?,
        path: main,
        name,
        remote_url,
        repo_key,
    })
}

/// Local branch short names, sorted.
pub fn local_branches(repo: &Path) -> Result<Vec<String>> {
    let out = Cmd::git(repo)
        .args(["for-each-ref", "--format=%(refname)", "refs/heads"])
        .text()?;
    Ok(lines(&out)
        .into_iter()
        .filter_map(|r| r.strip_prefix("refs/heads/").map(str::to_string))
        .collect())
}

/// Remote-tracking branches as `<remote>/<branch>`, sorted, without symbolic refs.
pub fn remote_branches(repo: &Path) -> Result<Vec<String>> {
    let out = Cmd::git(repo)
        .args([
            "for-each-ref",
            "--format=%(symref)%09%(refname)",
            "refs/remotes",
        ])
        .text()?;
    Ok(lines(&out)
        .into_iter()
        .filter_map(|l| {
            let (symref, name) = l.split_once('\t')?;
            if !symref.is_empty() {
                return None;
            }
            name.strip_prefix("refs/remotes/").map(str::to_string)
        })
        .collect())
}

/// `repo.branches`.
pub fn branches(repo: &Path) -> Result<Branches> {
    Ok(Branches {
        local: local_branches(repo)?,
        remote: remote_branches(repo)?,
        default: default_branch(repo)?,
    })
}

/// Whether the full ref (`refs/heads/x`, `refs/remotes/origin/x`) exists.
pub fn ref_exists(repo: &Path, full_ref: &str) -> Result<bool> {
    Cmd::git(repo)
        .args(["show-ref", "--verify", "--quiet", full_ref])
        .succeeds()
}

/// Whether `refs/heads/<branch>` exists.
pub fn local_branch_exists(repo: &Path, branch: &str) -> Result<bool> {
    ref_exists(repo, &format!("refs/heads/{branch}"))
}

/// Whether `refs/remotes/<remote>/<branch>` exists.
pub fn remote_branch_exists(repo: &Path, remote: &str, branch: &str) -> Result<bool> {
    ref_exists(repo, &format!("refs/remotes/{remote}/{branch}"))
}

/// Whether a branch name is taken locally or on any remote.
pub fn branch_exists(repo: &Path, branch: &str) -> Result<BranchPresence> {
    let local = local_branch_exists(repo, branch)?;
    let remotes = lines(&Cmd::git(repo).arg("remote").text()?);
    let mut remote = false;
    for r in remotes {
        if remote_branch_exists(repo, &r, branch)? {
            remote = true;
            break;
        }
    }
    Ok(BranchPresence { local, remote })
}

/// Validate a new branch name (`git check-ref-format --branch`).
pub fn validate_branch_name(repo: &Path, branch: &str) -> Result<()> {
    let ok = !branch.starts_with('-')
        && Cmd::git(repo)
            .args(["check-ref-format", "--branch", branch])
            .succeeds()?
        && branch != "HEAD";
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidName {
            kind: "branch",
            name: branch.to_string(),
        })
    }
}

/// The full commit id a revision names. `NOT_FOUND` if it names none.
pub fn resolve_commit(repo: &Path, rev: &str) -> Result<String> {
    try_resolve_commit(repo, rev)?.ok_or_else(|| Error::not_found(format!("revision {rev}")))
}

/// Like [`resolve_commit`], but `None` instead of an error.
pub fn try_resolve_commit(repo: &Path, rev: &str) -> Result<Option<String>> {
    check_rev(rev)?;
    let out = Cmd::git(repo)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ])
        .opt_text()?;
    Ok(out.filter(|s| !s.is_empty()))
}

/// The best common ancestor of two revisions, or `None` (unrelated histories).
pub fn merge_base(repo: &Path, a: &str, b: &str) -> Result<Option<String>> {
    check_rev(a)?;
    check_rev(b)?;
    let out = Cmd::git(repo).args(["merge-base", a, b]).output()?;
    match out.status.code() {
        Some(0) => Ok(Some(out.text()).filter(|s| !s.is_empty())),
        Some(1) => Ok(None),
        _ => Err(Cmd::git(repo).args(["merge-base", a, b]).failure(&out)),
    }
}

/// Whether `ancestor` is reachable from `descendant`.
pub fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    check_rev(ancestor)?;
    check_rev(descendant)?;
    Cmd::git(repo)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .succeeds()
}

/// The revision to diff a workspace against for a target branch name.
///
/// Uses the local branch or `origin/<branch>`, whichever is further ahead:
/// the local one when it contains origin's, otherwise origin's. Falls back to
/// the name itself (a tag or commit) when neither branch exists.
pub fn target_rev(repo: &Path, branch: &str) -> Result<String> {
    target_rev_on(repo, "origin", branch)
}

/// [`target_rev`] against a named remote (M3 `Repo.remote`).
pub fn target_rev_on(repo: &Path, remote: &str, branch: &str) -> Result<String> {
    check_rev(branch)?;
    let local = format!("refs/heads/{branch}");
    let remote = format!("refs/remotes/{remote}/{branch}");
    match (ref_exists(repo, &local)?, ref_exists(repo, &remote)?) {
        (true, true) => Ok(if is_ancestor(repo, &remote, &local)? {
            local
        } else {
            remote
        }),
        (true, false) => Ok(local),
        (false, true) => Ok(remote),
        (false, false) => Ok(branch.to_string()),
    }
}

/// The names of the repository's remotes.
pub fn remote_names(repo: &Path) -> Result<Vec<String>> {
    Ok(lines(&Cmd::git(repo).arg("remote").text()?))
}

/// `(name, fetch URL, push URL)` of every remote.
pub fn remotes(repo: &Path) -> Result<Vec<(String, String, String)>> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    for line in lines(&Cmd::git(repo).args(["remote", "-v"]).text()?) {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(url), Some(kind)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let entry = match out.iter_mut().find(|e| e.0 == name) {
            Some(e) => e,
            None => {
                out.push((name.to_owned(), String::new(), String::new()));
                out.last_mut().expect("just pushed")
            }
        };
        if kind.contains("fetch") {
            entry.1 = url.to_owned();
        } else {
            entry.2 = url.to_owned();
        }
    }
    Ok(out)
}

/// The upstream of a local branch (`<remote>/<branch>`), if it has one.
pub fn upstream_of(repo: &Path, branch: &str) -> Result<Option<String>> {
    check_rev(branch)?;
    Cmd::git(repo)
        .args([
            "for-each-ref",
            "--format=%(upstream:short)",
            &format!("refs/heads/{branch}"),
        ])
        .opt_text()
        .map(|o| o.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()))
}

/// Whether the worktree has uncommitted changes, including untracked files
/// that are not ignored.
pub fn is_dirty(cwd: &Path) -> Result<bool> {
    let out = Cmd::git(cwd)
        .args(["status", "--porcelain", "-z", "--untracked-files=normal"])
        .run()?;
    Ok(!out.is_empty())
}

/// `git fetch <remote> [refspecs...]`, non-interactive, with a time limit.
///
/// The remote and every refspec are checked for option injection (a leading
/// `-` or a NUL is refused), and `--` separates them from the options, so a
/// value like `--upload-pack=<cmd>` can never reach git as an option.
pub fn fetch(repo: &Path, remote: &str, refspecs: &[&str], timeout: Duration) -> Result<()> {
    check_rev(remote)?;
    for spec in refspecs {
        check_rev(spec)?;
    }
    let mut cmd = Cmd::git(repo);
    cmd.args(["fetch", "--quiet", "--no-tags", "--", remote])
        .args(refspecs)
        .timeout(timeout);
    cmd.run().map(|_| ())
}
