//! Stacks (protocols §6.4.2, §6.8; owner: git): workspaces based on another
//! workspace's branch, chained by `Workspace.stackParentId`.
//!
//! - `stack.get`: the stack of a workspace, root first;
//! - `stack.restack` (job `restack`): rebases each stacked branch onto its
//!   parent's tip in its own worktree (`rebase --onto`), stopping cleanly
//!   at the first conflict;
//! - `stack.submit` (job `stackSubmit`): pushes every branch, opens or
//!   retargets each PR with base = parent branch, and keeps a managed stack
//!   block in every PR body;
//! - `stack.detach`: leaves the stack;
//! - the PR poller's parent-merged step ([`on_parent_merged`]) and the
//!   archive step ([`on_workspace_archived`]) re-parent children.
//!
//! The base a branch was stacked on (its parent's tip at creation or the
//! last restack) is kept in the repository as
//! `refs/multiplex/stack/<workspaceId>`, so a restack after the parent was
//! rewritten (amended, squash-merged) replays only the child's commits.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use mx_proto::m3::shared::{ToastAction, ToastLevel};
use mx_proto::m4::git::{
    STACK_BLOCK_END, STACK_BLOCK_START, StackConflict, StackEntry, StackEntryState, StackGetResult,
    StackPr, StackRestackResult, StackSkipped, StackSubmitParams, StackSubmitResult,
    StackWorkspaceParams,
};
use mx_proto::{ErrorData, ErrorReason, PrState, Workspace, WorkspaceState};
use mx_store::{Queries, WorkspacePatch};
use serde_json::Value;

use super::member;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};

// ---- the chain (pure) ----------------------------------------------------------

/// A broken chain of `stackParentId`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle(pub String);

/// `[start, parent, grandparent, …, root]` following `parent_of`.
pub fn chain(
    start: &str,
    parent_of: impl Fn(&str) -> Option<String>,
) -> Result<Vec<String>, Cycle> {
    let mut out = vec![start.to_owned()];
    let mut seen: HashSet<String> = HashSet::from([start.to_owned()]);
    let mut cur = start.to_owned();
    while let Some(p) = parent_of(&cur) {
        if !seen.insert(p.clone()) {
            return Err(Cycle(p));
        }
        out.push(p.clone());
        cur = p;
    }
    Ok(out)
}

/// The workspaces of a stack, depth first from `root` (children in the
/// order given).
pub fn order(root: &str, children: &HashMap<String, Vec<String>>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = vec![root.to_owned()];
    while let Some(id) = todo.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(kids) = children.get(&id) {
            todo.extend(kids.iter().rev().cloned());
        }
        out.push(id);
    }
    out
}

/// The managed stack block of the PR of `current` (`(workspace id, PR
/// number, title)` root first).
pub fn stack_block(entries: &[(String, Option<u64>, String)], current: &str) -> String {
    let mut lines = vec![
        "**Stack** (managed by Multiplex; the base is first):".to_owned(),
        String::new(),
    ];
    for (i, (id, number, title)) in entries.iter().enumerate() {
        let pr = number
            .map(|n| format!("#{n}"))
            .unwrap_or_else(|| "(no PR yet)".to_owned());
        let title = title.replace(['\n', '\r'], " ");
        if id == current {
            lines.push(format!("{}. **{pr} {title}** ← this pull request", i + 1));
        } else {
            lines.push(format!("{}. {pr} {title}", i + 1));
        }
    }
    lines.join("\n")
}

// ---- errors ----------------------------------------------------------------------

fn kinded(kind: &str, message: impl Into<String>) -> ApiError {
    ApiError::kinded(ErrorReason::InvalidState, kind, message)
}

fn refuse_project(ws: &Workspace) -> ApiResult<()> {
    if member::is_project(ws) {
        return Err(kinded(
            "projectWorkspace",
            "stacks are for single-repository workspaces",
        ));
    }
    Ok(())
}

fn is_archived(ws: &Workspace) -> bool {
    matches!(
        ws.state,
        WorkspaceState::Archived | WorkspaceState::Archiving
    )
}

fn is_merged(ws: &Workspace) -> bool {
    ws.pr.as_ref().is_some_and(|p| p.state == PrState::Merged)
}

// ---- store helpers ---------------------------------------------------------------

