//! The git panel (protocols.md §2.5 M2): `workspace.gitStatus`, `commit`,
//! `push`, `sync`. Commands run in the worktree with mx-git's safe
//! environment; fetch and push add the login shell's (credentials, SSH).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mx_proto::local::{
    GitStatus, SyncResult, SyncSource, WorkspaceCommitParams, WorkspaceCommitResult,
    WorkspacePushResult, WorkspaceSyncParams,
};

use super::net_env;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::m4::git::member::{self, Target};

/// At most one fetch per workspace in this window.
pub const FETCH_EVERY: Duration = Duration::from_secs(60);
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(300);

/// `git fetch` for a workspace unless one ran within [`FETCH_EVERY`].
/// Returns when a fetch last worked.
async fn fetch(
    d: &Arc<Daemon>,
    wid: &str,
    path: PathBuf,
    target: String,
    branch: String,
) -> Option<i64> {
    let due = {
        let f = d.m2.fetches.lock().unwrap_or_else(|e| e.into_inner());
        f.get(wid).is_none_or(|(t, _)| t.elapsed() >= FETCH_EVERY)
    };
    if due {
        {
            let mut f = d.m2.fetches.lock().unwrap_or_else(|e| e.into_inner());
            let last_ok = f.get(wid).and_then(|(_, ok)| *ok);
            f.insert(wid.to_owned(), (Instant::now(), last_ok));
        }
        let env = net_env(d).await;
        let p = path.clone();
        let r = blocking(move || -> mx_git::Result<bool> {
            if !mx_git::status::has_origin(&p)? {
                return Ok(false);
            }
            mx_git::status::fetch_branches(&p, &target, Some(&branch), &env, FETCH_TIMEOUT)?;
            Ok(true)
        })
        .await;
        match r {
            Ok(true) => {
                let mut f = d.m2.fetches.lock().unwrap_or_else(|e| e.into_inner());
                f.insert(wid.to_owned(), (Instant::now(), Some(crate::now_ms())));
            }
            Ok(false) => {}
            Err(e) => tracing::info!(workspace = %wid, "fetch failed: {}", e.message()),
        }
    }
    d.m2.fetches
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(wid)
        .and_then(|(_, ok)| *ok)
}

/// Refreshes the stats of what a git action changed: the workspace's own
/// (M3), or every member of a project workspace (M4).
async fn refresh_stats(d: &Arc<Daemon>, t: &Target) {
    d.m2.workspace_changed(&t.ws.id);
    d.refresh_workspace_stats(&t.ws.id).await;
}

/// `workspace.gitStatus`. Never takes the workspace claim. M4: `repo`
/// picks a member of a project workspace.
///
/// Each read also schedules a (debounced) refresh of the workspace's
/// `stats`, so files edited outside an agent turn (an editor, a terminal)
/// move the inspector's "Changes N" and the sidebar ± together with the
/// header's uncommitted count. The refresh writes only when the stats
/// differ, so the client's status reload it causes settles at once.
pub async fn status(
    d: &Arc<Daemon>,
    id: &str,
    repo: Option<&str>,
    fetch_first: bool,
) -> ApiResult<GitStatus> {
    let t = member::live(d, id, repo).await?;
    let (ws, path, key) = (&t.ws, t.path.clone(), t.key());
    let fetched_at = if fetch_first {
        fetch(
            d,
            &key,
            path.clone(),
            ws.target_branch.clone(),
            ws.branch.clone(),
        )
        .await
    } else {
        d.m2.fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .and_then(|(_, ok)| *ok)
    };
    let target = ws.target_branch.clone();
    let mut s = blocking(move || mx_git::status::status(&path, &target)).await?;
    s.fetched_at = fetched_at;
    d.schedule_stats_refresh(&ws.id);
    Ok(s)
}

/// `workspace.commit`. Allowed while the agent works (checkpoints do not
/// depend on HEAD); refreshes the workspace's stats.
pub async fn commit(d: &Arc<Daemon>, p: WorkspaceCommitParams) -> ApiResult<WorkspaceCommitResult> {
    let message = p.message.trim().to_owned();
    if message.is_empty() {
        return Err(ApiError::invalid_params("message must not be empty"));
    }
    let t = member::live(d, &p.id, p.repo_id.as_deref()).await?;
    let path = t.path.clone();
    let amend = p.amend.unwrap_or(false);
    let c = blocking(move || mx_git::status::commit(&path, &message, amend)).await?;
    refresh_stats(d, &t).await;
    Ok(WorkspaceCommitResult {
        commit: c.commit,
        summary: c.summary,
        stats: c.stats,
    })
}

