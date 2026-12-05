//! Per-member git for project (multi-repo) workspaces (protocols §6.4.2,
//! m4-plan §3.2 multi-repo-git).
//!
//! Every `workspace.*` git method takes `repoId?`. [`target`] resolves it to
//! a [`Target`]: a *view* of the workspace as that member sees it (its
//! worktree, branch, target branch, PR and stats) plus the worktree path.
//! The primary member (`repoIds[0]`, or the workspace itself when it is not
//! a project workspace) keeps the M3 behaviour: its PR and stats are the
//! workspace's own and are stored. The other members' PR summaries and
//! stats are live only (kept here and filled into `Workspace.members` by
//! [`decorate`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mx_proto::{DiffStats, EventBody, PrState, PrSummary, Topic, Workspace, WorkspaceState};
use mx_store::{Queries, WorkspacePatch};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};

/// One workspace as one member sees it.
#[derive(Debug, Clone)]
pub struct Target {
    /// The workspace with `path`, `repo_id`, `branch`, `target_branch`,
    /// `pr`, `pr_url`, `stats` replaced by the member's (unchanged for the
    /// primary of a non-project workspace). `id` is the workspace's id.
    pub ws: Workspace,
    /// The member's worktree.
    pub path: PathBuf,
    /// `Some(repoId)` for a member other than the primary.
    pub member: Option<String>,
    /// The workspace has members (a project workspace).
    pub project: bool,
}

impl Target {
    /// The key of this target in per-workspace caches: the workspace id for
    /// the primary, `<workspaceId>#<repoId>` for another member.
    pub fn key(&self) -> String {
        key(&self.ws.id, self.member.as_deref())
    }
}

/// See [`Target::key`].
pub fn key(ws_id: &str, member: Option<&str>) -> String {
    match member {
        Some(r) => format!("{ws_id}#{r}"),
        None => ws_id.to_owned(),
    }
}

/// `(workspaceId, Some(repoId))` from a [`key`].
pub fn split_key(key: &str) -> (&str, Option<&str>) {
    match key.split_once('#') {
        Some((w, r)) => (w, Some(r)),
        None => (key, None),
    }
}

/// Live member fields, per (workspace, repo).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Live {
    pub pr: Option<PrSummary>,
    pub stats: Option<DiffStats>,
}

#[derive(Default)]
pub struct MemberState {
    live: Mutex<HashMap<(String, String), Live>>,
    /// Workspaces whose archive-on-merge decision is being made (a member
    /// PR seen merged while the decision refreshes the members starts no
    /// second one).
    deciding: Mutex<std::collections::HashSet<String>>,
}

/// Holds a workspace's archive-on-merge decision; released on drop.
pub struct Deciding<'a> {
    state: &'a MemberState,
    ws_id: String,
}

impl Drop for Deciding<'_> {
    fn drop(&mut self) {
        self.state
            .deciding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.ws_id);
    }
}

impl MemberState {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), Live>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, ws_id: &str, repo_id: &str) -> Live {
        self.lock()
            .get(&(ws_id.to_owned(), repo_id.to_owned()))
            .cloned()
            .unwrap_or_default()
    }

    /// Claims the archive-on-merge decision of `ws_id`; `None` while
    /// another one runs.
    pub fn begin_decision(&self, ws_id: &str) -> Option<Deciding<'_>> {
        let fresh = self
            .deciding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ws_id.to_owned());
        fresh.then(|| Deciding {
            state: self,
            ws_id: ws_id.to_owned(),
        })
    }

    /// Changes one member's live fields; true when they changed.
    pub fn update(&self, ws_id: &str, repo_id: &str, f: impl FnOnce(&mut Live)) -> bool {
        let mut m = self.lock();
        let e = m.entry((ws_id.to_owned(), repo_id.to_owned())).or_default();
        let before = e.clone();
        f(e);
        *e != before
    }
}

/// Whether a workspace is a project (multi-repo) workspace.
pub fn is_project(ws: &Workspace) -> bool {
    ws.members.as_ref().is_some_and(|m| !m.is_empty())
}