/// Every workspace of the repository, by id.
async fn repo_workspaces(d: &Arc<Daemon>, repo_id: &str) -> ApiResult<HashMap<String, Workspace>> {
    let rid = repo_id.to_owned();
    let all = d
        .store
        .read_async(move |r| r.list_workspaces(Some(&rid)))
        .await?;
    Ok(all.into_iter().map(|w| (w.id.clone(), w)).collect())
}

async fn get(d: &Arc<Daemon>, id: &str) -> ApiResult<Workspace> {
    let wid = id.to_owned();
    Ok(d.store.read_async(move |r| r.get_workspace(&wid)).await?)
}

/// The stack containing `ws_id`: root first, then every descendant depth
/// first. Archived workspaces are kept (the caller decides).
async fn stack_of(
    d: &Arc<Daemon>,
    ws: &Workspace,
) -> ApiResult<(Vec<Workspace>, HashMap<String, Workspace>)> {
    let all = repo_workspaces(d, &ws.repo_id).await?;
    let ids = chain(&ws.id, |id| {
        all.get(id)
            .and_then(|w| w.stack_parent_id.clone())
            .filter(|p| all.contains_key(p))
    })
    .map_err(|c| {
        kinded(
            "cycle",
            format!("the stack of this workspace loops at {}", c.0),
        )
    })?;
    let root = ids.last().cloned().unwrap_or_else(|| ws.id.clone());
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut sorted: Vec<&Workspace> = all.values().collect();
    sorted.sort_by_key(|w| (w.created_at, w.number));
    for w in sorted {
        if let Some(p) = &w.stack_parent_id {
            children.entry(p.clone()).or_default().push(w.id.clone());
        }
    }
    let list = order(&root, &children)
        .into_iter()
        .filter_map(|id| all.get(&id).cloned())
        .collect();
    Ok((list, all))
}

/// The branch a stacked workspace is based on, `None` for a root.
fn parent_of<'a>(ws: &Workspace, all: &'a HashMap<String, Workspace>) -> Option<&'a Workspace> {
    ws.stack_parent_id.as_ref().and_then(|p| all.get(p))
}

/// Where git commands for `ws` run: its worktree, else the repository.
async fn cwd_of(d: &Arc<Daemon>, ws: &Workspace) -> ApiResult<PathBuf> {
    let p = PathBuf::from(&ws.path);
    if p.is_dir() {
        return Ok(p);
    }
    let rid = ws.repo_id.clone();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    Ok(PathBuf::from(repo.path))
}

// ---- stack.get -------------------------------------------------------------------

pub async fn get_method(d: &Arc<Daemon>, p: StackWorkspaceParams) -> ApiResult<StackGetResult> {
    let ws = get(d, &p.workspace_id).await?;
    refuse_project(&ws)?;
    let (list, all) = stack_of(d, &ws).await?;
    let mut entries = Vec::with_capacity(list.len());
    for w in &list {
        let parent = parent_of(w, &all);
        let parent_branch = parent
            .map(|p| p.branch.clone())
            .unwrap_or_else(|| w.target_branch.clone());
        let cwd = cwd_of(d, w).await?;
        let (branch, pb, is_child) = (w.branch.clone(), parent_branch.clone(), parent.is_some());
        let rel = blocking(move || -> mx_git::Result<mx_git::stack::Relation> {
            if !mx_git::repo::local_branch_exists(&cwd, &branch)? {
                return Ok(Default::default());
            }
            let base = if is_child {
                format!("refs/heads/{pb}")
            } else {
                mx_git::status::target_ref(&cwd, &pb)?
            };
            if mx_git::repo::try_resolve_commit(&cwd, &base)?.is_none() {
                return Ok(Default::default());
            }
            let mut rel = mx_git::stack::relation(&cwd, &base, &format!("refs/heads/{branch}"))?;
            // A root is kept current by sync, not restack.
            rel.needs_restack &= is_child;
            Ok(rel)
        })
        .await
        .unwrap_or_default();
        let state = if is_archived(w) {
            StackEntryState::Archived
        } else if is_merged(w) {
            StackEntryState::Merged
        } else {
            StackEntryState::Open
        };
        entries.push(StackEntry {
            workspace_id: w.id.clone(),
            short_id: w.short_id,
            title: w.title.clone(),
            branch: w.branch.clone(),
            parent_branch,
            pr: w.pr.clone(),
            needs_restack: rel.needs_restack && state == StackEntryState::Open,
            ahead: rel.ahead,
            behind: rel.behind,
            state,
        });
    }
    Ok(StackGetResult { entries })
}

