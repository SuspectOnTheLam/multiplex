//! Pull requests (protocols.md §2.5 M2 and §2.8 "PR poller"):
//! `workspace.prStatus`, `workspace.mergePr`, and the background poller
//! that keeps `Workspace.pr` / `prUrl` current.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use mx_proto::local::{
    ClientKind, MergeMethod, PrStatus, WorkspaceMergePrParams, WorkspacePrStatusResult,
};
use mx_proto::{ErrorReason, PrState, Workspace, WorkspaceState};
use mx_store::{Queries, WorkspacePatch};

use super::gh_config;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::m4::git::member::{self, Target};

/// `workspace.prStatus` answers are reused this long unless `refresh`.
pub const STATUS_TTL: Duration = Duration::from_secs(30);
/// Allowed merge methods are reused this long per repo.
pub const MERGE_METHODS_TTL: Duration = Duration::from_secs(3600);
/// The poller's period with an app connected, and without.
pub const POLL_WITH_APP: Duration = Duration::from_secs(60);
pub const POLL_WITHOUT_APP: Duration = Duration::from_secs(600);
/// Merged and closed PRs are re-checked this rarely.
pub const SETTLED_EVERY: Duration = Duration::from_secs(30 * 60);
/// Workspaces polled at once.
pub const POLL_CONCURRENCY: usize = 3;
/// Overrides the poll period (seconds; tests).
pub const POLL_ENV: &str = "MULTIPLEX_PR_POLL_SECS";
/// gh reads (`pr view`, `repo view`) give up after this.
pub const GH_READ_TIMEOUT: Duration = Duration::from_secs(30);

async fn gh_read_config(d: &Daemon) -> mx_git::GhConfig {
    mx_git::GhConfig {
        timeout: GH_READ_TIMEOUT,
        ..gh_config(d).await
    }
}

/// The merge methods a repo allows (cached), all three when gh can't tell.
async fn merge_methods(
    d: &Arc<Daemon>,
    ws: &Workspace,
    path: PathBuf,
) -> ApiResult<Vec<MergeMethod>> {
    if let Some((at, m)) =
        d.m2.merge_methods
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&ws.repo_id)
            .cloned()
        && at.elapsed() < MERGE_METHODS_TTL
    {
        return Ok(m);
    }
    let gh = gh_read_config(d).await;
    let r = blocking(move || mx_git::gh::allowed_merge_methods(&path, &gh)).await;
    let methods = match r {
        Ok(m) if !m.is_empty() => m,
        Ok(_) => vec![MergeMethod::Squash, MergeMethod::Merge, MergeMethod::Rebase],
        Err(e) if e.is(ErrorReason::GhMissing) || e.kind() == Some("auth") => return Err(e),
        Err(e) => {
            tracing::info!(repo = %ws.repo_id, "merge methods unknown: {}", e.message());
            return Ok(vec![
                MergeMethod::Squash,
                MergeMethod::Merge,
                MergeMethod::Rebase,
            ]);
        }
    };
    d.m2.merge_methods
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(ws.repo_id.clone(), (Instant::now(), methods.clone()));
    Ok(methods)
}

/// The `Workspace.pr` summary of a PR status (M4 L10: with the merge
/// queue entry the poller read).
pub fn summary_of(p: &PrStatus, at: i64) -> mx_proto::PrSummary {
    let mut s = p.summary(at);
    s.merge_queue = p
        .merge_queue
        .clone()
        .filter(|_| matches!(p.state, PrState::Open | PrState::Draft));
    s
}

