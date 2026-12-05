//! Lifecycle, M4 (m4-plan §3.2 multi-repo, protocols §6.4.1; owner:
//! lifecycle): multi-repo projects and project workspaces, and the checks
//! of the `stack` source.
//!
//! - [`projects`]: `project.*` (list, create, update, delete,
//!   effectiveSettings) and the merged settings of a project;
//! - [`project_ws`]: project workspaces: one worktree per member under one
//!   folder, created, set up, archived, restored and deleted together;
//! - the m4-plan §4.5 functions [`members`], [`member_path`] and
//!   [`checkpoint_roots`] (callers: git, chat, panel).

pub mod project_ws;
pub mod projects;

use std::path::PathBuf;
use std::sync::Arc;

use mx_proto::m4::lifecycle::{ProjectCreateParams, ProjectUpdateParams};
use mx_proto::{ErrorObject, ErrorReason, Repo, Workspace, WorkspaceMember, WorkspaceState};
use mx_store::Queries;
use serde_json::{Value, json};

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Lifecycle's M4 daemon-wide state.
#[derive(Default)]
pub struct State {}

/// How deep a stack may be (protocols §6.4.2): the chain of
/// `stackParentId`s, the new workspace included.
pub const MAX_STACK_DEPTH: usize = 8;

macro_rules! call {
    ($p:expr, |$x:ident: $t:ty| $body:expr) => {
        match params::<$t>($p) {
            Ok($x) => $body.await.and_then(to_value),
            Err(e) => Err(e),
        }
    };
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    use mx_proto::local::IdParams;
    Some(match method {
        "project.list" => projects::list(d).await.and_then(to_value),
        "project.create" => call!(p, |x: ProjectCreateParams| projects::create(d, x)),
        "project.update" => call!(p, |x: ProjectUpdateParams| projects::update(d, x)),
        "project.delete" => call!(p, |x: IdParams| async move {
            projects::delete(d, &x.id).await.map(|()| json!({}))
        }),
        "project.effectiveSettings" => {
            call!(p, |x: IdParams| projects::effective_settings_for(d, &x.id))
        }
        _ => return None,
    })
}

/// `projects` (project.*, `workspace.create {projectId}`,
/// `Workspace.members`) and `stackSource` (`source: {kind: "stack"}`).
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![
        mx_proto::features::m4::PROJECTS,
        mx_proto::features::m4::STACK_SOURCE,
    ]
}

pub fn start(_d: &Arc<Daemon>) {}

pub async fn shutdown(_d: &Arc<Daemon>) {}

/// `-32602` with `data.kind` (the M4 lifecycle parameter refusals:
/// `tooFewRepos`, `projectSource`, `otherRepo`).
pub fn invalid_params_kinded(kind: &str, message: impl Into<String>) -> ApiError {
    let mut e = ErrorObject::invalid_params(message);
    e.data = Some(json!({ "kind": kind }));
    ApiError(e)
}

// ---- m4-plan §4.5 (callers: git, chat, panel) ------------------------------------

/// The members of a project workspace, in project order (empty for a
/// single-repo workspace).
pub fn members(_d: &Daemon, ws: &Workspace) -> Vec<WorkspaceMember> {
    ws.members.clone().unwrap_or_default()
}

/// The worktree of `repo_id` in a workspace. `None` is the primary: the
/// workspace path for a single-repo workspace, the first member's worktree
/// for a project workspace. `NOT_FOUND` `kind: "member"` for a repository
/// that is not part of the workspace.
pub fn member_path(d: &Daemon, ws_id: &str, repo_id: Option<&str>) -> ApiResult<PathBuf> {
    let ws = d.store.read(|r| r.get_workspace(ws_id))?;
    member_path_of(&ws, repo_id)
}

/// [`member_path`] on a loaded workspace.
pub fn member_path_of(ws: &Workspace, repo_id: Option<&str>) -> ApiResult<PathBuf> {
    let members = ws.members.as_deref().unwrap_or_default();
    if members.is_empty() {
        return match repo_id {
            None => Ok(PathBuf::from(&ws.path)),
            Some(r) if r == ws.repo_id => Ok(PathBuf::from(&ws.path)),
            Some(r) => Err(not_a_member(r)),
        };
    }
    let wanted = repo_id.unwrap_or(&ws.repo_id);
    members
        .iter()
        .find(|m| m.repo_id == wanted)
        .map(|m| PathBuf::from(&m.path))
        .ok_or_else(|| not_a_member(wanted))
}