/// The primary worktree of a workspace: its first member's for a project
/// workspace, else the workspace path.
pub fn primary_path(ws: &Workspace) -> PathBuf {
    match ws.members.as_deref() {
        Some([first, ..]) => PathBuf::from(&first.path),
        _ => PathBuf::from(&ws.path),
    }
}

fn member_not_found(repo: &str) -> ApiError {
    ApiError::kinded(
        mx_proto::ErrorReason::NotFound,
        "member",
        format!("repository {repo} is not part of this workspace"),
    )
}

/// The view of `ws` for `repo` (pure).
pub fn view(d: &Daemon, ws: Workspace, repo: Option<&str>) -> ApiResult<Target> {
    let repo = repo.map(str::trim).filter(|r| !r.is_empty());
    let Some(members) = ws.members.clone().filter(|m| !m.is_empty()) else {
        if repo.is_some_and(|r| r != ws.repo_id) {
            return Err(member_not_found(repo.unwrap_or_default()));
        }
        let path = PathBuf::from(&ws.path);
        return Ok(Target {
            ws,
            path,
            member: None,
            project: false,
        });
    };
    let idx = match repo {
        None => 0,
        Some(r) => members
            .iter()
            .position(|m| m.repo_id == r)
            .ok_or_else(|| member_not_found(r))?,
    };
    let m = &members[idx];
    let mut v = ws;
    v.path = m.path.clone();
    v.repo_id = m.repo_id.clone();
    v.branch = m.branch.clone();
    v.target_branch = m
        .target_branch
        .clone()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| m.base_branch.clone());
    let member = (idx > 0).then(|| m.repo_id.clone());
    if member.is_some() {
        let live = d.m4.git.members.get(&v.id, &m.repo_id);
        v.pr = live.pr;
        v.stats = live.stats;
        v.pr_url = m.pr_url.clone();
        v.linked_pr = None;
    }
    Ok(Target {
        path: PathBuf::from(&m.path),
        ws: v,
        member,
        project: true,
    })
}

/// The workspace `id` as member `repo` sees it; its worktree must exist.
pub async fn target(d: &Arc<Daemon>, id: &str, repo: Option<&str>) -> ApiResult<Target> {
    let wid = id.to_owned();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    let t = view(d, ws, repo)?;
    if !t.path.is_dir() {
        return Err(ApiError::invalid_state("the workspace has no worktree"));
    }
    Ok(t)
}

/// [`target`] of a workspace that is not archived (most git methods).
pub async fn live(d: &Arc<Daemon>, id: &str, repo: Option<&str>) -> ApiResult<Target> {
    let wid = id.to_owned();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    if matches!(
        ws.state,
        WorkspaceState::Archived | WorkspaceState::Archiving
    ) {
        return Err(ApiError::invalid_state("the workspace is archived"));
    }
    let t = view(d, ws, repo)?;
    if !t.path.is_dir() {
        return Err(ApiError::invalid_state("the workspace has no worktree"));
    }
    Ok(t)
}

