//! Pull request actions (protocols.md §5.4.4): `workspace.createPr` (M2,
//! moved here by foundation), `prReady`, `prEdit`, `prAutoMerge`, `prLink`,
//! `prUnlink`, `prApprove`, `prRequestReview`, `prReviewerCandidates`,
//! `checkLogs`, `rerunChecks`, `reviewThreads`, `resolveThread`, and the
//! §4.6 `link_pr`.

use std::path::PathBuf;
use std::sync::Arc;

use mx_proto::local::{PrStatus, WorkspaceCreatePrParams, WorkspaceCreatePrResult};
use mx_proto::m3::git::{
    CheckLog, LinkedPr, PrProvenance, PrRef, PrResult, RerunChecksResult, ReviewThread,
    ReviewThreadsResult, ReviewerCandidatesResult, WorkspaceCheckLogsParams,
    WorkspacePrApproveParams, WorkspacePrAutoMergeParams, WorkspacePrEditParams,
    WorkspacePrReadyParams, WorkspacePrRequestReviewParams, WorkspacePrReviewerCandidatesParams,
    WorkspaceResolveThreadParams,
};
use mx_proto::{ErrorReason, PrState, Workspace};
use mx_store::{Queries, WorkspacePatch};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::m2::{gh_config, prs};
use crate::m4::git::member::{self, Target};

/// `workspace.createPr`: pushes the branch and opens a PR with gh.
pub async fn create_pr(
    d: &Arc<Daemon>,
    p: WorkspaceCreatePrParams,
) -> ApiResult<WorkspaceCreatePrResult> {
    let t = member::target(d, &p.id, p.repo_id.as_deref()).await?;
    let (ws, path) = (t.ws.clone(), t.path.clone());
    let base = p
        .base
        .clone()
        .map(|b| b.trim().to_owned())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| ws.target_branch.clone());
    {
        let (pp, b) = (path.clone(), base.clone());
        blocking(move || mx_git::repo::validate_branch_name(&pp, &b))
            .await
            .map_err(|_| ApiError::invalid_params(format!("{base:?} is not a branch name")))?;
    }
    let request = mx_git::PrRequest {
        title: p.title,
        body: p.body,
        base,
        head: ws.branch.clone(),
        draft: p.draft,
    };
    let gh = gh_config(d).await;
    let created = blocking(move || mx_git::pr::publish_pr(&path, &request, None, &gh)).await?;
    let pr = record_created(d, &t, &created.url).await?;
    Ok(WorkspaceCreatePrResult {
        url: created.url,
        pr,
    })
}