/// `workspace.push`. M4: `repo` picks a member of a project workspace.
pub async fn push(
    d: &Arc<Daemon>,
    id: &str,
    repo: Option<&str>,
    force_with_lease: bool,
) -> ApiResult<WorkspacePushResult> {
    let t = member::live(d, id, repo).await?;
    let (ws, path) = (t.ws.clone(), t.path.clone());
    let env = net_env(d).await;
    let branch = ws.branch.clone();
    let (pp, b, e) = (path.clone(), branch.clone(), env.clone());
    let first =
        blocking(move || mx_git::status::push(&pp, &b, force_with_lease, &e, PUSH_TIMEOUT)).await;
    let p = match first {
        Ok(p) => p,
        // M3 git: with token auth, a push refused over SSH is retried once
        // over HTTPS with the token.
        Err(err) if err.kind() == Some("auth") => {
            let pp = path.clone();
            let ssh_github = blocking(move || mx_git::repo::origin_url(&pp))
                .await
                .ok()
                .flatten()
                .is_some_and(|u| crate::m3::git::auth::ssh_to_https(&u).is_some());
            if !ssh_github || crate::m3::git::auth::active_token(d).await.is_none() {
                return Err(err);
            }
            tracing::info!(workspace = %ws.id, "push over SSH was refused; retrying over HTTPS");
            let mut env = env;
            crate::m3::git::auth::with_https_rewrite(&mut env);
            blocking(move || {
                mx_git::status::push(&path, &branch, force_with_lease, &env, PUSH_TIMEOUT)
            })
            .await?
        }
        Err(err) => return Err(err),
    };
    // The PR card (and poller) see the new head soon.
    d.m2.prs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&t.key());
    d.state_changed();
    Ok(WorkspacePushResult {
        upstream: p.upstream,
        pushed: p.pushed,
    })
}

/// `workspace.sync`: fetch, then rebase onto / merge `origin/<target>` (or
/// the branch's upstream). Conflicts abort and report the files.
pub async fn sync(d: &Arc<Daemon>, p: WorkspaceSyncParams) -> ApiResult<SyncResult> {
    let t = member::live(d, &p.id, p.repo_id.as_deref()).await?;
    let (ws, path, key) = (t.ws.clone(), t.path.clone(), t.key());
    if let Some(sid) = &ws.active_session_id
        && d.session(sid).await?.is_busy().await
    {
        return Err(ApiError::invalid_state(
            "the agent is working; its files would move under it. Wait or stop it first",
        ));
    }
    let _guard = d.claim_workspace(&ws.id)?;
    // Bring origin up to date first (failures are not fatal: offline sync
    // with what is already fetched still works).
    {
        let env = net_env(d).await;
        let (pp, target, branch) = (path.clone(), ws.target_branch.clone(), ws.branch.clone());
        let r = blocking(move || -> mx_git::Result<bool> {
            if !mx_git::status::has_origin(&pp)? {
                return Ok(false);
            }
            mx_git::status::fetch_branches(&pp, &target, Some(&branch), &env, FETCH_TIMEOUT)?;
            Ok(true)
        })
        .await;
        match r {
            Ok(false) => {}
            Ok(true) => {
                let mut f = d.m2.fetches.lock().unwrap_or_else(|e| e.into_inner());
                f.insert(key.clone(), (Instant::now(), Some(crate::now_ms())));
            }
            Err(e) => {
                tracing::info!(workspace = %ws.id, "fetch before sync failed: {}", e.message())
            }
        }
    }
    let (target, source, strategy) = (ws.target_branch.clone(), p.source, p.strategy);
    let r = blocking(move || -> ApiResult<SyncResult> {
        let onto = match source {
            SyncSource::Target => mx_git::status::target_ref(&path, &target)?,
            SyncSource::Upstream => mx_git::cmd::Cmd::git(&path)
                .args([
                    "rev-parse",
                    "--abbrev-ref",
                    "--symbolic-full-name",
                    "@{upstream}",
                ])
                .opt_text()?
                .filter(|u| !u.is_empty())
                .ok_or_else(|| {
                    ApiError::invalid_state("the branch has no upstream; push it first")
                })?,
        };
        let strategy = match strategy {
            Some(s) => s,
            None => mx_git::status::default_strategy(&path)?,
        };
        Ok(mx_git::status::sync(&path, &onto, strategy)?)
    })
    .await?;
    refresh_stats(d, &t).await;
    Ok(r)
}