// ---- stack.restack ---------------------------------------------------------------

/// The workspaces a restack of `ws` moves, parents first: `ws` itself
/// (when it is stacked, or keeps a base after its parent merged) and every
/// live descendant.
fn restack_set(ws: &Workspace, list: &[Workspace]) -> Vec<Workspace> {
    let mut under: HashSet<String> = HashSet::from([ws.id.clone()]);
    let mut out = Vec::new();
    for w in list {
        let in_set = w.id == ws.id
            || w.stack_parent_id
                .as_ref()
                .is_some_and(|p| under.contains(p));
        if !in_set {
            continue;
        }
        under.insert(w.id.clone());
        if !is_archived(w) && !is_merged(w) {
            out.push(w.clone());
        }
    }
    out
}

pub async fn restack_method(
    d: &Arc<Daemon>,
    p: StackWorkspaceParams,
) -> ApiResult<mx_proto::m3::shared::Job> {
    let ws = get(d, &p.workspace_id).await?;
    refuse_project(&ws)?;
    if is_archived(&ws) {
        return Err(ApiError::invalid_state("the workspace is archived"));
    }
    let (list, all) = stack_of(d, &ws).await?;
    let set = restack_set(&ws, &list);
    let mut working = Vec::new();
    for w in &set {
        if crate::session::api::working_count(d, &w.id).await > 0 {
            working.push(w.id.clone());
        }
    }
    if !working.is_empty() {
        return Err(ApiError::with_data(
            ErrorData::new(ErrorReason::InvalidState)
                .with("kind", "sessionWorking")
                .with("workspaceIds", &working),
            "an agent is working in the stack; wait for it or stop it first",
        ));
    }
    let mut dirty = Vec::new();
    for w in &set {
        let path = PathBuf::from(&w.path);
        if !path.is_dir() {
            continue;
        }
        if blocking(move || mx_git::repo::is_dirty(&path)).await? {
            dirty.push(w.id.clone());
        }
    }
    if !dirty.is_empty() {
        return Err(ApiError::with_data(
            ErrorData::new(ErrorReason::InvalidState)
                .with("kind", "dirty")
                .with("workspaceIds", &dirty),
            "some workspaces in the stack have uncommitted changes; commit them first",
        ));
    }
    let title = format!("Restacking {}", ws.title);
    let d2 = d.clone();
    Ok(crate::m3::jobs::spawn_with(
        d,
        "restack",
        title,
        false,
        move |ctx| async move {
            let d = d2;
            let r = restack(&d, &ctx, set, all).await?;
            Ok(Some(serde_json::to_value(r)?))
        },
    ))
}