/// Asks gh for the workspace's PR (serialized per repo) and records it.
/// M3: a linked PR (`workspace.prLink`) is read by number; branch matching
/// skips an unlinked number; an open PR gets its extras (reviewers,
/// required checks, deployments, auto-merge, merge queue).
///
/// M4 multi-repo git: `t` is one member of a workspace; another
/// member's PR is found by its branch (or its `prUrl` once known) and kept
/// as a live member field.
pub(crate) async fn query_target(
    d: &Arc<Daemon>,
    t: &Target,
) -> ApiResult<WorkspacePrStatusResult> {
    let ws = &t.ws;
    let path = t.path.clone();
    let lock = d.m2.gh_lock(&ws.repo_id);
    let _held = lock.lock().await;
    let allowed = merge_methods(d, ws, path.clone()).await?;
    let gh = gh_read_config(d).await;
    let (unlinked, linked) = match &t.member {
        None => {
            let wid = ws.id.clone();
            let rec = d
                .store
                .read_async(move |r| r.get_workspace_record(&wid))
                .await?;
            (
                rec.unlinked_pr_number,
                rec.workspace
                    .linked_pr
                    .clone()
                    .filter(|l| l.provenance != mx_proto::m3::git::PrProvenance::Branch)
                    .map(|l| l.number),
            )
        }
        Some(repo) => (
            member::unlinked(d, &ws.id, repo).await,
            ws.pr_url
                .as_deref()
                .and_then(crate::m3::git::pr::pr_number_from_url),
        ),
    };
    let branch = ws.branch.clone();
    let pr = blocking(move || -> mx_git::Result<Option<PrStatus>> {
        let mut pr = match linked {
            Some(n) => match mx_git::gh::pr_view_ref(&path, &n.to_string(), allowed, &gh) {
                Ok(p) => Some(p),
                Err(mx_git::Error::NotFound { .. }) => None,
                Err(e) => return Err(e),
            },
            None => mx_git::gh::pr_view(&path, &branch, allowed, &gh)?
                .filter(|p| Some(p.number) != unlinked),
        };
        if let Some(p) = pr.as_mut() {
            if matches!(p.state, PrState::Open | PrState::Draft) {
                match mx_git::checks::pr_extras(&path, p.number, &gh) {
                    Ok(x) => mx_git::checks::apply_extras(p, x),
                    Err(e) => {
                        tracing::debug!("PR extras unavailable: {e}");
                        mx_git::checks::fill_durations(&mut p.checks);
                    }
                }
            } else {
                mx_git::checks::fill_durations(&mut p.checks);
            }
        }
        Ok(pr)
    })
    .await?;
    let now = crate::now_ms();
    // M3 git: the open PR's base is the diff base until the PR settles.
    crate::m3::git::set_pr_base(
        d,
        &t.key(),
        pr.as_ref()
            .filter(|p| matches!(p.state, PrState::Open | PrState::Draft))
            .map(|p| p.base.clone()),
    );
    let r = WorkspacePrStatusResult {
        pr,
        fetched_at: now,
    };
    match &t.member {
        None => record(d, &ws.id, r.pr.as_ref(), now).await,
        Some(repo) => record_member(d, t, repo, r.pr.as_ref(), now).await,
    }
    d.m2.prs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(t.key(), (Instant::now(), r.clone()));
    d.m2.gh_unusable.store(false, Ordering::SeqCst);
    Ok(r)
}

/// Records a non-primary member's PR (live) and its `prUrl` (stored).
async fn record_member(d: &Arc<Daemon>, t: &Target, repo: &str, pr: Option<&PrStatus>, now: i64) {
    let summary = pr.map(|p| summary_of(p, now));
    let url = pr.map(|p| p.url.clone());
    let new_pr = url.is_some() && t.ws.pr_url != url;
    let (changed, merged) = member::record_pr(d, &t.ws.id, repo, summary);
    if new_pr && let Err(e) = member::set_pr_url(d, &t.ws.id, repo, url).await {
        tracing::warn!(workspace = %t.ws.id, repo, "could not record the member PR: {}", e.message());
    }
    if changed {
        member::publish(d, &t.ws.id).await;
        crate::m4::team::on_pr_changed(d, &t.ws.id).await;
    }
    if new_pr {
        let (d, wid) = (d.clone(), t.ws.id.clone());
        tokio::spawn(async move { member::update_project_bodies(&d, &wid).await });
    }
    if merged {
        let (d, wid) = (d.clone(), t.ws.id.clone());
        tokio::spawn(async move { crate::m3::git::merge::on_merged(&d, &wid).await });
    }
}