/// The `repoId` of raw params (`null`, absent and `""` are `None`).
pub fn repo_param(p: &Option<serde_json::Value>) -> Option<String> {
    p.as_ref()
        .and_then(|v| v.get("repoId"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// ---- live fields ----------------------------------------------------------------

/// Fills `Workspace.members[].pr` / `stats` (live). The primary member
/// shows the workspace's own PR and stats. Called wherever workspaces are
/// published (panel's `decorate`).
pub fn decorate(d: &Daemon, workspaces: &mut [Workspace]) {
    for ws in workspaces {
        let (pr, stats, id) = (ws.pr.clone(), ws.stats, ws.id.clone());
        let Some(members) = ws.members.as_mut() else {
            continue;
        };
        for (i, m) in members.iter_mut().enumerate() {
            if i == 0 {
                m.pr = pr.clone();
                m.stats = stats;
            } else {
                let live = d.m4.git.members.get(&id, &m.repo_id);
                m.pr = live.pr;
                m.stats = live.stats;
            }
        }
    }
}

/// Publishes a `state` upsert of one workspace with its live fields.
pub async fn publish(d: &Daemon, ws_id: &str) {
    let wid = ws_id.to_owned();
    let read = d
        .store
        .read_async(move |r| Ok((r.current_revision()?, r.find_workspace(&wid)?)))
        .await;
    let Ok((revision, Some(mut ws))) = read else {
        return;
    };
    crate::m3::panel::decorate(d, std::slice::from_mut(&mut ws));
    d.hub.publish(
        Topic::State,
        EventBody::Upsert {
            revision,
            repos: None,
            workspaces: Some(vec![ws]),
            sessions: None,
            settings: None,
            sections: None,
            projects: None,
        },
    );
}

/// Records a non-primary member's PR (the poller's or an action's answer).
/// Returns `(changed, became merged)`.
pub fn record_pr(d: &Daemon, ws_id: &str, repo: &str, summary: Option<PrSummary>) -> (bool, bool) {
    let mut merged = false;
    let changed = d.m4.git.members.update(ws_id, repo, |l| {
        let same = match (&l.pr, &summary) {
            (Some(a), Some(b)) => a.same_as(b),
            (None, None) => true,
            _ => false,
        };
        merged = summary.as_ref().is_some_and(|s| s.state == PrState::Merged)
            && l.pr.as_ref().is_none_or(|p| p.state != PrState::Merged);
        if !same {
            l.pr = summary;
        }
    });
    (changed, merged)
}

/// Stores a member's persisted `prUrl` (create / link / unlink).
pub async fn set_pr_url(
    d: &Arc<Daemon>,
    ws_id: &str,
    repo: &str,
    url: Option<String>,
) -> ApiResult<()> {
    let (wid, r) = (ws_id.to_owned(), repo.to_owned());
    let changed = d
        .store
        .write_async(move |w| {
            let ws = w.get_workspace(&wid)?;
            let Some(mut members) = ws.members.clone() else {
                return Ok(false);
            };
            let Some(m) = members.iter_mut().find(|m| m.repo_id == r) else {
                return Ok(false);
            };
            if m.pr_url == url {
                return Ok(false);
            }
            m.pr_url = url;
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    members: Some(Some(members)),
                    ..Default::default()
                },
            )?;
            Ok(true)
        })
        .await?;
    if changed {
        d.state_changed();
    }
    Ok(())
}

/// Refreshes the stats of every member of a project workspace (the
/// primary's become the workspace's stored stats). False for a workspace
/// that is not a project workspace (the caller does the M3 refresh).
pub async fn refresh_project_stats(d: &Daemon, ws_id: &str) -> bool {
    let wid = ws_id.to_owned();
    let Ok(ws) = d.store.read_async(move |r| r.get_workspace(&wid)).await else {
        return false;
    };
    if !is_project(&ws) {
        return false;
    }
    let members = ws.members.clone().unwrap_or_default();
    let mut live_changed = false;
    for (i, m) in members.iter().enumerate() {
        let path = PathBuf::from(&m.path);
        if !path.is_dir() {
            continue;
        }
        let target = m
            .target_branch
            .clone()
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| m.base_branch.clone());
        let stats = match blocking(move || mx_git::diff::branch_stats(&path, &target)).await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(workspace = %ws.id, repo = %m.repo_id, "member stats: {}", e.message());
                continue;
            }
        };
        if i == 0 {
            if ws.stats != Some(stats) {
                let wid = ws.id.clone();
                let ok = d
                    .store
                    .write_async(move |w| {
                        w.update_workspace(
                            &wid,
                            WorkspacePatch {
                                stats: Some(Some(stats)),
                                ..Default::default()
                            },
                        )
                    })
                    .await
                    .is_ok();
                if ok {
                    d.state_changed();
                }
            }
        } else {
            live_changed |=
                d.m4.git
                    .members
                    .update(&ws.id, &m.repo_id, |l| l.stats = Some(stats));
        }
    }
    if live_changed {
        publish(d, &ws.id).await;
    }
    true
}