/// Restacks `set` in order. A conflict stops: the job fails with
/// `GIT_FAILED` `kind: "conflict"` (data: `workspaceId`, `files`,
/// `restacked`).
async fn restack(
    d: &Arc<Daemon>,
    ctx: &crate::m3::jobs::JobCtx,
    set: Vec<Workspace>,
    all: HashMap<String, Workspace>,
) -> ApiResult<StackRestackResult> {
    let mut restacked = Vec::new();
    let n = set.len().max(1);
    for (i, w) in set.into_iter().enumerate() {
        let path = PathBuf::from(&w.path);
        if !path.is_dir() {
            continue;
        }
        let parent = parent_of(&w, &all).cloned();
        ctx.progress(format!("Rebasing {}", w.title), Some(i as f64 / n as f64));
        let _guard = d
            .claim_workspace_wait(&w.id, std::time::Duration::from_secs(15))
            .await?;
        let (wid, target, parent_branch) = (
            w.id.clone(),
            w.target_branch.clone(),
            parent.as_ref().map(|p| p.branch.clone()),
        );
        let outcome = blocking(
            move || -> mx_git::Result<Option<mx_git::stack::Restacked>> {
                let mut recorded = mx_git::stack::base(&path, &wid)?;
                let onto = match &parent_branch {
                    Some(b) => format!("refs/heads/{b}"),
                    // Re-parented to the trunk after its parent merged: only a
                    // remembered base says which commits are its own.
                    None if recorded.is_some() => mx_git::status::target_ref(&path, &target)?,
                    None => return Ok(None),
                };
                // The parent's commits may have come in since the base was
                // recorded (Sync with target merged the parent branch):
                // the newer merge base is where the child's own commits
                // start, so they are not replayed twice.
                if parent_branch.is_some()
                    && let Some(old) = recorded.clone()
                    && let Some(mb) = mx_git::repo::merge_base(&path, &onto, "HEAD")?
                    && mb != old
                    && mx_git::repo::is_ancestor(&path, &old, &mb)?
                {
                    recorded = Some(mb);
                }
                let r = mx_git::stack::restack(&path, &onto, recorded.as_deref())?;
                if !matches!(r, mx_git::stack::Restacked::Conflict { .. }) {
                    if parent_branch.is_some() {
                        let tip = mx_git::repo::resolve_commit(&path, &onto)?;
                        mx_git::stack::set_base(&path, &wid, &tip)?;
                    } else {
                        mx_git::stack::clear_base(&path, &wid)?;
                    }
                }
                Ok(Some(r))
            },
        )
        .await?;
        match outcome {
            Some(mx_git::stack::Restacked::Rebased { .. }) => {
                restacked.push(w.id.clone());
                crate::m2::prs::forget(d, &w.id);
                d.refresh_workspace_stats(&w.id).await;
            }
            Some(mx_git::stack::Restacked::Conflict { files }) => {
                let conflict = StackConflict {
                    workspace_id: w.id.clone(),
                    files,
                };
                let message = format!(
                    "restacking {} stopped on conflicts in {}; it was left as it was",
                    w.title,
                    conflict.files.join(", ")
                );
                let result = StackRestackResult {
                    restacked,
                    conflict: Some(conflict),
                };
                return Err(ApiError::with_data(
                    ErrorData::new(ErrorReason::GitFailed)
                        .with("kind", "conflict")
                        .with(crate::m3::jobs::JOB_RESULT_KEY, &result),
                    message,
                ));
            }
            Some(mx_git::stack::Restacked::UpToDate) | None => {}
        }
    }
    d.state_changed();
    Ok(StackRestackResult {
        restacked,
        conflict: None,
    })
}

// ---- stack.submit ----------------------------------------------------------------

pub async fn submit_method(
    d: &Arc<Daemon>,
    p: StackSubmitParams,
) -> ApiResult<mx_proto::m3::shared::Job> {
    let ws = get(d, &p.workspace_id).await?;
    refuse_project(&ws)?;
    if is_archived(&ws) {
        return Err(ApiError::invalid_state("the workspace is archived"));
    }
    let gh = crate::m2::gh_config(d).await;
    {
        let gh = gh.clone();
        blocking(move || gh.locate().map(|_| ())).await?;
    }
    // Signed out answers now (the M3 git error, `GH_FAILED` `kind:
    // "auth"`), not as the job's error. Other failures of this probe are
    // left to the job.
    {
        let cwd = cwd_of(d, &ws).await?;
        if let Err(e) = blocking(move || mx_git::gh::gh_user(&cwd, &gh)).await
            && e.kind() == Some("auth")
        {
            return Err(e);
        }
    }
    let (list, all) = stack_of(d, &ws).await?;
    let open: Vec<Workspace> = list
        .into_iter()
        .filter(|w| !is_archived(w) && !is_merged(w) && PathBuf::from(&w.path).is_dir())
        .collect();
    let draft = p.draft.unwrap_or(false);
    let title = format!("Submitting the stack of {}", ws.title);
    let d2 = d.clone();
    Ok(crate::m3::jobs::spawn_with(
        d,
        "stackSubmit",
        title,
        false,
        move |ctx| async move {
            let d = d2;
            let r = submit(&d, &ctx, open, all, draft).await?;
            Ok(Some(serde_json::to_value(r)?))
        },
    ))
}

