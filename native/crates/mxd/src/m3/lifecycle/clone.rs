//! `repo.clone` and `repo.quickStart` jobs (features `clone`, `quickStart`;
//! protocols §5.4.1).
//!
//! Clones are non-interactive (`GIT_TERMINAL_PROMPT=0`, ssh `BatchMode`),
//! capped at 30 minutes, and go into a temporary sibling folder that is
//! renamed into place, so a failed clone never leaves a half folder. An
//! existing folder is adopted only when its origin is the same repository.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use mx_proto::ErrorReason;
use mx_proto::m3::lifecycle::{
    CloneJobResult, QuickStartJobResult, QuickStartTemplate, RepoCloneParams, RepoQuickStartParams,
};
use mx_proto::m3::shared::Job;
use tokio::io::AsyncReadExt;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::m3::jobs::{self, JobCtx};

/// A clone may take this long.
pub const CLONE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// `create-next-app` may take this long.
const TEMPLATE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

fn clone_error(kind: &str, message: impl Into<String>) -> ApiError {
    ApiError::kinded(ErrorReason::GitFailed, kind, message)
}

/// Normalises what the user typed into a clone URL. `owner/repo` means
/// GitHub. `None` = not a URL git can clone.
pub fn normalize_url(input: &str) -> Option<String> {
    let s = input.trim().trim_end_matches('/');
    if s.is_empty() || s.contains(char::is_whitespace) {
        return None;
    }
    if s.starts_with("https://")
        || s.starts_with("http://")
        || s.starts_with("ssh://")
        || s.starts_with("git://")
        || s.starts_with("file://")
    {
        return url::Url::parse(s).ok().map(|_| s.to_owned());
    }
    if let Some(rest) = s.strip_prefix("git@") {
        return rest.contains(':').then(|| s.to_owned());
    }
    if s.starts_with('/') {
        return Some(s.to_owned());
    }
    // owner/repo shorthand.
    let parts: Vec<&str> = s.split('/').collect();
    if parts.len() == 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        })
    {
        return Some(format!("https://github.com/{s}.git"));
    }
    None
}

/// The folder name a clone gets: the last path segment without `.git`.
pub fn repo_name_from_url(url: &str) -> String {
    let tail = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("repo");
    let name = tail.strip_suffix(".git").unwrap_or(tail);
    let name = crate::paths::safe_segment(name);
    if name.is_empty() {
        "repo".to_owned()
    } else {
        name
    }
}

/// A comparable form of a remote URL: host + path, lowercased, no `.git`.
pub fn url_key(url: &str) -> String {
    let s = url.trim().trim_end_matches('/');
    let s = s.strip_suffix(".git").unwrap_or(s);
    let s = s
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("ssh://")
        .trim_start_matches("git://");
    let s = s.strip_prefix("git@").unwrap_or(s);
    let s = match s.split_once('@') {
        Some((_, rest)) if !rest.contains('@') => rest,
        _ => s,
    };
    s.replacen(':', "/", 1).to_lowercase()
}

/// The error kind of a failed clone, from git's output.
pub fn classify_clone_error(stderr: &str) -> &'static str {
    let s = stderr.to_ascii_lowercase();
    if s.contains("authentication failed")
        || s.contains("could not read username")
        || s.contains("permission denied")
        || s.contains("terminal prompts disabled")
        || s.contains("host key verification failed")
    {
        "auth"
    } else if s.contains("not found")
        || s.contains("does not exist")
        || s.contains("does not appear to be a git repository")
        || s.contains("could not resolve host")
    {
        "notFound"
    } else {
        "failed"
    }
}

/// The last percentage git printed (`Receiving objects:  45% …`).
fn progress_of(chunk: &str) -> Option<(String, f64)> {
    let line = chunk.split(['\r', '\n']).rev().find(|l| l.contains('%'))?;
    let pct_at = line.find('%')?;
    let digits: String = line[..pct_at]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let pct: f64 = digits.parse().ok()?;
    let label = line
        .split(':')
        .next()
        .unwrap_or("Cloning")
        .trim()
        .to_owned();
    // Receiving is most of the work.
    let fraction = if label.starts_with("Receiving") {
        0.1 + pct / 100.0 * 0.8
    } else if label.starts_with("Resolving") {
        0.9 + pct / 100.0 * 0.1
    } else {
        pct / 100.0 * 0.1
    };
    Some((format!("{label}… {pct:.0}%"), fraction.min(1.0)))
}