/// The members of a project workspace to poll: `(key, worktree, branch)`
/// for every member but the primary (the poller handles the workspace
/// itself through its primary worktree).
pub fn secondary_members(ws: &Workspace) -> Vec<(String, String)> {
    ws.members
        .as_deref()
        .unwrap_or_default()
        .iter()
        .skip(1)
        .map(|m| (m.repo_id.clone(), m.path.clone()))
        .collect()
}

/// Watch targets of a workspace: `(key, worktree, branch)`.
pub fn watch_targets(ws: &Workspace) -> Vec<(String, String, String)> {
    match ws.members.as_deref() {
        Some(ms) if !ms.is_empty() => ms
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let k = key(&ws.id, (i > 0).then_some(m.repo_id.as_str()));
                (k, m.path.clone(), m.branch.clone())
            })
            .collect(),
        _ => vec![(ws.id.clone(), ws.path.clone(), ws.branch.clone())],
    }
}

/// Whether every member that has a PR has it merged (archive on merge of a
/// project workspace waits for all of them). A member whose PR is known
/// only by its stored `prUrl` (not polled since the daemon started) counts
/// as not merged.
pub fn all_member_prs_merged(d: &Daemon, ws: &Workspace) -> bool {
    let members = ws.members.as_deref().unwrap_or_default();
    members
        .iter()
        .skip(1)
        .all(|m| match d.m4.git.members.get(&ws.id, &m.repo_id).pr {
            Some(p) => p.state == PrState::Merged,
            None => m.pr_url.is_none(),
        })
}

/// Before archive-on-merge decides for a project workspace: asks GitHub
/// about every other member whose PR is not known to be merged (after a
/// restart the poller may not have reached them yet), then answers
/// [`all_member_prs_merged`] on the fresh state. A member that cannot be
/// read keeps what is known.
pub fn refresh_for_merge<'a>(
    d: &'a Arc<Daemon>,
    ws: &'a Workspace,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    // A named (boxed) future: the poller's recording spawns archive-on-merge,
    // which comes back here, and an `async fn` would make that a recursive
    // opaque type.
    Box::pin(async move {
        for (repo, _) in secondary_members(ws) {
            let known_merged =
                d.m4.git
                    .members
                    .get(&ws.id, &repo)
                    .pr
                    .is_some_and(|p| p.state == PrState::Merged);
            if known_merged {
                continue;
            }
            let Ok(t) = view(d, ws.clone(), Some(&repo)) else {
                continue;
            };
            if !t.path.is_dir() {
                continue;
            }
            if let Err(e) = crate::m2::prs::query_target(d, &t).await {
                tracing::info!(workspace = %ws.id, repo, "member PR before archive: {}", e.message());
            }
        }
        let wid = ws.id.clone();
        let Ok(fresh) = d.store.read_async(move |r| r.get_workspace(&wid)).await else {
            return false;
        };
        all_member_prs_merged(d, &fresh)
    })
}

// ---- unlinked member PRs ----------------------------------------------------------

/// The internal settings key remembering the PR number the user unlinked
/// from a member (branch matching skips it, also after a restart).
fn unlinked_key(ws_id: &str, repo: &str) -> String {
    format!("cache.git.memberUnlinked.{ws_id}.{repo}")
}

/// The PR number unlinked from member `repo` of `ws_id`.
pub async fn unlinked(d: &Daemon, ws_id: &str, repo: &str) -> Option<u64> {
    let key = unlinked_key(ws_id, repo);
    let raw = d
        .store
        .read_async(move |r| r.get_internal(&key))
        .await
        .ok()??;
    serde_json::from_str(&raw).ok()
}