async fn submit(
    d: &Arc<Daemon>,
    ctx: &crate::m3::jobs::JobCtx,
    list: Vec<Workspace>,
    all: HashMap<String, Workspace>,
    draft: bool,
) -> ApiResult<StackSubmitResult> {
    let n = list.len().max(1);
    let mut prs: Vec<StackPr> = Vec::new();
    let mut skipped: Vec<StackSkipped> = Vec::new();
    let mut first_error: Option<ApiError> = None;
    let mut numbers: HashMap<String, (u64, PathBuf)> = HashMap::new();
    for (i, w) in list.iter().enumerate() {
        ctx.progress(format!("Pushing {}", w.branch), Some(i as f64 / n as f64));
        let parent = parent_of(w, &all).filter(|p| !is_merged(p) && !is_archived(p));
        let base = parent
            .map(|p| p.branch.clone())
            .unwrap_or_else(|| w.target_branch.clone());
        match submit_one(d, w, &base, parent.is_some(), draft).await {
            Ok(Submitted::Pr(pr, path)) => {
                numbers.insert(w.id.clone(), (pr.number, path));
                prs.push(pr);
            }
            Ok(Submitted::NoCommits) => skipped.push(StackSkipped {
                workspace_id: w.id.clone(),
                kind: "noCommits".to_owned(),
                reason: format!("{} has no commits on top of {base} yet", w.title),
            }),
            // gh missing or signed out fails every entry: stop.
            Err(e) if e.is(ErrorReason::GhMissing) || e.kind() == Some("auth") => return Err(e),
            Err(e) => {
                tracing::info!(workspace = %w.id, "stack submit: {}", e.message());
                skipped.push(StackSkipped {
                    workspace_id: w.id.clone(),
                    kind: "failed".to_owned(),
                    reason: e.message().to_string(),
                });
                first_error.get_or_insert(e);
            }
        }
    }
    // Nothing got a PR because of failures: the job fails with the first.
    if prs.is_empty()
        && let Some(e) = first_error
    {
        return Err(e);
    }
    // The stack block, now that every PR has a number.
    ctx.progress("Updating pull request descriptions", Some(0.9));
    let entries: Vec<(String, Option<u64>, String)> = list
        .iter()
        .map(|w| {
            (
                w.id.clone(),
                numbers.get(&w.id).map(|(n, _)| *n).filter(|n| *n > 0),
                w.title.clone(),
            )
        })
        .collect();
    let gh = crate::m2::gh_config(d).await;
    for w in &list {
        let Some((number, path)) = numbers.get(&w.id).cloned() else {
            continue;
        };
        if number == 0 {
            continue;
        }
        let block = stack_block(&entries, &w.id);
        let g = gh.clone();
        let r = blocking(move || -> mx_git::Result<()> {
            let body = mx_git::gh::pr_body(&path, number, &g)?;
            let next = super::block::upsert(&body, STACK_BLOCK_START, STACK_BLOCK_END, &block);
            if next != body {
                mx_git::gh::pr_edit(&path, number, None, Some(&next), None, &g)?;
            }
            Ok(())
        })
        .await;
        // One body that can't be written doesn't undo the others.
        if let Err(e) = r {
            tracing::info!(workspace = %w.id, pr = number, "stack block: {}", e.message());
        }
    }
    for w in &list {
        crate::m2::prs::forget(d, &w.id);
    }
    Ok(StackSubmitResult { prs, skipped })
}

/// What [`submit_one`] did for one entry.
enum Submitted {
    Pr(StackPr, PathBuf),
    /// No commits on top of its base and no PR: nothing to open (gh would
    /// refuse with "No commits between").
    NoCommits,
}

/// Pushes one entry and opens or retargets its PR (base `base`;
/// `stacked`: `base` is a parent workspace's local branch).
async fn submit_one(
    d: &Arc<Daemon>,
    w: &Workspace,
    base: &str,
    stacked: bool,
    draft: bool,
) -> ApiResult<Submitted> {
    // Pushed even without commits of its own: its children's PRs use the
    // branch as their base.
    crate::m2::git::push(d, &w.id, None, true).await?;
    let t = member::live(d, &w.id, None).await?;
    crate::m2::prs::forget(d, &w.id);
    let existing = crate::m2::prs::query_target(d, &t)
        .await?
        .pr
        .filter(|p| matches!(p.state, PrState::Open | PrState::Draft));
    let gh = crate::m2::gh_config(d).await;
    let path = t.path.clone();
    match existing {
        Some(pr) => {
            if pr.base != base {
                let (pp, b, g, num) = (path.clone(), base.to_owned(), gh.clone(), pr.number);
                blocking(move || mx_git::gh::pr_edit(&pp, num, None, None, Some(&b), &g)).await?;
            }
            Ok(Submitted::Pr(
                StackPr {
                    workspace_id: w.id.clone(),
                    number: pr.number,
                    url: pr.url.clone(),
                    created: false,
                },
                path,
            ))
        }
        None => {
            let (pp, b, branch) = (path.clone(), base.to_owned(), w.branch.clone());
            let ahead = blocking(move || -> mx_git::Result<u32> {
                let base_ref = if stacked {
                    format!("refs/heads/{b}")
                } else {
                    mx_git::status::target_ref(&pp, &b)?
                };
                Ok(mx_git::stack::ahead_behind(&pp, &format!("refs/heads/{branch}"), &base_ref)?.0)
            })
            .await
            .unwrap_or(1);
            if ahead == 0 {
                return Ok(Submitted::NoCommits);
            }
            let req = mx_git::PrRequest {
                title: w.title.clone(),
                body: String::new(),
                base: base.to_owned(),
                head: w.branch.clone(),
                draft,
            };
            let (pp, g) = (path.clone(), gh.clone());
            let created = blocking(move || mx_git::pr::create_pr(&pp, &req, &g)).await?;
            crate::m3::git::pr::record_created(d, &t, &created.url).await?;
            let number = crate::m3::git::pr::pr_number_from_url(&created.url).unwrap_or(0);
            Ok(Submitted::Pr(
                StackPr {
                    workspace_id: w.id.clone(),
                    number,
                    url: created.url,
                    created: true,
                },
                path,
            ))
        }
    }
}

