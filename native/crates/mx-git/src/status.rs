//! Branch work for the M2 git panel (protocols.md §2.5 M2): status with
//! ahead/behind, commit, push, sync (rebase or merge, aborted on conflicts)
//! and fetch. All non-interactive; network commands take the caller's
//! environment (credentials, SSH agent) on top of git's safe one.

use std::path::Path;
use std::time::Duration;

use mx_proto::ErrorReason;
use mx_proto::local::{
    CommitInfo, FileChange, GitOperation, GitStatus, SyncOutcome, SyncResult, SyncStrategy,
    Uncommitted, UncommittedFile,
};

use crate::checkpoint::busy_operation;
use crate::cmd::{Cmd, Output};
use crate::error::{Error, Result, summarize};
use crate::repo::{self, check_rev};

/// The scratch folder that never shows in status, commits or file lists.
pub const SCRATCH_DIR: &str = ".multiplex/";
/// At most this many uncommitted files are listed.
pub const MAX_STATUS_FILES: usize = 200;
/// At most this many branch commits are listed.
pub const MAX_COMMITS: usize = 50;

/// Extra environment for network commands (`PATH`, `SSH_AUTH_SOCK`, ...).
pub type Env<'a> = &'a [(String, String)];

fn with_env<'c>(cmd: &'c mut Cmd, env: Env<'_>) -> &'c mut Cmd {
    for (k, v) in env {
        // git's safety settings always win over the caller's.
        if k == "GIT_TERMINAL_PROMPT" || k.starts_with("GIT_DIR") || k == "GIT_INDEX_FILE" {
            continue;
        }
        cmd.env(k, v);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn is_scratch(path: &str) -> bool {
    path == ".multiplex" || path.starts_with(SCRATCH_DIR)
}

fn operation(cwd: &Path) -> Result<Option<GitOperation>> {
    Ok(busy_operation(cwd)?.map(|op| match op {
        "merge" => GitOperation::Merge,
        "rebase" => GitOperation::Rebase,
        "cherry-pick" => GitOperation::CherryPick,
        _ => GitOperation::Revert,
    }))
}

/// Whether the `origin` remote exists.
pub fn has_origin(cwd: &Path) -> Result<bool> {
    Ok(Cmd::git(cwd)
        .args(["remote"])
        .text()?
        .lines()
        .any(|l| l.trim() == "origin"))
}

/// What `aheadOfTarget`/`behindTarget` compare to: `origin/<target>` when
/// that remote-tracking branch exists, else `<target>`.
pub fn target_ref(cwd: &Path, target: &str) -> Result<String> {
    check_rev(target)?;
    if repo::ref_exists(cwd, &format!("refs/remotes/origin/{target}"))? {
        Ok(format!("origin/{target}"))
    } else {
        Ok(target.to_owned())
    }
}

/// `(left, right)` counts of `git rev-list --left-right --count a...b`.
fn left_right(cwd: &Path, a: &str, b: &str) -> Result<(u32, u32)> {
    check_rev(a)?;
    check_rev(b)?;
    let out = Cmd::git(cwd)
        .args(["rev-list", "--left-right", "--count", &format!("{a}...{b}")])
        .opt_text()?;
    let Some(out) = out else { return Ok((0, 0)) };
    let mut it = out
        .split_whitespace()
        .map(|n| n.parse::<u32>().unwrap_or(0));
    Ok((it.next().unwrap_or(0), it.next().unwrap_or(0)))
}

fn change(c: char) -> Option<FileChange> {
    Some(match c {
        'A' | 'C' => FileChange::Added,
        'M' | 'T' => FileChange::Modified,
        'D' => FileChange::Deleted,
        'R' => FileChange::Renamed,
        'U' => FileChange::Unmerged,
        _ => return None,
    })
}

/// Branch fields of `git status --porcelain=v2 --branch`.
#[derive(Debug, Default)]
struct BranchInfo {
    oid: String,
    head: Option<String>,
    upstream: Option<String>,
    ahead: u32,
    behind: u32,
}

/// Parses `git status --porcelain=v2 --branch -z` output.
fn parse_status(out: &[u8]) -> (BranchInfo, Uncommitted) {
    let mut b = BranchInfo::default();
    let mut u = Uncommitted::default();
    let records: Vec<&[u8]> = out.split(|c| *c == 0).collect();
    let mut i = 0;
    let push = |u: &mut Uncommitted, path: &str, status: FileChange, staged: bool| {
        if u.files.len() < MAX_STATUS_FILES {
            u.files.push(UncommittedFile {
                path: path.to_owned(),
                status,
                staged,
            });
        }
    };
    while i < records.len() {
        let rec = String::from_utf8_lossy(records[i]).into_owned();
        i += 1;
        if rec.is_empty() {
            continue;
        }
        if let Some(h) = rec.strip_prefix("# ") {
            let (k, v) = h.split_once(' ').unwrap_or((h, ""));
            match k {
                "branch.oid" if v != "(initial)" => b.oid = v.to_owned(),
                "branch.head" if v != "(detached)" => b.head = Some(v.to_owned()),
                "branch.upstream" => b.upstream = Some(v.to_owned()),
                "branch.ab" => {
                    for part in v.split_whitespace() {
                        if let Some(n) = part.strip_prefix('+') {
                            b.ahead = n.parse().unwrap_or(0);
                        } else if let Some(n) = part.strip_prefix('-') {
                            b.behind = n.parse().unwrap_or(0);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        let kind = rec.chars().next().unwrap_or(' ');
        match kind {
            '1' | '2' => {
                // 1 XY sub mH mI mW hH hI path
                // 2 XY sub mH mI mW hH hI Xscore path \0 origPath
                let fields = if kind == '1' { 8 } else { 9 };
                let mut parts = rec.splitn(fields + 1, ' ');
                let xy: Vec<char> = parts.nth(1).unwrap_or("..").chars().collect();
                let path = parts.nth(fields - 2).unwrap_or("").to_owned();
                if kind == '2' {
                    i += 1; // the original path
                }
                if is_scratch(&path) {
                    continue;
                }
                let (x, y) = (xy.first().copied(), xy.get(1).copied());
                if let Some(c) = x.and_then(change) {
                    u.staged += 1;
                    push(&mut u, &path, c, true);
                }
                if let Some(c) = y.and_then(change) {
                    u.unstaged += 1;
                    push(&mut u, &path, c, false);
                }
            }
            'u' => {
                // u XY sub m1 m2 m3 mW h1 h2 h3 path
                let path = rec.splitn(11, ' ').nth(10).unwrap_or("").to_owned();
                if is_scratch(&path) {
                    continue;
                }
                u.conflicted += 1;
                push(&mut u, &path, FileChange::Unmerged, false);
            }
            '?' => {
                let path = rec.get(2..).unwrap_or("").to_owned();
                if is_scratch(&path) {
                    continue;
                }
                u.untracked += 1;
                push(&mut u, &path, FileChange::Untracked, false);
            }
            _ => {}
        }
    }
    (b, u)
}

/// The workspace's git status against its target branch (protocols.md
/// `GitStatus`; `fetchedAt` is the caller's).
pub fn status(cwd: &Path, target: &str) -> Result<GitStatus> {
    let out = Cmd::git(cwd)
        .args([
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=normal",
            "--ignore-submodules=dirty",
        ])
        .run()?;
    let (b, uncommitted) = parse_status(&out);
    let target_ref = target_ref(cwd, target)?;
    let target_exists = repo::try_resolve_commit(cwd, &target_ref)?.is_some();
    let (behind_target, ahead_of_target) = if target_exists && !b.oid.is_empty() {
        left_right(cwd, &target_ref, "HEAD")?
    } else {
        (0, 0)
    };
    let commits = if target_exists && !b.oid.is_empty() {
        branch_commits(cwd, &target_ref, MAX_COMMITS)?
    } else {
        Vec::new()
    };
    Ok(GitStatus {
        branch: b.head,
        head: b.oid,
        // Only an upstream that still exists counts ("gone" otherwise).
        ahead: if b.upstream.is_some() { b.ahead } else { 0 },
        behind: if b.upstream.is_some() { b.behind } else { 0 },
        upstream: b.upstream,
        target: target.to_owned(),
        target_ref,
        ahead_of_target,
        behind_target,
        commits,
        uncommitted,
        operation: operation(cwd)?,
        has_remote: has_origin(cwd)?,
        fetched_at: None,
    })
}

/// `base..HEAD`, newest first.
pub fn branch_commits(cwd: &Path, base: &str, limit: usize) -> Result<Vec<CommitInfo>> {
    check_rev(base)?;
    let out = Cmd::git(cwd)
        .args([
            "log",
            "--no-color",
            &format!("--max-count={limit}"),
            "--format=%H%x1f%s%x1f%an%x1f%ct%x1e",
            &format!("{base}..HEAD"),
            "--",
        ])
        .run()?;
    let text = String::from_utf8_lossy(&out);
    Ok(text
        .split('\u{1e}')
        .filter_map(|rec| {
            let rec = rec.trim_start_matches('\n');
            let mut f = rec.split('\u{1f}');
            let sha = f.next()?.trim().to_owned();
            if sha.is_empty() {
                return None;
            }
            Some(CommitInfo {
                sha,
                subject: f.next().unwrap_or("").to_owned(),
                author: f.next().unwrap_or("").to_owned(),
                ts: f.next().unwrap_or("0").trim().parse::<i64>().unwrap_or(0) * 1000,
            })
        })
        .collect())
}

/// `git fetch --prune origin <target> [<branch>]` into the remote-tracking
/// refs. The branch is fetched only when origin has it (a branch that was
/// never pushed is not an error).
pub fn fetch_branches(
    cwd: &Path,
    target: &str,
    branch: Option<&str>,
    env: Env<'_>,
    timeout: Duration,
) -> Result<()> {
    check_rev(target)?;
    let spec = |b: &str| format!("+refs/heads/{b}:refs/remotes/origin/{b}");
    let mut cmd = Cmd::git(cwd);
    with_env(&mut cmd, env)
        .args(["fetch", "--quiet", "--prune", "--no-tags", "--", "origin"])
        .arg(spec(target))
        .timeout(timeout);
    let out = cmd.output()?;
    if !out.success() {
        return Err(network_error("fetch", &out));
    }
    if let Some(b) = branch.filter(|b| *b != target) {
        check_rev(b)?;
        let mut cmd = Cmd::git(cwd);
        with_env(&mut cmd, env)
            .args(["fetch", "--quiet", "--no-tags", "--", "origin"])
            .arg(spec(b))
            .timeout(timeout);
        let out = cmd.output()?;
        if !out.success() && !out.stderr.contains("couldn't find remote ref") {
            return Err(network_error("fetch", &out));
        }
    }
    Ok(())
}

/// Classifies a failed network command's output into a `data.kind`.
pub fn network_kind(stderr: &str) -> Option<&'static str> {
    let s = stderr.to_ascii_lowercase();
    if s.contains("[rejected]")
        || s.contains("non-fast-forward")
        || s.contains("fetch first")
        || s.contains("stale info")
        || s.contains("[remote rejected]")
    {
        Some("rejected")
    } else if s.contains("does not appear to be a git repository")
        || s.contains("no such remote")
        || s.contains("no configured push destination")
    {
        Some("noRemote")
    } else if s.contains("authentication failed")
        || s.contains("permission denied")
        || s.contains("could not read username")
        || s.contains("could not read password")
        || s.contains("terminal prompts disabled")
        || s.contains("access denied")
        || s.contains("denied to")
        || s.contains("403")
        || s.contains("401")
        || s.contains("host key verification failed")
    {
        Some("auth")
    } else if s.contains("could not resolve host")
        || s.contains("unable to access")
        || s.contains("connection refused")
        || s.contains("connection timed out")
        || s.contains("operation timed out")
        || s.contains("network is unreachable")
        || s.contains("could not connect")
        || s.contains("connection reset")
        || s.contains("ssh: connect to host")
    {
        Some("network")
    } else {
        None
    }
}

fn network_error(what: &str, out: &Output) -> Error {
    let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
    let kind = network_kind(&all);
    let message = match kind {
        Some("rejected") => {
            format!("the {what} was rejected: the remote branch has commits you don't have")
        }
        Some("auth") => format!("git {what} could not authenticate with origin"),
        Some("network") => format!("git {what} could not reach origin"),
        Some("noRemote") => "this repository has no \"origin\" remote".to_owned(),
        _ => format!("git {what} failed: {}", summarize(&out.stderr)),
    };
    Error::op(ErrorReason::GitFailed, kind, message, Some(all))
}

/// What a commit made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed {
    pub commit: String,
    pub summary: String,
    pub stats: mx_proto::DiffStats,
}

fn hook_exists(cwd: &Path) -> Result<bool> {
    for name in ["pre-commit", "commit-msg", "prepare-commit-msg"] {
        let p = Cmd::git(cwd)
            .args(["rev-parse", "--path-format=absolute", "--git-path"])
            .arg(format!("hooks/{name}"))
            .text()?;
        if crate::pr::is_executable_file(Path::new(&p)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Stages everything (minus `.multiplex/`) and commits with `message`
/// (`--amend` amends HEAD; refused once HEAD is on the upstream). Runs the
/// user's hooks: a failing one is `GIT_FAILED` / `hook` with its output.
pub fn commit(cwd: &Path, message: &str, amend: bool) -> Result<Committed> {
    if let Some(op) = busy_operation(cwd)? {
        return Err(Error::GitBusy { operation: op });
    }
    if crate::checkpoint::has_unmerged(cwd)? {
        return Err(Error::Unmerged);
    }
    let head = repo::head_commit(cwd)?;
    if amend {
        let Some(head) = head.as_deref() else {
            return Err(Error::InvalidState("there is no commit to amend".into()));
        };
        let upstream = Cmd::git(cwd)
            .args(["rev-parse", "--verify", "--quiet", "@{upstream}"])
            .opt_text()?;
        if let Some(u) = upstream.filter(|u| !u.is_empty())
            && repo::is_ancestor(cwd, head, &u)?
        {
            return Err(Error::InvalidState(
                "the last commit is already pushed; amending it would rewrite shared history"
                    .into(),
            ));
        }
    }
    // `.multiplex/` is in info/exclude; unstage it anyway in case something
    // force-added scratch files.
    Cmd::git(cwd).args(["add", "--all"]).run()?;
    if head.is_some() {
        Cmd::git(cwd)
            .args(["reset", "--quiet", "--", ":(top).multiplex"])
            .run()?;
    }
    let nothing_staged = Cmd::git(cwd)
        .args(["diff", "--cached", "--quiet"])
        .succeeds()?
        && head.is_some();
    if nothing_staged && !amend {
        return Err(Error::InvalidState("there is nothing to commit".into()));
    }
    let mut cmd = Cmd::git(cwd);
    cmd.args(["commit", "--quiet", "--file=-"]);
    if amend {
        cmd.arg("--amend");
    }
    let out = cmd.stdin(message.as_bytes().to_vec()).output()?;
    if !out.success() {
        let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
        if hook_exists(cwd)? {
            return Err(Error::op(
                ErrorReason::GitFailed,
                Some("hook"),
                "a commit hook failed; nothing was committed",
                Some(all),
            ));
        }
        return Err(Error::op(
            ErrorReason::GitFailed,
            None,
            format!("git commit failed: {}", summarize(&out.stderr)),
            Some(all),
        ));
    }
    let commit = repo::head_commit(cwd)?.ok_or(Error::NoCommits)?;
    let summary = Cmd::git(cwd)
        .args(["log", "-1", "--format=%s", &commit])
        .text()?;
    let parent = repo::try_resolve_commit(cwd, &format!("{commit}^"))?;
    let from = match parent {
        Some(p) => p,
        None => crate::diff::empty_tree(cwd)?,
    };
    let stats = crate::diff::diff_stats(cwd, &from, &commit)?;
    Ok(Committed {
        commit,
        summary,
        stats,
    })
}

/// What a push sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pushed {
    /// `origin/<branch>`.
    pub upstream: String,
    /// Commits the remote did not have.
    pub pushed: u32,
}

/// `git push -u origin HEAD:refs/heads/<branch>`; with `force_with_lease`,
/// `--force-with-lease=refs/heads/<branch>:<last fetched sha>` (never a
/// bare `--force`). Errors are `GIT_FAILED` with `kind` `rejected`, `auth`,
/// `network` or `noRemote`.
pub fn push(
    cwd: &Path,
    branch: &str,
    force_with_lease: bool,
    env: Env<'_>,
    timeout: Duration,
) -> Result<Pushed> {
    repo::validate_branch_name(cwd, branch)?;
    if !has_origin(cwd)? {
        return Err(Error::op(
            ErrorReason::GitFailed,
            Some("noRemote"),
            "this repository has no \"origin\" remote",
            None,
        ));
    }
    let tracking = format!("refs/remotes/origin/{branch}");
    let remote_sha = repo::try_resolve_commit(cwd, &tracking)?;
    let pushed = match &remote_sha {
        Some(_) => Cmd::git(cwd)
            .args(["rev-list", "--count", &format!("{tracking}..HEAD")])
            .text()?,
        None => Cmd::git(cwd)
            .args(["rev-list", "--count", "HEAD", "--not", "--remotes=origin"])
            .text()?,
    }
    .trim()
    .parse::<u32>()
    .unwrap_or(0);
    let mut cmd = Cmd::git(cwd);
    with_env(&mut cmd, env).args(["push", "--porcelain", "--set-upstream"]);
    if force_with_lease {
        cmd.arg(format!(
            "--force-with-lease=refs/heads/{branch}:{}",
            remote_sha.as_deref().unwrap_or("")
        ));
    }
    cmd.args(["--", "origin", &format!("HEAD:refs/heads/{branch}")])
        .timeout(timeout);
    let out = match cmd.output() {
        Ok(o) => o,
        Err(Error::Timeout { .. }) => {
            return Err(Error::op(
                ErrorReason::GitFailed,
                Some("network"),
                "git push timed out",
                None,
            ));
        }
        Err(e) => return Err(e),
    };
    // --porcelain reports a rejection on stdout with a non-zero exit.
    if !out.success() {
        return Err(network_error("push", &out));
    }
    // `push -u HEAD:refs/heads/x` sets the upstream only when the local
    // branch is named x; make sure it is set either way.
    let _ = Cmd::git(cwd)
        .args(["branch", "--set-upstream-to", &format!("origin/{branch}")])
        .output();
    Ok(Pushed {
        upstream: format!("origin/{branch}"),
        pushed,
    })
}

/// The repo's preferred sync strategy: `pull.rebase` true → rebase.
pub fn default_strategy(cwd: &Path) -> Result<SyncStrategy> {
    let v = Cmd::git(cwd)
        .args(["config", "--get", "pull.rebase"])
        .opt_text()?
        .unwrap_or_default();
    Ok(match v.trim() {
        "true" | "merges" | "interactive" | "i" | "m" => SyncStrategy::Rebase,
        _ => SyncStrategy::Merge,
    })
}

fn conflicted_files(cwd: &Path) -> Result<Vec<String>> {
    let out = Cmd::git(cwd)
        .args(["diff", "--name-only", "--diff-filter=U", "-z"])
        .run()?;
    let mut files = crate::cmd::split_nul(&out);
    files.sort();
    files.dedup();
    Ok(files)
}

/// Brings `onto` (a revision, e.g. `origin/main`) into the branch with
/// `strategy`, auto-stashing uncommitted work. On conflicts the operation is
/// aborted so the branch and files are exactly as before, and the result
/// lists the conflicted files.
pub fn sync(cwd: &Path, onto: &str, strategy: SyncStrategy) -> Result<SyncResult> {
    check_rev(onto)?;
    if let Some(op) = busy_operation(cwd)? {
        return Err(Error::GitBusy { operation: op });
    }
    if crate::checkpoint::has_unmerged(cwd)? {
        return Err(Error::Unmerged);
    }
    let onto_commit = repo::resolve_commit(cwd, onto)?;
    let head = repo::head_commit(cwd)?.ok_or(Error::NoCommits)?;
    if repo::is_ancestor(cwd, &onto_commit, &head)? {
        return Ok(SyncResult {
            outcome: SyncOutcome::UpToDate,
            strategy,
            head,
            conflicted_files: None,
        });
    }
    let mut cmd = Cmd::git(cwd);
    match strategy {
        SyncStrategy::Rebase => cmd.args([
            "-c",
            "rebase.updateRefs=false",
            "rebase",
            "--autostash",
            &onto_commit,
        ]),
        SyncStrategy::Merge => cmd.args([
            "merge",
            "--autostash",
            "--no-edit",
            "--no-ff",
            "-m",
            &format!("Merge {onto}"),
            &onto_commit,
        ]),
    };
    let out = cmd.output()?;
    if out.success() && busy_operation(cwd)?.is_none() {
        return Ok(SyncResult {
            outcome: SyncOutcome::Updated,
            strategy,
            head: repo::head_commit(cwd)?.unwrap_or_default(),
            conflicted_files: None,
        });
    }
    // Stopped: collect the conflicts, then put everything back.
    let files = conflicted_files(cwd).unwrap_or_default();
    let abort = match strategy {
        SyncStrategy::Rebase => ["rebase", "--abort"],
        SyncStrategy::Merge => ["merge", "--abort"],
    };
    if busy_operation(cwd)?.is_some() {
        Cmd::git(cwd).args(abort).run()?;
    }
    let all = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), out.stderr);
    if files.is_empty() {
        return Err(Error::op(
            ErrorReason::GitFailed,
            None,
            format!("git {} failed: {}", abort[0], summarize(&out.stderr)),
            Some(all),
        ));
    }
    Ok(SyncResult {
        outcome: SyncOutcome::Conflicts,
        strategy,
        head: repo::head_commit(cwd)?.unwrap_or(head),
        conflicted_files: Some(files),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn porcelain_v2_parsing() {
        let raw = b"# branch.oid 0123\0# branch.head feat\0# branch.upstream origin/feat\0# branch.ab +2 -1\0\
1 M. N... 100644 100644 100644 aaa bbb staged.txt\0\
1 .M N... 100644 100644 100644 aaa bbb unstaged.txt\0\
1 MM N... 100644 100644 100644 aaa bbb both.txt\0\
2 R. N... 100644 100644 100644 aaa bbb R100 new name.txt\0old name.txt\0\
u UU N... 100644 100644 100644 100644 a b c conflict.txt\0\
? new file.txt\0\
? .multiplex/todos.md\0";
        let (b, u) = parse_status(raw);
        assert_eq!(b.oid, "0123");
        assert_eq!(b.head.as_deref(), Some("feat"));
        assert_eq!(b.upstream.as_deref(), Some("origin/feat"));
        assert_eq!((b.ahead, b.behind), (2, 1));
        assert_eq!(
            (u.staged, u.unstaged, u.untracked, u.conflicted),
            (3, 2, 1, 1)
        );
        let rows: Vec<(String, FileChange, bool)> = u
            .files
            .iter()
            .map(|f| (f.path.clone(), f.status, f.staged))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("staged.txt".into(), FileChange::Modified, true),
                ("unstaged.txt".into(), FileChange::Modified, false),
                ("both.txt".into(), FileChange::Modified, true),
                ("both.txt".into(), FileChange::Modified, false),
                ("new name.txt".into(), FileChange::Renamed, true),
                ("conflict.txt".into(), FileChange::Unmerged, false),
                ("new file.txt".into(), FileChange::Untracked, false),
            ]
        );
        let (b, _) = parse_status(b"# branch.oid (initial)\0# branch.head (detached)\0");
        assert_eq!(b.oid, "");
        assert_eq!(b.head, None);
    }

    #[test]
    fn network_kinds() {
        assert_eq!(
            network_kind(" ! [rejected]        HEAD -> x (non-fast-forward)"),
            Some("rejected")
        );
        assert_eq!(
            network_kind("fatal: Authentication failed for 'https://x'"),
            Some("auth")
        );
        assert_eq!(
            network_kind(
                "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
            ),
            Some("auth")
        );
        assert_eq!(
            network_kind("ssh: Could not resolve hostname x: nodename nor servname provided"),
            Some("network")
        );
        assert_eq!(
            network_kind("fatal: unable to access 'https://x/': Could not resolve host: x"),
            Some("network")
        );
        assert_eq!(
            network_kind("fatal: '/nope' does not appear to be a git repository"),
            Some("noRemote")
        );
        assert_eq!(network_kind("something else"), None);
    }
}

// ---------------------------------------------------------------------------
// M3 git: merge check and discarding files (protocols.md §5.4.4)

/// What [`merge_check`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeCheck {
    Clean,
    /// The files that would conflict.
    Conflicts(Vec<String>),
    /// git could not tell (too old for `merge-tree --write-tree`, unrelated
    /// histories, no commits).
    Unknown(String),
}

/// Whether merging `onto` into HEAD would conflict, without touching the
/// worktree or index (`git merge-tree --write-tree`, git ≥ 2.38).
pub fn merge_check(cwd: &Path, onto: &str) -> Result<MergeCheck> {
    check_rev(onto)?;
    if repo::head_commit(cwd)?.is_none() {
        return Ok(MergeCheck::Unknown("the branch has no commits".into()));
    }
    let out = Cmd::git(cwd)
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            "HEAD",
            onto,
        ])
        .output()?;
    Ok(parse_merge_tree(
        out.status.code(),
        &out.stdout,
        &out.stderr,
    ))
}

/// Interprets `git merge-tree --write-tree --name-only --no-messages -z`.
/// Exit 0 = clean; 1 = conflicts (the tree id, then NUL-separated paths);
/// anything else = unknown.
pub fn parse_merge_tree(code: Option<i32>, stdout: &[u8], stderr: &str) -> MergeCheck {
    match code {
        Some(0) => MergeCheck::Clean,
        Some(1) => {
            let mut files: Vec<String> = crate::cmd::split_nul(stdout)
                .into_iter()
                .skip(1)
                .filter(|f| !f.is_empty())
                .collect();
            files.dedup();
            MergeCheck::Conflicts(files)
        }
        _ => MergeCheck::Unknown(summarize(stderr)),
    }
}

/// A worktree-relative path the caller may touch: no absolute paths, no
/// `..`, not the `.git` entry, not empty.
pub fn safe_relative(path: &str) -> bool {
    let p = Path::new(path);
    !path.is_empty()
        && !p.is_absolute()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        && p.components()
            .next()
            .is_some_and(|c| c.as_os_str() != ".git")
}

/// Which of `paths` have uncommitted changes (staged, unstaged or
/// untracked); a directory counts when anything under it changed. Discard
/// skips the others, so a path whose changes are already committed is
/// never reported as reverted.
pub fn changed_paths(cwd: &Path, paths: &[String]) -> Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut cmd = Cmd::git(cwd);
    cmd.args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
        "--",
    ]);
    for p in paths {
        cmd.arg(format!(":(literal){p}"));
    }
    let out = cmd.run()?;
    let entries: Vec<String> = crate::cmd::split_nul(&out)
        .into_iter()
        .filter(|e| e.len() > 3)
        .map(|e| e[3..].trim_end_matches('/').to_owned())
        .collect();
    Ok(paths
        .iter()
        .filter(|p| {
            entries
                .iter()
                .any(|e| e == *p || e.starts_with(&format!("{p}/")))
        })
        .cloned()
        .collect())
}