/// Remembers (or forgets) the PR number unlinked from a member.
pub async fn set_unlinked(
    d: &Daemon,
    ws_id: &str,
    repo: &str,
    number: Option<u64>,
) -> ApiResult<()> {
    let key = unlinked_key(ws_id, repo);
    d.store
        .write_async(move |w| match number {
            Some(n) => w.put_internal(&key, &n.to_string()),
            None => w.delete_internal(&key),
        })
        .await?;
    Ok(())
}

// ---- "Part of a multi-repo change" --------------------------------------------

/// Markers of the managed block listing the sibling PRs of a project
/// workspace's member PRs.
pub const PROJECT_BLOCK_START: &str = "<!-- multiplex-project -->";
pub const PROJECT_BLOCK_END: &str = "<!-- /multiplex-project -->";

/// The block for the PR of `this` among `prs` (`(dir, url)` per member PR,
/// in project order). `None` when there is no sibling.
pub fn project_block(this: &str, prs: &[(String, String)]) -> Option<String> {
    let siblings: Vec<String> = prs
        .iter()
        .filter(|(_, url)| url != this)
        .map(|(dir, url)| format!("[{dir}]({url})"))
        .collect();
    if siblings.is_empty() {
        return None;
    }
    Some(format!(
        "Part of a multi-repo change: {}",
        siblings.join(", ")
    ))
}

/// After a member PR was created (or found): every member PR's body gets
/// the "Part of a multi-repo change" line naming its siblings. Best effort.
pub async fn update_project_bodies(d: &Arc<Daemon>, ws_id: &str) {
    let wid = ws_id.to_owned();
    let Ok(ws) = d.store.read_async(move |r| r.get_workspace(&wid)).await else {
        return;
    };
    let Some(members) = ws.members.clone().filter(|m| m.len() > 1) else {
        return;
    };
    // (dir, url, number, worktree)
    let mut prs: Vec<(String, String, u64, PathBuf)> = Vec::new();
    for (i, m) in members.iter().enumerate() {
        let pr = if i == 0 {
            ws.pr.clone()
        } else {
            d.m4.git.members.get(&ws.id, &m.repo_id).pr
        };
        if let Some(p) = pr.filter(|p| matches!(p.state, PrState::Open | PrState::Draft)) {
            prs.push((
                m.dir.clone(),
                p.url.clone(),
                p.number,
                PathBuf::from(&m.path),
            ));
        }
    }
    if prs.len() < 2 {
        return;
    }
    let list: Vec<(String, String)> = prs
        .iter()
        .map(|(d, u, _, _)| (d.clone(), u.clone()))
        .collect();
    let gh = crate::m2::gh_config(d).await;
    for (_, url, number, path) in prs {
        let Some(block) = project_block(&url, &list) else {
            continue;
        };
        let (gh, path2) = (gh.clone(), path.clone());
        let r = blocking(move || -> mx_git::Result<()> {
            let body = super::block::pr_body(&path2, number, &gh)?;
            let next = super::block::upsert(&body, PROJECT_BLOCK_START, PROJECT_BLOCK_END, &block);
            if next != body {
                mx_git::gh::pr_edit(&path2, number, None, Some(&next), None, &gh)?;
            }
            Ok(())
        })
        .await;
        if let Err(e) = r {
            tracing::info!(workspace = %ws.id, pr = number, "multi-repo PR body: {}", e.message());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(key("w", None), "w");
        assert_eq!(key("w", Some("r")), "w#r");
        assert_eq!(split_key("w#r"), ("w", Some("r")));
        assert_eq!(split_key("w"), ("w", None));
    }

    #[test]
    fn project_blocks() {
        let prs = vec![
            ("api".to_owned(), "https://g/o/api/pull/1".to_owned()),
            ("web".to_owned(), "https://g/o/web/pull/2".to_owned()),
        ];
        assert_eq!(
            project_block("https://g/o/api/pull/1", &prs).as_deref(),
            Some("Part of a multi-repo change: [web](https://g/o/web/pull/2)")
        );
        assert_eq!(project_block("x", &prs[..0]), None);
        assert_eq!(project_block("https://g/o/api/pull/1", &prs[..1]), None);
    }
}