/// Writes `Workspace.pr` / `prUrl` / `linkedPr` when they changed (ignoring
/// `updatedAt`). A PR seen merged for the first time (it was open before,
/// unknown, opened and merged between polls, or linked after merging)
/// triggers archive-on-merge.
async fn record(d: &Arc<Daemon>, workspace_id: &str, pr: Option<&PrStatus>, now: i64) {
    let wid = workspace_id.to_owned();
    let summary = pr.map(|p| summary_of(p, now));
    let url = pr.map(|p| p.url.clone());
    let r = d
        .store
        .write_async(move |w| {
            let ws = w.get_workspace(&wid)?;
            let same = match (&ws.pr, &summary) {
                (Some(a), Some(b)) => a.same_as(b),
                (None, None) => true,
                _ => false,
            };
            let became_merged = summary.as_ref().is_some_and(|s| s.state == PrState::Merged)
                && ws.pr.as_ref().is_none_or(|p| p.state != PrState::Merged);
            let url_change = url.is_some() && ws.pr_url != url;
            // M3: a PR found by branch is linked with provenance "branch".
            let linked = match (&ws.linked_pr, &summary) {
                (None, Some(s)) => Some(Some(mx_proto::m3::git::LinkedPr {
                    number: s.number,
                    url: s.url.clone(),
                    provenance: mx_proto::m3::git::PrProvenance::Branch,
                })),
                (Some(l), None) if l.provenance == mx_proto::m3::git::PrProvenance::Branch => {
                    Some(None)
                }
                _ => None,
            };
            if same && !url_change && linked.is_none() {
                return Ok((false, false, false, false));
            }
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    pr: (!same).then_some(summary),
                    pr_url: url_change.then_some(url),
                    linked_pr: linked,
                    ..Default::default()
                },
            )?;
            Ok((
                true,
                became_merged,
                !same,
                url_change && ws.members.is_some(),
            ))
        })
        .await;
    match r {
        Ok((changed, merged, pr_changed, project_pr)) => {
            if changed {
                d.state_changed();
            }
            // M4 git: a new PR of a project workspace's primary names its
            // sibling member PRs.
            if project_pr {
                let (d, wid) = (d.clone(), workspace_id.to_owned());
                tokio::spawn(async move { member::update_project_bodies(&d, &wid).await });
            }
            // M4 foundation: team posts PR activity for shared workspaces.
            if pr_changed {
                crate::m4::team::on_pr_changed(d, workspace_id).await;
            }
            if merged {
                let (d, wid) = (d.clone(), workspace_id.to_owned());
                tokio::spawn(async move {
                    // M4 git: children of a merged stacked parent move on.
                    crate::m4::git::stack::on_parent_merged(&d, &wid).await;
                    crate::m3::git::merge::on_merged(&d, &wid).await
                });
            }
        }
        Err(e) => tracing::warn!(workspace = %workspace_id, "could not record the PR: {e}"),
    }
}

/// Forgets the cached PR of a workspace (after a push, link or action).
pub fn forget(d: &Daemon, workspace_id: &str) {
    d.m2.prs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(workspace_id);
}

/// `workspace.prStatus`. Without `refresh` the 30 s cache answers; while
/// GitHub's rate limit is nearly spent, an older cached answer is reused
/// instead of asking again (`refresh`, the user's explicit Refresh, always
/// asks). M4: `repo` picks a member of a project workspace.
pub async fn status(
    d: &Arc<Daemon>,
    id: &str,
    repo: Option<&str>,
    refresh: bool,
) -> ApiResult<WorkspacePrStatusResult> {
    let t = member::live(d, id, repo).await?;
    if !refresh {
        let cached =
            d.m2.prs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&t.key())
                .cloned();
        if let Some((at, r)) = cached
            && (at.elapsed() < STATUS_TTL || crate::m3::git::rate::paused_now(d))
        {
            return Ok(r);
        }
    }
    query_target(d, &t).await
}