/// Remembers a PR just opened for a workspace (or member) and reads it
/// back (best effort). M4 git: another member's PR is that member's
/// (`members[].prUrl`); stack submit uses this too.
pub(crate) async fn record_created(
    d: &Arc<Daemon>,
    t: &Target,
    url: &str,
) -> ApiResult<Option<mx_proto::PrSummary>> {
    let ws = &t.ws;
    if let Some(repo) = &t.member {
        member::set_pr_url(d, &ws.id, repo, Some(url.to_owned())).await?;
        prs::forget(d, &t.key());
        let t = member::target(d, &ws.id, Some(repo)).await?;
        let pr = prs::after_create(d, &t).await;
        project_bodies_soon(d, &ws.id);
        return Ok(pr);
    }
    let (wid, url) = (ws.id.clone(), url.to_owned());
    let number = pr_number_from_url(&url);
    d.store
        .write_async(move |w| {
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    pr_url: Some(Some(url.clone())),
                    linked_pr: number.map(|n| {
                        Some(LinkedPr {
                            number: n,
                            url,
                            provenance: PrProvenance::Created,
                        })
                    }),
                    unlinked_pr_number: Some(None),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    prs::forget(d, &t.key());
    let t2 = member::target(d, &ws.id, None).await?;
    let pr = crate::m2::prs::after_create(d, &t2).await;
    if t.project {
        project_bodies_soon(d, &ws.id);
    }
    Ok(pr)
}

/// M4 git: a project workspace's member PR bodies name their siblings.
fn project_bodies_soon(d: &Arc<Daemon>, ws_id: &str) {
    let (d, wid) = (d.clone(), ws_id.to_owned());
    tokio::spawn(async move { member::update_project_bodies(&d, &wid).await });
}

/// `…/pull/12` → 12.
pub fn pr_number_from_url(url: &str) -> Option<u64> {
    let mut parts = url.trim_end_matches('/').rsplit('/');
    let n = parts.next()?.split(['#', '?']).next()?.parse().ok()?;
    (parts.next() == Some("pull")).then_some(n)
}

/// The workspace's (or member's) PR as GitHub has it now; `INVALID_STATE`
/// without one.
async fn current(
    d: &Arc<Daemon>,
    id: &str,
    repo: Option<&str>,
) -> ApiResult<(Target, PathBuf, PrStatus)> {
    let t = member::live(d, id, repo).await?;
    let pr = prs::query_target(d, &t)
        .await?
        .pr
        .ok_or_else(|| ApiError::invalid_state("this workspace has no pull request"))?;
    let path = t.path.clone();
    Ok((t, path, pr))
}

/// Re-reads the PR after an action.
async fn reread(d: &Arc<Daemon>, t: &Target, _path: PathBuf) -> ApiResult<PrResult> {
    prs::forget(d, &t.key());
    let pr = prs::query_target(d, t)
        .await?
        .pr
        .ok_or_else(|| ApiError::invalid_state("the pull request is gone"))?;
    Ok(PrResult { pr })
}

fn require_open(pr: &PrStatus) -> ApiResult<()> {
    match pr.state {
        PrState::Open | PrState::Draft => Ok(()),
        PrState::Merged => Err(ApiError::invalid_state(
            "the pull request is already merged",
        )),
        PrState::Closed => Err(ApiError::invalid_state("the pull request is closed")),
    }
}

/// `workspace.prReady`.
pub async fn ready(d: &Arc<Daemon>, p: WorkspacePrReadyParams) -> ApiResult<PrResult> {
    let (ws, path, pr) = current(d, &p.id, p.repo_id.as_deref()).await?;
    require_open(&pr)?;
    let gh = gh_config(d).await;
    let (pp, n, r) = (path.clone(), pr.number, p.ready);
    blocking(move || mx_git::gh::pr_ready(&pp, n, r, &gh)).await?;
    reread(d, &ws, path).await
}

/// `workspace.prEdit`.
pub async fn edit(
    d: &Arc<Daemon>,
    p: WorkspacePrEditParams,
    repo: Option<&str>,
) -> ApiResult<PrResult> {
    let title = p.title.map(|t| t.trim().to_owned());
    if title.as_deref() == Some("") {
        return Err(ApiError::invalid_params("title must not be empty"));
    }
    let base = p
        .base
        .map(|b| b.trim().to_owned())
        .filter(|b| !b.is_empty());
    let (ws, path, pr) = current(d, &p.id, repo).await?;
    require_open(&pr)?;
    if let Some(b) = &base {
        let (pp, bb) = (path.clone(), b.clone());
        blocking(move || mx_git::repo::validate_branch_name(&pp, &bb))
            .await
            .map_err(|_| ApiError::invalid_params(format!("{b:?} is not a branch name")))?;
    }
    let gh = gh_config(d).await;
    let (pp, n, body) = (path.clone(), pr.number, p.body);
    blocking(move || {
        mx_git::gh::pr_edit(
            &pp,
            n,
            title.as_deref(),
            body.as_deref(),
            base.as_deref(),
            &gh,
        )
    })
    .await?;
    reread(d, &ws, path).await
}

/// `workspace.prAutoMerge`.
pub async fn auto_merge(d: &Arc<Daemon>, p: WorkspacePrAutoMergeParams) -> ApiResult<PrResult> {
    let (ws, path, pr) = current(d, &p.id, p.repo_id.as_deref()).await?;
    require_open(&pr)?;
    let method = match p.method {
        Some(m)
            if !pr.allowed_merge_methods.is_empty() && !pr.allowed_merge_methods.contains(&m) =>
        {
            return Err(ApiError::invalid_params(format!(
                "this repository does not allow {} merges",
                m.as_str()
            )));
        }
        Some(m) => m,
        None => pr
            .allowed_merge_methods
            .first()
            .copied()
            .unwrap_or(mx_proto::local::MergeMethod::Squash),
    };
    let gh = gh_config(d).await;
    let (pp, n, on) = (path.clone(), pr.number, p.enabled);
    blocking(move || mx_git::gh::pr_auto_merge(&pp, n, on, method, &gh)).await?;
    reread(d, &ws, path).await
}

/// `workspace.prApprove` (pinned to the PR's head commit).
pub async fn approve(
    d: &Arc<Daemon>,
    p: WorkspacePrApproveParams,
    repo: Option<&str>,
) -> ApiResult<PrResult> {
    let (ws, path, pr) = current(d, &p.id, repo).await?;
    require_open(&pr)?;
    let gh = gh_config(d).await;
    let (pp, n, sha, body) = (path.clone(), pr.number, pr.head_sha.clone(), p.body);
    blocking(move || mx_git::gh::pr_approve(&pp, n, &sha, body.as_deref(), &gh)).await?;
    reread(d, &ws, path).await
}

/// `workspace.prRequestReview`.
pub async fn request_review(
    d: &Arc<Daemon>,
    p: WorkspacePrRequestReviewParams,
    repo: Option<&str>,
) -> ApiResult<PrResult> {
    let reviewers: Vec<String> = p
        .reviewers
        .iter()
        .map(|r| r.trim().trim_start_matches('@').to_owned())
        .filter(|r| !r.is_empty())
        .collect();
    if reviewers.is_empty() {
        return Err(ApiError::invalid_params("reviewers must not be empty"));
    }
    if let Some(bad) = reviewers.iter().find(|r| {
        !r.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
    }) {
        return Err(ApiError::invalid_params(format!(
            "{bad:?} is not a GitHub login or team"
        )));
    }
    let (ws, path, pr) = current(d, &p.id, repo).await?;
    require_open(&pr)?;
    let gh = gh_config(d).await;
    let (pp, n) = (path.clone(), pr.number);
    blocking(move || mx_git::gh::pr_request_review(&pp, n, &reviewers, &gh)).await?;
    reread(d, &ws, path).await
}

/// `workspace.prReviewerCandidates`.
pub async fn reviewer_candidates(
    d: &Arc<Daemon>,
    p: WorkspacePrReviewerCandidatesParams,
    repo: Option<&str>,
) -> ApiResult<ReviewerCandidatesResult> {
    let path = member::live(d, &p.id, repo).await?.path;
    let gh = gh_config(d).await;
    let q = p.query.unwrap_or_default();
    let users = blocking(move || mx_git::gh::reviewer_candidates(&path, &q, &gh)).await?;
    Ok(ReviewerCandidatesResult { users })
}

/// Links a PR to a workspace (§4.6; `workspace.prLink`, agent's
/// `LinkPullRequest`). The PR is read by number from then on.
pub async fn link_pr(
    d: &Arc<Daemon>,
    ws_id: &str,
    pr: PrRef,
    provenance: PrProvenance,
) -> ApiResult<Workspace> {
    link_pr_member(d, ws_id, None, pr, provenance).await
}

/// [`link_pr`] for one member of a project workspace (M4).
pub async fn link_pr_member(
    d: &Arc<Daemon>,
    ws_id: &str,
    repo: Option<&str>,
    pr: PrRef,
    provenance: PrProvenance,
) -> ApiResult<Workspace> {
    let t = member::live(d, ws_id, repo).await?;
    let (ws, path) = (t.ws.clone(), t.path.clone());
    let r = match &pr {
        PrRef::Number(n) => n.to_string(),
        PrRef::Url(u) => u.trim().to_owned(),
    };
    let gh = gh_config(d).await;
    // A URL must name a PR of this workspace's repository: gh would read a
    // PR of any repository, but the PR is followed by number from here on.
    if let PrRef::Url(u) = &pr {
        let wanted = mx_git::gh::pr_url_repo(u)
            .ok_or_else(|| ApiError::invalid_params(format!("{u:?} is not a pull request URL")))?;
        let (pp, g) = (path.clone(), gh.clone());
        let ours = blocking(move || mx_git::gh::repo_name_with_owner(&pp, &g)).await?;
        if !wanted.eq_ignore_ascii_case(&ours) {
            return Err(ApiError::invalid_params(format!(
                "that pull request belongs to {wanted}; this workspace's repository is {ours}"
            )));
        }
    }
    let pp = path.clone();
    let found = blocking(move || mx_git::gh::pr_view_ref(&pp, &r, Vec::new(), &gh)).await?;
    if let Some(repo) = &t.member {
        member::set_pr_url(d, &ws.id, repo, Some(found.url.clone())).await?;
        member::set_unlinked(d, &ws.id, repo, None).await?;
        prs::forget(d, &t.key());
        let t = member::live(d, ws_id, Some(repo)).await?;
        if let Err(e) = prs::query_target(d, &t).await {
            tracing::info!(workspace = %ws.id, "PR status after link: {}", e.message());
        }
        let wid = ws.id.clone();
        return Ok(d.store.read_async(move |r| r.get_workspace(&wid)).await?);
    }
    let wid = ws.id.clone();
    let linked = LinkedPr {
        number: found.number,
        url: found.url.clone(),
        provenance,
    };
    d.store
        .write_async(move |w| {
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    linked_pr: Some(Some(linked)),
                    unlinked_pr_number: Some(None),
                    pr_url: Some(Some(found.url)),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    prs::forget(d, &ws.id);
    let t = member::live(d, ws_id, repo).await?;
    if let Err(e) = prs::query_target(d, &t).await {
        tracing::info!(workspace = %ws.id, "PR status after link: {}", e.message());
    }
    let wid = ws.id.clone();
    Ok(d.store.read_async(move |r| r.get_workspace(&wid)).await?)
}

/// `workspace.prUnlink`: forgets the PR and stops branch matching for its
/// number.
pub async fn unlink(d: &Arc<Daemon>, id: &str, repo: Option<&str>) -> ApiResult<Workspace> {
    let wid = id.to_owned();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    // M4 git: another member's PR (its `prUrl` and live summary).
    let t = member::view(d, ws.clone(), repo)?;
    if let Some(repo) = &t.member {
        let number = t
            .ws
            .pr
            .as_ref()
            .map(|p| p.number)
            .or(t.ws.pr_url.as_deref().and_then(pr_number_from_url))
            .ok_or_else(|| ApiError::invalid_state("this repository has no linked pull request"))?;
        // The number survives a restart (the poller would find the PR by
        // its branch again otherwise).
        member::set_unlinked(d, &ws.id, repo, Some(number)).await?;
        member::set_pr_url(d, &ws.id, repo, None).await?;
        d.m4.git.members.update(&ws.id, repo, |l| l.pr = None);
        prs::forget(d, &t.key());
        super::set_pr_base(d, &t.key(), None);
        member::publish(d, &ws.id).await;
        let wid = ws.id.clone();
        return Ok(d.store.read_async(move |r| r.get_workspace(&wid)).await?);
    }
    let number = ws
        .linked_pr
        .as_ref()
        .map(|l| l.number)
        .or(ws.pr.as_ref().map(|p| p.number))
        .or(ws.pr_url.as_deref().and_then(pr_number_from_url));
    let Some(number) = number else {
        return Err(ApiError::invalid_state(
            "this workspace has no linked pull request",
        ));
    };
    let wid = ws.id.clone();
    let ws = d
        .store
        .write_async(move |w| {
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    linked_pr: Some(None),
                    unlinked_pr_number: Some(Some(number)),
                    pr: Some(None),
                    pr_url: Some(None),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    prs::forget(d, &ws.id);
    super::set_pr_base(d, &ws.id, None);
    Ok(ws)
}

/// The check on the workspace's PR: by `job_id` when given (two workflows
/// may have jobs of the same name), else by name, preferring a failed one.
fn find_check(
    pr: &PrStatus,
    name: &str,
    job_id: Option<u64>,
) -> ApiResult<mx_proto::local::PrCheck> {
    use mx_proto::local::CheckState;
    let by_job = job_id.and_then(|j| pr.checks.iter().find(|c| c.job_id == Some(j)));
    let named = || {
        let mut same = pr.checks.iter().filter(|c| c.name == name);
        let first = same.clone().next();
        same.find(|c| matches!(c.state, CheckState::Failure | CheckState::Cancelled))
            .or(first)
    };
    by_job
        .or_else(named)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("check {name:?}")))
}

/// `workspace.checkLogs`.
pub async fn check_logs(d: &Arc<Daemon>, p: WorkspaceCheckLogsParams) -> ApiResult<CheckLog> {
    let (_, path, pr) = current(d, &p.id, p.repo_id.as_deref()).await?;
    let check = find_check(&pr, &p.check_name, p.job_id)?;
    let gh = gh_config(d).await;
    let max = p.max_lines.unwrap_or(mx_git::checks::DEFAULT_LOG_LINES);
    blocking(move || mx_git::checks::check_log(&path, &check, max, &gh)).await
}

/// `workspace.rerunChecks`: re-runs the failed jobs of every Actions run
/// with a failed check.
pub async fn rerun_checks(
    d: &Arc<Daemon>,
    id: &str,
    repo: Option<&str>,
) -> ApiResult<RerunChecksResult> {
    let (t, path, pr) = current(d, id, repo).await?;
    let runs = mx_git::checks::failed_runs(&pr.checks);
    if runs.is_empty() {
        return Ok(RerunChecksResult { rerun: 0 });
    }
    let gh = gh_config(d).await;
    let pp = path.clone();
    let n = blocking(move || mx_git::checks::rerun_failed(&pp, &runs, &gh)).await?;
    prs::forget(d, &t.key());
    Ok(RerunChecksResult { rerun: n })
}

/// `workspace.reviewThreads`.
pub async fn review_threads(
    d: &Arc<Daemon>,
    id: &str,
    repo: Option<&str>,
) -> ApiResult<ReviewThreadsResult> {
    let (_, path, pr) = current(d, id, repo).await?;
    let gh = gh_config(d).await;
    let n = pr.number;
    let threads = blocking(move || mx_git::review::review_threads(&path, n, &gh)).await?;
    Ok(ReviewThreadsResult { threads })
}

/// `workspace.resolveThread`.
pub async fn resolve_thread(
    d: &Arc<Daemon>,
    p: WorkspaceResolveThreadParams,
    repo: Option<&str>,
) -> ApiResult<ReviewThread> {
    let path = member::live(d, &p.id, repo).await?.path;
    if p.thread_id.trim().is_empty() {
        return Err(ApiError::invalid_params("threadId must not be empty"));
    }
    let gh = gh_config(d).await;
    let (t, r) = (p.thread_id.clone(), p.resolved);
    blocking(move || mx_git::review::resolve_thread(&path, &t, r, &gh))
        .await
        .map_err(|e| {
            if e.is(ErrorReason::NotFound) {
                ApiError::not_found(format!("review thread {}", p.thread_id))
            } else {
                e
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, state: mx_proto::local::CheckState, job: u64) -> mx_proto::local::PrCheck {
        mx_proto::local::PrCheck {
            name: name.into(),
            workflow: None,
            state,
            url: None,
            started_at: None,
            completed_at: None,
            required: None,
            run_id: None,
            job_id: Some(job),
            duration_ms: None,
        }
    }

    #[test]
    fn checks_by_job_or_name() {
        use mx_proto::local::CheckState::*;
        let mut pr =
            mx_git::gh::parse_pr_view(&serde_json::json!({"number": 1}), Vec::new()).unwrap();
        pr.checks = vec![
            check("test", Success, 1),
            check("test", Failure, 2),
            check("lint", Success, 3),
        ];
        assert_eq!(find_check(&pr, "test", None).unwrap().job_id, Some(2));
        assert_eq!(find_check(&pr, "test", Some(1)).unwrap().job_id, Some(1));
        assert_eq!(find_check(&pr, "lint", Some(99)).unwrap().job_id, Some(3));
        assert!(find_check(&pr, "nope", None).is_err());
    }

    #[test]
    fn pr_numbers() {
        assert_eq!(
            pr_number_from_url("https://github.com/o/r/pull/12"),
            Some(12)
        );
        assert_eq!(
            pr_number_from_url("https://github.com/o/r/pull/12/"),
            Some(12)
        );
        assert_eq!(
            pr_number_from_url("https://github.com/o/r/pull/7#issuecomment-1"),
            Some(7)
        );
        assert_eq!(pr_number_from_url("https://github.com/o/r/issues/12"), None);
        assert_eq!(pr_number_from_url("nope"), None);
    }
}