/// `<workspacesRoot>/../repos`.
async fn default_parent(d: &Daemon) -> ApiResult<PathBuf> {
    let s = d.settings().await?;
    let root = crate::paths::workspaces_root(&s.workspaces_root)
        .map_err(|e| ApiError::invalid_state(format!("workspaces root unusable: {e}")))?;
    Ok(root
        .parent()
        .map(|p| p.join("repos"))
        .unwrap_or_else(|| crate::paths::home_dir().join("repos")))
}

/// The environment of network git commands.
async fn git_env(d: &Daemon) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = crate::m2::net_env(d).await;
    env.retain(|(k, _)| !k.starts_with("GIT_"));
    env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
    env.push(("GIT_SSH_COMMAND".into(), "ssh -oBatchMode=yes".into()));
    env
}

/// Runs `git clone --progress url dest`, reporting progress; cancellable.
async fn run_clone(
    ctx: &JobCtx,
    url: &str,
    dest: &Path,
    env: &[(String, String)],
) -> ApiResult<()> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["clone", "--progress", "--", url])
        .arg(dest)
        .env_clear()
        .envs(env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| clone_error("failed", format!("git could not start: {e}")))?;
    let mut stderr = child.stderr.take().expect("piped");
    let mut log = String::new();
    let read = async {
        let mut buf = [0u8; 4096];
        loop {
            let n = stderr.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
            if let Some((msg, f)) = progress_of(&chunk) {
                ctx.progress(msg, Some(f));
            }
            log.push_str(&chunk);
            if log.len() > 64 * 1024 {
                log.drain(..log.len() - 32 * 1024);
            }
        }
        child.wait().await
    };
    let status = tokio::select! {
        r = tokio::time::timeout(CLONE_TIMEOUT, read) => match r {
            Ok(s) => s.map_err(|e| clone_error("failed", e.to_string()))?,
            Err(_) => return Err(clone_error("timeout", "the clone took longer than 30 minutes")),
        },
        _ = ctx.cancelled() => {
            return Err(ApiError::invalid_state("cancelled"));
        }
    };
    if status.success() {
        return Ok(());
    }
    let last = log
        .lines()
        .rev()
        .find(|l| l.contains("fatal:") || l.contains("ERROR") || l.contains("error:"))
        .unwrap_or_else(|| log.lines().last().unwrap_or("git clone failed"))
        .trim()
        .to_owned();
    Err(clone_error(classify_clone_error(&log), last))
}

/// `repo.clone`.
pub async fn start_clone(d: &Arc<Daemon>, p: RepoCloneParams) -> ApiResult<Job> {
    let url = normalize_url(&p.url)
        .ok_or_else(|| clone_error("invalidUrl", format!("{:?} is not a repository URL", p.url)))?;
    let parent = match p
        .parent_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(dir) => {
            let dir = crate::paths::expand_home(dir);
            if !dir.is_absolute() {
                return Err(ApiError::invalid_params("parentDir must be absolute"));
            }
            dir
        }
        None => default_parent(d).await?,
    };
    let name = p
        .name
        .as_deref()
        .map(crate::paths::safe_segment)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| repo_name_from_url(&url));
    let dest = parent.join(&name);
    // A folder in the way is answered now, with its exact path (the app
    // offers to move that folder to the Trash): only a clone of this very
    // repository is adopted.
    let occupied = std::fs::symlink_metadata(&dest).is_ok();
    if occupied {
        let (dest2, url2) = (dest.clone(), url.clone());
        let same = blocking(move || -> ApiResult<bool> {
            if !dest2.join(".git").exists() {
                return Ok(false);
            }
            let remotes = mx_git::repo::remotes(&dest2).unwrap_or_default();
            Ok(remotes.iter().any(|r| url_key(&r.1) == url_key(&url2)))
        })
        .await?;
        if !same {
            return Err(ApiError::with_data(
                mx_proto::ErrorData::new(ErrorReason::PathOccupied)
                    .with("kind", "pathOccupied")
                    .with("path", dest.to_string_lossy().as_ref()),
                format!(
                    "{} already exists and is not a clone of this repository",
                    dest.display()
                ),
            ));
        }
    }
    let title = format!("Cloning {name}");
    Ok(jobs::spawn(d, "clone", title, move |ctx| async move {
        let d = ctx.daemon().clone();
        if occupied {
            // Adopt the folder that is already this repository.
            ctx.progress("Using the existing clone", Some(1.0));
            let repo = super::repo::add_path(&d, &dest).await?;
            return Ok(Some(serde_json::to_value(CloneJobResult {
                repo_id: repo.id,
            })?));
        }
        std::fs::create_dir_all(&parent).map_err(|e| {
            clone_error("failed", format!("cannot create {}: {e}", parent.display()))
        })?;
        let tmp = parent.join(format!(".{name}.multiplex-clone-{}", crate::new_id()));
        ctx.progress("Connecting…", Some(0.0));
        let env = git_env(&d).await;
        let r = run_clone(&ctx, &url, &tmp, &env).await;
        if let Err(e) = r {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        if std::fs::symlink_metadata(&dest).is_ok() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(clone_error(
                "pathOccupied",
                format!("{} appeared during the clone", dest.display()),
            ));
        }
        std::fs::rename(&tmp, &dest).map_err(|e| {
            let _ = std::fs::remove_dir_all(&tmp);
            clone_error(
                "failed",
                format!("could not move the clone into place: {e}"),
            )
        })?;
        ctx.progress("Adding the repository", Some(1.0));
        let repo = super::repo::add_path(&d, &dest).await?;
        Ok(Some(serde_json::to_value(CloneJobResult {
            repo_id: repo.id,
        })?))
    }))
}