// ---- stack.detach ----------------------------------------------------------------

pub async fn detach_method(d: &Arc<Daemon>, p: StackWorkspaceParams) -> ApiResult<Workspace> {
    let ws = get(d, &p.workspace_id).await?;
    refuse_project(&ws)?;
    let Some(parent_id) = ws.stack_parent_id.clone() else {
        return Err(kinded("notStacked", "this workspace is not stacked"));
    };
    let all = repo_workspaces(d, &ws.repo_id).await?;
    let rid = ws.repo_id.clone();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    let parent = all.get(&parent_id).cloned();
    // Children move up to this workspace's parent.
    let new_parent = parent.as_ref().map(|p| p.id.clone());
    let new_target = parent
        .as_ref()
        .map(|p| p.branch.clone())
        .unwrap_or_else(|| ws.target_branch.clone());
    let children: Vec<String> = all
        .values()
        .filter(|w| w.stack_parent_id.as_deref() == Some(ws.id.as_str()))
        .map(|w| w.id.clone())
        .collect();
    let (wid, default_branch) = (ws.id.clone(), repo.default_branch.clone());
    let updated = d
        .store
        .write_async(move |w| {
            for c in &children {
                w.update_workspace(
                    c,
                    WorkspacePatch {
                        stack_parent_id: Some(new_parent.clone()),
                        target_branch: Some(new_target.clone()),
                        ..Default::default()
                    },
                )?;
            }
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    stack_parent_id: Some(None),
                    target_branch: Some(default_branch),
                    ..Default::default()
                },
            )
        })
        .await?;
    let cwd = cwd_of(d, &ws).await?;
    let wid = ws.id.clone();
    if let Err(e) = blocking(move || mx_git::stack::clear_base(&cwd, &wid)).await {
        tracing::info!(workspace = %ws.id, "stack base: {}", e.message());
    }
    crate::m3::git::set_pr_base(d, &ws.id, None);
    crate::m2::prs::forget(d, &ws.id);
    d.state_changed();
    d.refresh_workspace_stats(&ws.id).await;
    Ok(updated)
}

// ---- hooks (m4-plan §4.5) --------------------------------------------------------

/// After `workspace.create {source: stack}` made a workspace: remembers the
/// parent tip it was based on. Returns at once.
pub async fn on_workspace_created(d: &Arc<Daemon>, ws_id: &str) {
    let (d, wid) = (d.clone(), ws_id.to_owned());
    tokio::spawn(async move {
        let Ok(ws) = get(&d, &wid).await else {
            return;
        };
        if ws.stack_parent_id.is_none() || ws.base_commit.is_empty() {
            return;
        }
        let Ok(cwd) = cwd_of(&d, &ws).await else {
            return;
        };
        let base = ws.base_commit.clone();
        if let Err(e) = blocking(move || mx_git::stack::set_base(&cwd, &wid, &base)).await {
            tracing::info!(workspace = %ws.id, "stack base: {}", e.message());
        }
        d.state_changed();
    });
}