/// `workspace.mergePr`.
pub async fn merge(d: &Arc<Daemon>, p: WorkspaceMergePrParams) -> ApiResult<PrStatus> {
    let t = member::live(d, &p.id, p.repo_id.as_deref()).await?;
    let (ws, path) = (t.ws.clone(), t.path.clone());
    let current = query_target(d, &t)
        .await?
        .pr
        .ok_or_else(|| ApiError::invalid_state("this branch has no pull request"))?;
    match current.state {
        PrState::Open => {}
        PrState::Draft => {
            return Err(ApiError::kinded(
                ErrorReason::GhFailed,
                "notMergeable",
                "the pull request is a draft; mark it ready for review first",
            ));
        }
        PrState::Merged | PrState::Closed => {
            return Err(ApiError::invalid_state(format!(
                "the pull request is already {}",
                if current.state == PrState::Merged {
                    "merged"
                } else {
                    "closed"
                }
            )));
        }
    }
    // M4 git: a stacked child's PR based on its open parent's branch would
    // merge into that branch, not the trunk. Merge the parent first (or on
    // GitHub, deliberately).
    if let Some(parent) = crate::m4::git::stack::open_parent(d, &ws).await
        && current.base == parent.branch
    {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "stackParentOpen",
            format!(
                "this pull request is stacked on “{}” ({}); merge that one first",
                parent.title, parent.branch
            ),
        ));
    }
    let p2 = path.clone();
    let head = blocking(move || mx_git::repo::head_commit(&p2))
        .await?
        .unwrap_or_default();
    if head != current.head_sha {
        return Err(ApiError::kinded(
            ErrorReason::GhFailed,
            "headMismatch",
            "the pull request's head is not your local HEAD; push first",
        ));
    }
    let method = match p.method {
        Some(m) if !current.allowed_merge_methods.contains(&m) => {
            return Err(ApiError::invalid_params(format!(
                "this repository does not allow {} merges",
                m.as_str()
            )));
        }
        Some(m) => m,
        None => *current.allowed_merge_methods.first().ok_or_else(|| {
            ApiError::kinded(
                ErrorReason::GhFailed,
                "notMergeable",
                "the repository allows no merge method",
            )
        })?,
    };
    let gh = gh_config(d).await;
    let delete = p
        .delete_branch
        .unwrap_or(false)
        .then(|| current.head.clone());
    {
        let lock = d.m2.gh_lock(&ws.repo_id);
        let _held = lock.lock().await;
        let (number, sha) = (current.number, current.head_sha.clone());
        blocking(move || mx_git::gh::pr_merge(&path, number, method, &sha, delete.as_deref(), &gh))
            .await?;
    }
    let t = member::live(d, &p.id, p.repo_id.as_deref()).await?;
    match query_target(d, &t).await {
        Ok(WorkspacePrStatusResult { pr: Some(pr), .. }) => Ok(pr),
        _ => {
            // gh merged it but could not describe it right after.
            let mut pr = current;
            pr.state = PrState::Merged;
            match &t.member {
                None => record(d, &ws.id, Some(&pr), crate::now_ms()).await,
                Some(repo) => record_member(d, &t, repo, Some(&pr), crate::now_ms()).await,
            }
            Ok(pr)
        }
    }
}

/// After `workspace.createPr`: the new PR's summary, best effort.
pub async fn after_create(d: &Arc<Daemon>, t: &Target) -> Option<mx_proto::PrSummary> {
    let ws = &t.ws;
    match query_target(d, t).await {
        Ok(r) => r.pr.map(|p| summary_of(&p, r.fetched_at)),
        Err(e) => {
            tracing::info!(workspace = %ws.id, "PR status after create: {}", e.message());
            None
        }
    }
}

fn poll_period(d: &Daemon) -> Duration {
    if let Some(s) = std::env::var(POLL_ENV)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    {
        return Duration::from_secs(s.max(1));
    }
    if d.hub.has_client_kind(ClientKind::App) {
        POLL_WITH_APP
    } else {
        POLL_WITHOUT_APP
    }
}

/// Whether a workspace is worth polling now.
fn due(ws: &Workspace, has_upstream: bool, last: Option<Instant>, period: Duration) -> bool {
    if ws.state != WorkspaceState::Ready || !(has_upstream || ws.pr_url.is_some()) {
        return false;
    }
    let settled = ws
        .pr
        .as_ref()
        .is_some_and(|p| matches!(p.state, PrState::Merged | PrState::Closed));
    let every = if settled { SETTLED_EVERY } else { period };
    last.is_none_or(|t| t.elapsed() >= every)
}

/// The PR poller (§2.8 M2). Runs until shutdown.
pub async fn poller(d: Arc<Daemon>) {
    let mut shutdown = d.shutdown_signal();
    // Let startup (sidecar, sync) settle first.
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(5).min(poll_period(&d))) => {}
        _ = shutdown.changed() => return,
    }
    let slots = Arc::new(tokio::sync::Semaphore::new(POLL_CONCURRENCY));
    loop {
        let period = poll_period(&d);
        if !d.m2.gh_unusable.load(Ordering::SeqCst) && !crate::m3::git::rate::limited(&d).await {
            poll_once(&d, period, &slots).await;
        }
        tokio::select! {
            _ = tokio::time::sleep(period) => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() { return; }
            }
        }
        if d.is_shutting_down() {
            return;
        }
    }
}