/// Runs a command with a timeout; its stderr tail is the error.
async fn run(
    program: &str,
    args: &[&str],
    cwd: &Path,
    env: &[(String, String)],
    timeout: Duration,
) -> ApiResult<()> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().cloned())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .map_err(|e| ApiError::internal(format!("{program} could not start: {e}")))?;
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| ApiError::internal(format!("{program} took too long")))?
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let line = err
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("failed")
        .trim();
    Err(ApiError::internal(format!("{program}: {line}")))
}

/// `repo.quickStart`: a new folder with git, an optional private (or
/// public) GitHub repository, a template, then the repo and an optional
/// first workspace.
pub async fn start_quick_start(d: &Arc<Daemon>, p: RepoQuickStartParams) -> ApiResult<Job> {
    let name = p.name.trim().to_owned();
    if !super::github::valid_repo_name(&name) {
        return Err(ApiError::invalid_params(
            "the name may use letters, digits, '-', '_' and '.'",
        ));
    }
    let parent = match p
        .parent_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(dir) => {
            let dir = crate::paths::expand_home(dir);
            if !dir.is_absolute() {
                return Err(ApiError::invalid_params("parentDir must be absolute"));
            }
            dir
        }
        None => default_parent(d).await?,
    };
    let dest = parent.join(&name);
    if std::fs::symlink_metadata(&dest).is_ok() {
        return Err(ApiError::with_data(
            mx_proto::ErrorData::new(ErrorReason::PathOccupied)
                .with("kind", "pathOccupied")
                .with("path", dest.to_string_lossy().as_ref()),
            format!("{} already exists", dest.display()),
        ));
    }
    Ok(jobs::spawn(
        d,
        "quickStart",
        format!("Creating {name}"),
        move |ctx| async move {
            let d = ctx.daemon().clone();
            let env: Vec<(String, String)> = d.shell_env().await.child_env().into_iter().collect();
            std::fs::create_dir_all(&parent)?;
            match p.template {
                QuickStartTemplate::Empty => {
                    ctx.progress("Creating the folder", Some(0.1));
                    std::fs::create_dir_all(&dest)?;
                    std::fs::write(dest.join("README.md"), format!("# {name}\n"))?;
                    std::fs::write(
                        dest.join(".gitignore"),
                        ".env\n.env.*\n.DS_Store\nnode_modules/\n",
                    )?;
                }
                QuickStartTemplate::Nextjs => {
                    ctx.progress("Running create-next-app (this takes a minute)", Some(0.1));
                    run(
                        "/usr/bin/env",
                        &[
                            "npx",
                            "--yes",
                            "create-next-app@latest",
                            &name,
                            "--ts",
                            "--eslint",
                            "--tailwind",
                            "--app",
                            "--src-dir",
                            "--use-npm",
                            "--import-alias",
                            "@/*",
                            "--yes",
                        ],
                        &parent,
                        &env,
                        TEMPLATE_TIMEOUT,
                    )
                    .await?;
                }
            }
            ctx.progress("Initializing git", Some(0.5));
            let dest2 = dest.clone();
            blocking(move || -> ApiResult<()> {
                use mx_git::cmd::Cmd;
                if !dest2.join(".git").exists() {
                    Cmd::git(&dest2).args(["init", "-q", "-b", "main"]).run()?;
                }
                if !mx_git::repo::has_commits(&dest2)? {
                    Cmd::git(&dest2).args(["add", "-A"]).run()?;
                    let first = Cmd::git(&dest2)
                        .args(["commit", "-q", "-m", "Initial commit"])
                        .output()?;
                    if !first.success() {
                        // No git identity configured: commit as Multiplex.
                        Cmd::git(&dest2)
                            .args([
                                "-c",
                                "user.name=Multiplex",
                                "-c",
                                "user.email=multiplex@localhost",
                                "commit",
                                "-q",
                                "-m",
                                "Initial commit",
                            ])
                            .run()?;
                    }
                }
                Ok(())
            })
            .await?;
            if let Some(gh) = &p.github {
                ctx.progress(format!("Creating {}/{name} on GitHub", gh.owner), Some(0.7));
                let cfg = crate::m2::gh_config(&d).await;
                let (dest3, full, private) =
                    (dest.clone(), format!("{}/{name}", gh.owner), gh.private);
                blocking(move || -> ApiResult<()> {
                    let vis = if private { "--private" } else { "--public" };
                    let out = mx_git::gh::run_gh(
                        &dest3,
                        &cfg,
                        &[
                            "repo", "create", &full, vis, "--source", ".", "--remote", "origin",
                            "--push",
                        ],
                    )?;
                    if !out.success() {
                        return Err(ApiError::new(
                            ErrorReason::GhFailed,
                            format!("gh repo create: {}", out.stderr.trim()),
                        ));
                    }
                    Ok(())
                })
                .await?;
            }
            ctx.progress("Adding the repository", Some(0.9));
            let repo = super::repo::add_path(&d, &dest).await?;
            let mut workspace_id = None;
            if let Some(task) = p.task.clone().filter(|t| !t.trim().is_empty()) {
                let ws = crate::workspace::create(
                    &d,
                    mx_proto::local::WorkspaceCreateParams {
                        repo_id: repo.id.clone(),
                        task: Some(task),
                        title: None,
                        target_branch: None,
                        permission_mode: None,
                        model: None,
                        effort: None,
                        source: None,
                        attachments: None,
                        fetch: Some(false),
                        section_id: None,
                        // M4 foundation
                        project_id: None,
                        agent: None,
                    },
                )
                .await?;
                workspace_id = Some(ws.id);
            }
            Ok(Some(serde_json::to_value(QuickStartJobResult {
                repo_id: repo.id,
                workspace_id,
            })?))
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            normalize_url("octo/app").as_deref(),
            Some("https://github.com/octo/app.git")
        );
        assert!(normalize_url("https://github.com/octo/app").is_some());
        assert!(normalize_url("git@github.com:octo/app.git").is_some());
        assert!(normalize_url("file:///tmp/x").is_some());
        assert!(normalize_url("not a url").is_none());
        assert!(normalize_url("git@github.com").is_none());
        assert!(normalize_url("just-a-word").is_none());
        assert_eq!(repo_name_from_url("git@github.com:octo/app.git"), "app");
        assert_eq!(
            repo_name_from_url("https://github.com/octo/My-App/"),
            "My-App"
        );
        assert_eq!(
            url_key("git@github.com:Octo/App.git"),
            url_key("https://github.com/octo/app")
        );
    }

    #[test]
    fn errors_and_progress() {
        assert_eq!(
            classify_clone_error("fatal: Authentication failed for"),
            "auth"
        );
        assert_eq!(
            classify_clone_error("ERROR: Repository not found."),
            "notFound"
        );
        assert_eq!(
            classify_clone_error("fatal: '/x' does not appear to be a git repository"),
            "notFound"
        );
        assert_eq!(classify_clone_error("disk full"), "failed");
        let (msg, f) = progress_of("Receiving objects:  50% (5/10)\r").unwrap();
        assert!(msg.starts_with("Receiving objects… 50%"));
        assert!((f - 0.5).abs() < 1e-9);
        assert!(progress_of("Cloning into 'x'...").is_none());
    }
}