fn not_a_member(repo_id: &str) -> ApiError {
    ApiError::kinded(
        ErrorReason::NotFound,
        "member",
        format!("repository {repo_id} is not part of this workspace"),
    )
}

/// Where turn checkpoints are taken: `(member repo id, worktree)` for each
/// member of a project workspace, in project order; one root (`None`, the
/// workspace path) for a single-repo workspace.
pub fn checkpoint_roots(_d: &Daemon, ws: &Workspace) -> Vec<(Option<String>, PathBuf)> {
    match ws.members.as_deref() {
        Some(ms) if !ms.is_empty() => ms
            .iter()
            .map(|m| (Some(m.repo_id.clone()), PathBuf::from(&m.path)))
            .collect(),
        _ => vec![(None, PathBuf::from(&ws.path))],
    }
}

/// Archive on merge of a project workspace (§6.4.1 "all on"): on only when
/// every member repository has it on (its own setting, else the user's
/// default). `None` for a single-repo workspace (the caller's M3 rule).
/// Caller: git's archive-on-merge decision.
pub fn project_archive_on_merge(d: &Daemon, ws: &Workspace, default_on: bool) -> Option<bool> {
    let members = ws.members.as_deref().filter(|m| !m.is_empty())?;
    let ids: Vec<String> = members.iter().map(|m| m.repo_id.clone()).collect();
    let repos = d
        .store
        .read(move |r| {
            ids.iter()
                .map(|id| r.get_repo(id))
                .collect::<mx_store::Result<Vec<_>>>()
        })
        // A member repository that is gone can't be archived on merge.
        .ok()?;
    Some(projects::archive_on_merge(&repos, default_on))
}

// ---- stack source (§6.4.1, §6.4.2) -------------------------------------------------

/// Checks the parent of a `stack` source and returns it: it exists, is not
/// archived (`INVALID_STATE` `parentArchived`), belongs to `repo`
/// (`-32602` `otherRepo`), is not a project workspace (`-32602`
/// `projectSource`), its chain has no cycle (`INVALID_STATE` `cycle`) and
/// the new workspace keeps the stack at most [`MAX_STACK_DEPTH`] deep
/// (`INVALID_STATE` `stackDepth`).
pub async fn stack_parent(d: &Daemon, repo: &Repo, parent_id: &str) -> ApiResult<Workspace> {
    let pid = parent_id.to_owned();
    let chain = d
        .store
        .read_async(move |r| {
            let mut chain = vec![r.get_workspace(&pid)?];
            // Walk up until the root (or a loop, or past the depth limit).
            while chain.len() <= MAX_STACK_DEPTH + 1 {
                let Some(next) = chain.last().and_then(|w| w.stack_parent_id.clone()) else {
                    break;
                };
                if chain.iter().any(|w| w.id == next) {
                    chain.push(r.get_workspace(&next)?);
                    break;
                }
                match r.get_workspace(&next) {
                    Ok(w) => chain.push(w),
                    // A parent deleted meanwhile ends the chain.
                    Err(mx_store::StoreError::NotFound { .. }) => break,
                    Err(e) => return Err(e),
                }
            }
            Ok(chain)
        })
        .await?;
    check_stack_chain(&chain, &repo.id)?;
    Ok(chain[0].clone())
}