/// The stack parent of `ws` while it is still open (not merged, not
/// archived); `None` for a workspace that is not stacked.
pub async fn open_parent(d: &Arc<Daemon>, ws: &Workspace) -> Option<Workspace> {
    let pid = ws.stack_parent_id.clone()?;
    let parent = d
        .store
        .read_async(move |r| r.find_workspace(&pid))
        .await
        .ok()??;
    (!is_merged(&parent) && !is_archived(&parent)).then_some(parent)
}

/// The branch a stacked workspace is based on (its parent's branch);
/// `None` when it is not stacked.
pub fn parent_branch(d: &Daemon, ws_id: &str) -> Option<String> {
    let wid = ws_id.to_owned();
    let ws = d.store.read(|r| r.get_workspace(&wid)).ok()?;
    let pid = ws.stack_parent_id?;
    d.store
        .read(|r| r.get_workspace(&pid))
        .ok()
        .map(|p| p.branch)
}

/// After a workspace was archived or deleted: its children re-parent to its
/// parent (protocols §6.8). Returns quickly.
pub async fn on_workspace_archived(d: &Arc<Daemon>, ws_id: &str) {
    let (d, wid) = (d.clone(), ws_id.to_owned());
    tokio::spawn(async move {
        if let Err(e) = reparent_children(&d, &wid, None).await {
            tracing::info!(workspace = %wid, "re-parenting stacked children: {}", e.message());
        }
    });
}