async fn poll_once(d: &Arc<Daemon>, period: Duration, slots: &Arc<tokio::sync::Semaphore>) {
    let Ok(all) = d.store.read_async(|r| r.list_workspaces(None)).await else {
        return;
    };
    let mut tasks = tokio::task::JoinSet::new();
    // M4 git: every member of a project workspace is polled on its own
    // (the primary is the workspace itself).
    let mut targets = Vec::new();
    for ws in all {
        if ws.state != WorkspaceState::Ready {
            continue;
        }
        let project = member::is_project(&ws);
        let mut repos: Vec<Option<String>> = vec![None];
        repos.extend(
            member::secondary_members(&ws)
                .into_iter()
                .map(|(r, _)| Some(r)),
        );
        for repo in repos {
            if let Ok(t) = member::view(d, ws.clone(), repo.as_deref()) {
                targets.push(t);
            }
        }
        if project {
            // Members' stats follow their worktrees between polls.
            let (d2, wid) = (d.clone(), ws.id.clone());
            tokio::spawn(async move { member::refresh_project_stats(&d2, &wid).await });
        }
    }
    for t in targets {
        if !t.path.is_dir() {
            continue;
        }
        let key = t.key();
        // M3 git: the gitdir watcher asks for an early poll.
        if crate::m3::git::watch::take_poll_request(d, &key) {
            d.m2.polled
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
        }
        let (p, b) = (t.path.clone(), t.ws.branch.clone());
        let has_upstream =
            blocking(move || mx_git::repo::ref_exists(&p, &format!("refs/remotes/origin/{b}")))
                .await
                .unwrap_or(false);
        let last_poll =
            d.m2.polled
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .copied();
        if !due(&t.ws, has_upstream, last_poll, period) {
            continue;
        }
        let Ok(permit) = slots.clone().acquire_owned().await else {
            return;
        };
        let d2 = d.clone();
        tasks.spawn(async move {
            let d = d2;
            let _permit = permit;
            d.m2.polled
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, Instant::now());
            if let Err(e) = query_target(&d, &t).await {
                if e.is(ErrorReason::GhMissing) || e.kind() == Some("auth") {
                    tracing::info!("pausing the PR poller: {}", e.message());
                    d.m2.gh_unusable.store(true, Ordering::SeqCst);
                } else {
                    tracing::debug!(workspace = %t.ws.id, "PR poll: {}", e.message());
                }
            }
        });
        if d.m2.gh_unusable.load(Ordering::SeqCst) {
            break;
        }
    }
    while tasks.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use mx_proto::{ChecksSummary, Mergeable, PrSummary};

    fn ws(state: WorkspaceState, pr_url: Option<&str>, pr: Option<PrState>) -> Workspace {
        Workspace {
            id: "w".into(),
            repo_id: "r".into(),
            number: 1,
            dir_name: "d".into(),
            title: "t".into(),
            branch: "b".into(),
            target_branch: "main".into(),
            base_commit: "c".into(),
            path: "/p".into(),
            state,
            failure: None,
            port_base: 55000,
            active_session_id: None,
            stats: None,
            pr_url: pr_url.map(str::to_owned),
            pinned_at: None,
            pr: pr.map(|state| PrSummary {
                number: 1,
                url: "u".into(),
                title: "t".into(),
                state,
                checks: ChecksSummary::None,
                review_decision: None,
                mergeable: Mergeable::Unknown,
                updated_at: 0,
                merge_queue: None,
            }),
            created_at: 0,
            updated_at: 0,
            revision: 0,
            archived_at: None,
            branch_named: true,
            intro: None,
            short_id: 0,
            status: None,
            section_id: None,
            sort_order: None,
            unread: false,
            open_session_ids: Vec::new(),
            source: None,
            setup: None,
            run: None,
            spotlight: None,
            linked_pr: None,
            // M4 foundation
            project_id: None,
            members: None,
            stack_parent_id: None,
        }
    }

    #[test]
    fn what_the_poller_checks() {
        let p = Duration::from_secs(60);
        // Needs an upstream or a known PR, and a ready workspace.
        assert!(!due(&ws(WorkspaceState::Ready, None, None), false, None, p));
        assert!(due(&ws(WorkspaceState::Ready, None, None), true, None, p));
        assert!(due(
            &ws(WorkspaceState::Ready, Some("u"), None),
            false,
            None,
            p
        ));
        assert!(!due(
            &ws(WorkspaceState::Archived, Some("u"), None),
            true,
            None,
            p
        ));
        // Within the period: not again.
        let just_now = Some(Instant::now());
        assert!(!due(
            &ws(WorkspaceState::Ready, Some("u"), None),
            true,
            just_now,
            p
        ));
        // Merged PRs wait much longer.
        let a_while = Instant::now().checked_sub(Duration::from_secs(120));
        assert!(due(
            &ws(WorkspaceState::Ready, Some("u"), Some(PrState::Open)),
            true,
            a_while,
            p
        ));
        assert!(!due(
            &ws(WorkspaceState::Ready, Some("u"), Some(PrState::Merged)),
            true,
            a_while,
            p
        ));
    }
}