/// Discards the changes to `paths`: files HEAD has go back to HEAD (index
/// and worktree); other files (added or untracked) are deleted. The caller
/// saves a checkpoint first. Returns the paths changed.
pub fn discard_paths(cwd: &Path, paths: &[String]) -> Result<Vec<String>> {
    for p in paths {
        if !safe_relative(p) {
            return Err(Error::InvalidName {
                kind: "path",
                name: p.clone(),
            });
        }
    }
    let has_head = repo::head_commit(cwd)?.is_some();
    let mut in_head = Vec::new();
    let mut not_in_head = Vec::new();
    for p in paths {
        let tracked = has_head
            && Cmd::git(cwd)
                .args(["cat-file", "-e", &format!("HEAD:{p}")])
                .succeeds()?;
        if tracked {
            in_head.push(p.clone());
        } else {
            not_in_head.push(p.clone());
        }
    }
    if !in_head.is_empty() {
        let mut cmd = Cmd::git(cwd);
        cmd.args(["checkout", "HEAD", "--"]);
        for p in &in_head {
            cmd.arg(format!(":(literal){p}"));
        }
        cmd.run()?;
    }
    for p in &not_in_head {
        // Drop it from the index (when staged), then from disk.
        Cmd::git(cwd)
            .args([
                "rm",
                "--cached",
                "--quiet",
                "--force",
                "--ignore-unmatch",
                "-r",
                "--",
            ])
            .arg(format!(":(literal){p}"))
            .run()?;
        let full = cwd.join(p);
        match std::fs::symlink_metadata(&full) {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(&full)
                .map_err(|e| Error::io(format!("removing {}", full.display()), e))?,
            Ok(_) => std::fs::remove_file(&full)
                .map_err(|e| Error::io(format!("removing {}", full.display()), e))?,
            Err(_) => {}
        }
    }
    Ok(in_head.into_iter().chain(not_in_head).collect())
}

#[cfg(test)]
mod m3_tests {
    use super::*;

    #[test]
    fn merge_tree_output() {
        assert_eq!(parse_merge_tree(Some(0), b"abc\0", ""), MergeCheck::Clean);
        assert_eq!(
            parse_merge_tree(Some(1), b"abc\0a.txt\0dir/b.txt\0\0", ""),
            MergeCheck::Conflicts(vec!["a.txt".into(), "dir/b.txt".into()])
        );
        assert!(matches!(
            parse_merge_tree(Some(128), b"", "fatal: unknown option"),
            MergeCheck::Unknown(_)
        ));
    }

    #[test]
    fn relative_paths() {
        assert!(safe_relative("a/b.txt"));
        assert!(!safe_relative("../x"));
        assert!(!safe_relative("/etc/passwd"));
        assert!(!safe_relative(".git/config"));
        assert!(!safe_relative(""));
    }
}