/// The pure part of [`stack_parent`]: `chain[0]` is the parent, then its
/// ancestors in order.
pub fn check_stack_chain(chain: &[Workspace], repo_id: &str) -> ApiResult<()> {
    let parent = &chain[0];
    if matches!(
        parent.state,
        WorkspaceState::Archived | WorkspaceState::Archiving
    ) {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "parentArchived",
            format!("{} is archived; restore it to stack on it", parent.title),
        ));
    }
    if parent.project_id.is_some() {
        return Err(invalid_params_kinded(
            "projectSource",
            "stacks are single-repository: a multi-repo workspace can't be stacked on",
        ));
    }
    if parent.repo_id != repo_id {
        return Err(invalid_params_kinded(
            "otherRepo",
            format!("{} belongs to another repository", parent.title),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for w in chain {
        if !seen.insert(w.id.as_str()) {
            return Err(ApiError::kinded(
                ErrorReason::InvalidState,
                "cycle",
                "the stack of that workspace loops back on itself",
            ));
        }
    }
    if chain.len() >= MAX_STACK_DEPTH {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "stackDepth",
            format!("a stack holds at most {MAX_STACK_DEPTH} workspaces"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(id: &str, parent: Option<&str>) -> Workspace {
        let mut w: Workspace = serde_json::from_value(json!({
            "id": id, "repoId": "r1", "number": 1, "dirName": id, "title": id,
            "branch": format!("b-{id}"), "targetBranch": "main", "baseCommit": "",
            "path": format!("/w/{id}"), "portBase": 55000, "state": "ready",
            "createdAt": 0, "updatedAt": 0, "revision": 1
        }))
        .unwrap();
        w.stack_parent_id = parent.map(str::to_owned);
        w
    }

    fn kind(e: &ApiError) -> Option<&str> {
        e.0.data
            .as_ref()
            .and_then(|d| d.get("kind"))
            .and_then(|k| k.as_str())
    }

    #[test]
    fn stack_chain_rules() {
        assert!(check_stack_chain(&[ws("a", None)], "r1").is_ok());
        let e = check_stack_chain(&[ws("a", None)], "r2").unwrap_err();
        assert_eq!(e.0.code, -32602);
        assert_eq!(kind(&e), Some("otherRepo"));
        let mut archived = ws("a", None);
        archived.state = WorkspaceState::Archived;
        let e = check_stack_chain(&[archived], "r1").unwrap_err();
        assert_eq!(kind(&e), Some("parentArchived"));
        let mut project = ws("a", None);
        project.project_id = Some("p".into());
        let e = check_stack_chain(&[project], "r1").unwrap_err();
        assert_eq!(kind(&e), Some("projectSource"));
        let looped = [ws("a", Some("b")), ws("b", Some("a")), ws("a", Some("b"))];
        assert_eq!(
            kind(&check_stack_chain(&looped, "r1").unwrap_err()),
            Some("cycle")
        );
        // 7 deep + the new one = 8: allowed; 8 deep is full.
        let seven: Vec<_> = (0..7).map(|i| ws(&format!("w{i}"), None)).collect();
        assert!(check_stack_chain(&seven, "r1").is_ok());
        let eight: Vec<_> = (0..8).map(|i| ws(&format!("w{i}"), None)).collect();
        assert_eq!(
            kind(&check_stack_chain(&eight, "r1").unwrap_err()),
            Some("stackDepth")
        );
    }

    #[test]
    fn member_paths_and_roots() {
        let mut w = ws("a", None);
        assert_eq!(member_path_of(&w, None).unwrap(), PathBuf::from("/w/a"));
        assert_eq!(
            member_path_of(&w, Some("r1")).unwrap(),
            PathBuf::from("/w/a")
        );
        assert_eq!(
            kind(&member_path_of(&w, Some("r9")).unwrap_err()),
            Some("member")
        );
        let m = |repo: &str, dir: &str| WorkspaceMember {
            repo_id: repo.into(),
            path: format!("/w/a/{dir}"),
            dir: dir.into(),
            branch: "b".into(),
            base_branch: "main".into(),
            target_branch: None,
            state: Default::default(),
            error: None,
            pr_url: None,
            pr: None,
            stats: None,
        };
        w.members = Some(vec![m("r1", "api"), m("r2", "web")]);
        assert_eq!(member_path_of(&w, None).unwrap(), PathBuf::from("/w/a/api"));
        assert_eq!(
            member_path_of(&w, Some("r2")).unwrap(),
            PathBuf::from("/w/a/web")
        );
        let d_roots: Vec<_> = match w.members.as_deref() {
            Some(ms) => ms.iter().map(|m| m.repo_id.clone()).collect(),
            None => vec![],
        };
        assert_eq!(d_roots, vec!["r1", "r2"]);
    }
}
