//! Pull requests: commit, push and `gh pr create` (protocols.md §2.5
//! `workspace.createPr`, errors `GH_MISSING` and `GH_FAILED`).

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cmd::Cmd;
use crate::error::{Error, Result, summarize};
use crate::repo;

/// Where to look for `gh` when it is not on PATH (a LaunchAgent's PATH is minimal).
pub const GH_FALLBACK_PATHS: &[&str] =
    &["/opt/homebrew/bin/gh", "/usr/local/bin/gh", "/usr/bin/gh"];

/// Default time limit for network operations (push, gh).
pub const NETWORK_TIMEOUT: Duration = Duration::from_secs(300);

/// How to run the GitHub CLI.
#[derive(Debug, Clone)]
pub struct GhConfig {
    /// Explicit path to `gh`; when `None` it is looked up on PATH, then in
    /// [`GH_FALLBACK_PATHS`].
    pub program: Option<PathBuf>,
    /// Extra environment (for example `GH_TOKEN`).
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
}

impl Default for GhConfig {
    fn default() -> Self {
        GhConfig {
            program: None,
            env: Vec::new(),
            timeout: NETWORK_TIMEOUT,
        }
    }
}

/// A PR to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRequest {
    pub title: String,
    pub body: String,
    /// The branch to merge into (the workspace's target branch).
    pub base: String,
    /// The workspace branch.
    pub head: String,
    pub draft: bool,
}

/// The PR that was opened, or that already existed for the branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrCreated {
    pub url: String,
    /// True when gh reported an existing PR for this branch instead.
    pub existing: bool,
}

/// Whether `path` is an executable regular file.
pub(crate) fn is_executable_file(path: &Path) -> bool {
    is_executable(path)
}

fn is_executable(path: &Path) -> bool {
    path.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Find the `gh` binary on the daemon's own PATH. `GH_MISSING` if there is
/// none. Prefer [`GhConfig::locate`], which searches the PATH the caller
/// gives gh (the user's login-shell PATH) first.
pub fn find_gh(explicit: Option<&Path>) -> Result<PathBuf> {
    find_gh_on(explicit, std::env::var_os("PATH").as_deref())
}

/// Find the `gh` binary: `explicit` if given (it must be executable), else
/// the first `gh` on `path_var`, else [`GH_FALLBACK_PATHS`].
pub fn find_gh_on(explicit: Option<&Path>, path_var: Option<&OsStr>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        return if is_executable(p) {
            Ok(p.to_path_buf())
        } else {
            Err(Error::GhMissing)
        };
    }
    std::env::split_paths(path_var.unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("gh"))
        .chain(GH_FALLBACK_PATHS.iter().map(PathBuf::from))
        .find(|p| is_executable(p))
        .ok_or(Error::GhMissing)
}

impl GhConfig {
    /// The `gh` this config runs: [`GhConfig::program`] if set, else the
    /// first `gh` on the `PATH` in [`GhConfig::env`] (the environment gh runs
    /// with), else on the daemon's own PATH, else [`GH_FALLBACK_PATHS`].
    /// A daemon started by launchd has a minimal PATH, so a `gh` installed
    /// outside the fallback locations is only found through the user's PATH.
    pub fn locate(&self) -> Result<PathBuf> {
        if self.program.is_some() {
            return find_gh_on(self.program.as_deref(), None);
        }
        let own = std::env::var_os("PATH").unwrap_or_default();
        let mut search: Vec<PathBuf> = Vec::new();
        if let Some((_, p)) = self.env.iter().rev().find(|(k, _)| k == "PATH") {
            search.extend(std::env::split_paths(OsStr::new(p)));
        }
        search.extend(std::env::split_paths(&own));
        let joined = std::env::join_paths(search.iter().filter(|d| {
            // join_paths refuses entries containing ':'; skip those.
            !d.as_os_str().as_encoded_bytes().contains(&b':')
        }))
        .unwrap_or_default();
        find_gh_on(None, Some(&joined))
    }
}