/// Moves the children of `ws_id` to its parent (or off the stack): their
/// target becomes the parent's branch, or `target` (default `ws_id`'s own
/// target). Returns the children moved.
async fn reparent_children(
    d: &Arc<Daemon>,
    ws_id: &str,
    target: Option<String>,
) -> ApiResult<Vec<Workspace>> {
    let wid = ws_id.to_owned();
    let Some(ws) = d.store.read_async(move |r| r.find_workspace(&wid)).await? else {
        // Deleted: children whose parent no longer exists leave the stack
        // and target their repository's default branch (the parent's
        // branch is usually deleted with it).
        let wid = ws_id.to_owned();
        let (orphans, repos) = d
            .store
            .read_async(move |r| {
                let all = r.list_workspaces(None)?;
                let repos = r.list_repos()?;
                Ok((all, repos))
            })
            .await?;
        let defaults: HashMap<String, String> = repos
            .into_iter()
            .map(|r| (r.id, r.default_branch))
            .collect();
        let orphans: Vec<(String, Option<String>)> = orphans
            .iter()
            .filter(|w| w.stack_parent_id.as_deref() == Some(wid.as_str()))
            .map(|w| (w.id.clone(), defaults.get(&w.repo_id).cloned()))
            .collect();
        if orphans.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = orphans.iter().map(|(id, _)| id.clone()).collect();
        d.store
            .write_async(move |w| {
                for (c, target) in &orphans {
                    w.update_workspace(
                        c,
                        WorkspacePatch {
                            stack_parent_id: Some(None),
                            target_branch: target.clone(),
                            ..Default::default()
                        },
                    )?;
                }
                Ok(())
            })
            .await?;
        for c in &ids {
            crate::m3::git::set_pr_base(d, c, None);
            crate::m2::prs::forget(d, c);
        }
        d.state_changed();
        return Ok(Vec::new());
    };
    let all = repo_workspaces(d, &ws.repo_id).await?;
    let parent = parent_of(&ws, &all).cloned();
    let new_parent = parent.as_ref().map(|p| p.id.clone());
    let new_target = parent
        .as_ref()
        .filter(|p| !is_merged(p) && !is_archived(p))
        .map(|p| p.branch.clone())
        .or(target)
        .unwrap_or_else(|| ws.target_branch.clone());
    let children: Vec<Workspace> = all
        .values()
        .filter(|w| w.stack_parent_id.as_deref() == Some(ws.id.as_str()))
        .cloned()
        .collect();
    if children.is_empty() {
        return Ok(children);
    }
    let ids: Vec<String> = children.iter().map(|c| c.id.clone()).collect();
    let (np, nt) = (new_parent.clone(), new_target.clone());
    d.store
        .write_async(move |w| {
            for c in &ids {
                w.update_workspace(
                    c,
                    WorkspacePatch {
                        stack_parent_id: Some(np.clone()),
                        target_branch: Some(nt.clone()),
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        })
        .await?;
    d.state_changed();
    let mut moved = Vec::new();
    for c in children {
        crate::m3::git::set_pr_base(d, &c.id, None);
        crate::m2::prs::forget(d, &c.id);
        moved.push(Workspace {
            stack_parent_id: new_parent.clone(),
            target_branch: new_target.clone(),
            ..c
        });
    }
    Ok(moved)
}

/// The PR poller saw `ws_id`'s PR merged: each child moves to the merged
/// workspace's parent (or off the stack), targets the merged PR's base,
/// gets its open PR retargeted (`gh pr edit --base`), and a toast offers
/// **Restack**.
pub async fn on_parent_merged(d: &Arc<Daemon>, ws_id: &str) {
    let Ok(ws) = get(d, ws_id).await else {
        return;
    };
    let target = ws.target_branch.clone();
    let moved = match reparent_children(d, ws_id, Some(target)).await {
        Ok(m) => m,
        Err(e) => {
            tracing::info!(workspace = %ws_id, "parent merged: {}", e.message());
            return;
        }
    };
    let gh = crate::m2::gh_config(d).await;
    for c in moved {
        if let Some(pr) =
            c.pr.as_ref()
                .filter(|p| matches!(p.state, PrState::Open | PrState::Draft))
        {
            let path = PathBuf::from(&c.path);
            if path.is_dir() {
                let (g, n, b) = (gh.clone(), pr.number, c.target_branch.clone());
                if let Err(e) =
                    blocking(move || mx_git::gh::pr_edit(&path, n, None, None, Some(&b), &g)).await
                {
                    tracing::info!(workspace = %c.id, "retarget after parent merge: {}", e.message());
                }
            }
        }
        // Restack is local: an open PR also needs the stack submitted
        // (pushed) before GitHub drops the merged commits from it.
        let has_pr =
            c.pr.as_ref()
                .is_some_and(|p| matches!(p.state, PrState::Open | PrState::Draft));
        let next = if has_pr {
            "Restack it, then submit the stack to update its pull request."
        } else {
            "Restack it to drop the merged commits."
        };
        let mut t = crate::m3::toast::toast(
            ToastLevel::Info,
            format!("“{}” was merged", ws.title),
            Some(format!(
                "“{}” now targets {}. {next}",
                c.title, c.target_branch
            )),
        );
        t.workspace_id = Some(c.id.clone());
        t.action = Some(ToastAction {
            label: "Restack".to_owned(),
            url: restack_link(&c.id),
        });
        crate::m3::toast::send(d, t);
    }
}

/// The deep link a toast's **Restack** button opens.
pub fn restack_link(ws_id: &str) -> String {
    format!("multiplex://workspace/{ws_id}/restack")
}

/// `stack.*` dispatch.
pub async fn dispatch(
    d: &Arc<Daemon>,
    method: &str,
    p: &super::Params,
) -> Option<ApiResult<Value>> {
    use super::{params, to_value};
    Some(match method {
        "stack.get" => match params(p) {
            Ok(p) => get_method(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "stack.restack" => match params(p) {
            Ok(p) => restack_method(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "stack.submit" => match params(p) {
            Ok(p) => submit_method(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "stack.detach" => match params(p) {
            Ok(p) => detach_method(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parents<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |id| {
            pairs
                .iter()
                .find(|(c, _)| *c == id)
                .map(|(_, p)| (*p).to_owned())
        }
    }

    #[test]
    fn chains_and_cycles() {
        let p = [("c", "b"), ("b", "a")];
        assert_eq!(chain("c", parents(&p)).unwrap(), vec!["c", "b", "a"]);
        assert_eq!(chain("a", parents(&p)).unwrap(), vec!["a"]);
        let looped = [("a", "b"), ("b", "a")];
        assert_eq!(chain("a", parents(&looped)), Err(Cycle("a".into())));
    }

    #[test]
    fn depth_first_order() {
        let mut kids = HashMap::new();
        kids.insert("a".to_owned(), vec!["b".to_owned(), "d".to_owned()]);
        kids.insert("b".to_owned(), vec!["c".to_owned()]);
        assert_eq!(order("a", &kids), vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn blocks() {
        let e = vec![
            ("a".to_owned(), Some(1), "Parser".to_owned()),
            ("b".to_owned(), None, "Use\nit".to_owned()),
        ];
        let b = stack_block(&e, "b");
        assert!(b.contains("1. #1 Parser"));
        assert!(b.contains("2. **(no PR yet) Use it** ← this pull request"));
    }
}