/// Stage everything (respecting .gitignore and info/exclude) and commit, if
/// the worktree is dirty. Returns the new commit, or `None` if it was clean.
/// Uses the user's identity and runs their hooks.
pub fn commit_all(cwd: &Path, message: &str) -> Result<Option<String>> {
    if !repo::is_dirty(cwd)? {
        return Ok(None);
    }
    Cmd::git(cwd).args(["add", "--all"]).run()?;
    // Everything left may be ignored-but-staged noise; nothing to commit then.
    if Cmd::git(cwd)
        .args(["diff", "--cached", "--quiet"])
        .succeeds()?
        && repo::head_commit(cwd)?.is_some()
    {
        return Ok(None);
    }
    Cmd::git(cwd)
        .args(["commit", "--quiet", "--file=-"])
        .stdin(message.as_bytes().to_vec())
        .run()?;
    repo::head_commit(cwd)
}

/// `git push --set-upstream origin <branch>`.
pub fn push_branch(cwd: &Path, branch: &str, timeout: Duration) -> Result<()> {
    repo::validate_branch_name(cwd, branch)?;
    Cmd::git(cwd)
        .args([
            "push",
            "--quiet",
            "--set-upstream",
            "origin",
            &format!("refs/heads/{branch}:refs/heads/{branch}"),
        ])
        .timeout(timeout)
        .run()
        .map(|_| ())
}

fn last_url(text: &str) -> Option<String> {
    text.split_whitespace()
        .rfind(|w| w.starts_with("https://") || w.starts_with("http://"))
        .map(|u| u.trim_end_matches(['.', ',', ')']).to_string())
}

/// `gh pr create --title --body --base --head [--draft]` in `cwd`.
/// Returns the PR URL; if a PR for the branch already exists, its URL.
pub fn create_pr(cwd: &Path, req: &PrRequest, gh: &GhConfig) -> Result<PrCreated> {
    let program = gh.locate()?;
    let mut cmd = Cmd::new(&program, cwd);
    cmd.args(["pr", "create"])
        .arg(format!("--title={}", req.title))
        .arg("--body-file=-")
        .arg(format!("--base={}", req.base))
        .arg(format!("--head={}", req.head));
    if req.draft {
        cmd.arg("--draft");
    }
    cmd.env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(req.body.as_bytes().to_vec())
        .timeout(gh.timeout);
    for (k, v) in &gh.env {
        cmd.env(k, v);
    }
    let out = match cmd.output() {
        Ok(out) => out,
        Err(Error::Timeout { .. }) => {
            return Err(Error::GhFailed {
                message: "gh pr create timed out".into(),
            });
        }
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::GhMissing);
        }
        Err(e) => {
            return Err(Error::GhFailed {
                message: e.to_string(),
            });
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.success() {
        return match last_url(&stdout) {
            Some(url) => Ok(PrCreated {
                url,
                existing: false,
            }),
            None => Err(Error::GhFailed {
                message: format!("gh printed no PR URL: {}", summarize(&stdout)),
            }),
        };
    }
    let all = format!("{stdout}\n{}", out.stderr);
    if all.contains("already exists")
        && let Some(url) = last_url(&all)
    {
        return Ok(PrCreated {
            url,
            existing: true,
        });
    }
    Err(Error::GhFailed {
        message: summarize(&all),
    })
}

/// The whole `workspace.createPr` flow: commit everything if dirty (with
/// `commit_message`, default the PR title), push the branch, open the PR.
/// `GH_MISSING` is checked before anything is committed or pushed.
pub fn publish_pr(
    cwd: &Path,
    req: &PrRequest,
    commit_message: Option<&str>,
    gh: &GhConfig,
) -> Result<PrCreated> {
    gh.locate()?;
    commit_all(cwd, commit_message.unwrap_or(&req.title))?;
    push_branch(cwd, &req.head, gh.timeout)?;
    create_pr(cwd, req, gh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_extraction() {
        assert_eq!(
            last_url("Creating pull request\nhttps://github.com/o/r/pull/12\n").as_deref(),
            Some("https://github.com/o/r/pull/12")
        );
        assert_eq!(
            last_url("a pull request for branch \"x\" into branch \"main\" already exists:\nhttps://github.com/o/r/pull/3")
                .as_deref(),
            Some("https://github.com/o/r/pull/3")
        );
        assert_eq!(last_url("no url here"), None);
    }

    #[test]
    fn explicit_missing_gh() {
        assert!(matches!(
            find_gh(Some(Path::new("/nonexistent/gh"))),
            Err(Error::GhMissing)
        ));
    }
}
