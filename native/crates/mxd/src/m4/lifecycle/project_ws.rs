//! Project (multi-repo) workspaces (protocols §6.4.1).
//!
//! Layout: the workspace folder `<root>/<project-slug>/<city>/` is created
//! first and holds `.multiplex/` (scratch, plans, attachments) and nothing
//! else of ours; each member repository gets a worktree in
//! `<folder>/<dir>/`, all on one branch name. `Workspace.path` is the
//! folder, `Workspace.repoId` the primary (first) repository, and
//! `Workspace.members` tracks each worktree (`creating` → `ready` /
//! `failed`).
//!
//! The phases mirror a single-repo create (`crate::workspace`): the fetch
//! and the worktrees ([`add_worktrees`]), files to copy ([`copy_files`]),
//! setup (one run over every member: [`compose_script`]), the first task.
//! Archive, restore and delete cover every member.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mx_proto::local::WorkspaceCreateParams;
use mx_proto::m3::lifecycle::{
    FetchOutcome, WorkspaceIntro, WorkspaceSource, WorkspaceSourceInput,
};
use mx_proto::m4::{IntroMember, MemberState, WorkspaceMember};
use mx_proto::{ErrorData, ErrorReason, Repo, Workspace, WorkspaceState};
use mx_store::{NewWorkspace, Queries, WorkspacePatch};

use super::invalid_params_kinded;
use super::projects;
use crate::daemon::{Daemon, WorkspaceGuard};
use crate::error::{ApiError, ApiResult, blocking};
use crate::m3::lifecycle::create as lc_create;
use crate::workspace::{Failure, Lifecycle, step};
use crate::{naming, paths};

/// The project folder of a project's workspaces: `<root>/<slug>`.
pub fn project_slug(name: &str, id: &str) -> String {
    let mut slug = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_end_matches('-').chars().take(60).collect();
    if slug.is_empty() {
        format!("project-{}", id.chars().take(8).collect::<String>())
    } else {
        slug
    }
}

/// `workspace.create {projectId}`: validates, names and records the
/// workspace (`initializing`, every member `creating`) and returns it with
/// its claim; the caller runs the phases.
pub async fn create(
    d: &Arc<Daemon>,
    p: WorkspaceCreateParams,
) -> ApiResult<(Workspace, WorkspaceGuard)> {
    let project_id = p.project_id.clone().unwrap_or_default();
    if !p.repo_id.trim().is_empty() {
        return Err(ApiError::invalid_params(
            "repoId and projectId are exclusive: give one",
        ));
    }
    if !matches!(p.source, None | Some(WorkspaceSourceInput::New)) {
        return Err(invalid_params_kinded(
            "projectSource",
            "multi-repo workspaces start from each repository's default branch; \
             branches, pull requests, issues and forks are single-repository",
        ));
    }
    let root_lock =
        d.m3.lifecycle
            .root_move
            .clone()
            .try_read_owned()
            .map_err(|_| {
                ApiError::invalid_state(
                    "the workspaces folder is being moved; try again when it's done",
                )
            })?;
    let (project, repos) = projects::load(d, &project_id).await?;
    if repos.len() < 2 {
        return Err(invalid_params_kinded(
            "tooFewRepos",
            "this project has fewer than two repositories left; add one in its settings",
        ));
    }
    let primary = repos[0].clone();
    // Branch naming and the row insert are serialized with every member
    // repository's creates (locks taken in id order: no deadlock).
    let mut lock_ids: Vec<String> = repos.iter().map(|r| r.id.clone()).collect();
    lock_ids.sort();
    let locks: Vec<_> = lock_ids
        .iter()
        .map(|id| d.m3.lifecycle.repo_lock(id))
        .collect();
    let mut guards = Vec::new();
    for l in &locks {
        guards.push(l.lock().await);
    }
    let (existing, settings) = d
        .store
        .read_async(move |r| Ok((r.list_workspaces(None)?, r.get_settings()?)))
        .await?;
    let root = paths::workspaces_root(&settings.workspaces_root)
        .map_err(|e| ApiError::invalid_state(format!("workspaces root unusable: {e}")))?;
    let project_dir = root.join(paths::safe_segment(&project_slug(
        &project.name,
        &project.id,
    )));
    std::fs::create_dir_all(&project_dir)?;
    let dir_name = naming::pick_dir_name(&taken_dir_names(&existing, &project_dir));
    let folder = project_dir.join(&dir_name);
    if !paths::is_inside(&root, &folder) {
        return Err(ApiError::invalid_state(format!(
            "{} is outside the workspaces root",
            folder.display()
        )));
    }
    let prefix = lc_create::branch_prefix(d, &primary, &settings).await;
    let dirs = projects::member_dirs(&repos);
    let member_repo_ids: HashSet<&str> = repos.iter().map(|r| r.id.as_str()).collect();
    let live: HashSet<String> = existing
        .iter()
        .filter(|w| w.state != WorkspaceState::Archived)
        .filter(|w| {
            member_repo_ids.contains(w.repo_id.as_str())
                || w.members
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|m| member_repo_ids.contains(m.repo_id.as_str()))
        })
        .map(|w| w.branch.clone())
        .collect();
    let repos2 = repos.clone();
    let base_name = format!("{prefix}{dir_name}");
    let (branch, bases) = blocking(move || -> ApiResult<_> {
        let mut err = None;
        let branch = naming::dedupe(&base_name, |b| {
            live.contains(b)
                || repos2.iter().any(
                    |r| match mx_git::repo::branch_exists(Path::new(&r.path), b) {
                        Ok(p) => p.local || p.remote,
                        Err(e) => {
                            err = Some(e);
                            false
                        }
                    },
                )
        });
        if let Some(e) = err {
            return Err(ApiError::from(e));
        }
        for r in &repos2 {
            mx_git::repo::validate_branch_name(Path::new(&r.path), &branch)?;
        }
        let bases = repos2
            .iter()
            .map(member_base)
            .collect::<ApiResult<Vec<_>>>()?;
        Ok((branch, bases))
    })
    .await?;
    let members: Vec<WorkspaceMember> = repos
        .iter()
        .zip(&dirs)
        .map(|(r, dir)| WorkspaceMember {
            repo_id: r.id.clone(),
            path: folder.join(dir).to_string_lossy().into_owned(),
            dir: dir.clone(),
            branch: branch.clone(),
            base_branch: r.default_branch.clone(),
            target_branch: Some(r.default_branch.clone()),
            state: MemberState::Creating,
            error: None,
            pr_url: None,
            pr: None,
            stats: None,
        })
        .collect();
    let intro_members: Vec<IntroMember> = repos
        .iter()
        .zip(&dirs)
        .zip(&bases)
        .map(|((r, dir), (_, label))| IntroMember {
            repo_id: r.id.clone(),
            dir: dir.clone(),
            branched_from: label.clone(),
            copied_files: 0,
        })
        .collect();
    let user_task = p.task.clone().filter(|t| !t.trim().is_empty());
    let title = p
        .title
        .as_deref()
        .and_then(naming::clean_title)
        .or_else(|| user_task.as_deref().and_then(naming::title_from_task))
        .unwrap_or_else(|| naming::display_city(&dir_name));
    let fetch = p.fetch != Some(false);
    let lifecycle = Lifecycle {
        step: step::CREATED.to_owned(),
        task: user_task,
        permission_mode: p.permission_mode,
        model: p.model.clone().filter(|m| !m.is_empty()),
        effort: p.effort.or(settings.default_effort),
        drafts: p.attachments.clone().unwrap_or_default(),
        agent: p.agent.clone().filter(|a| !a.is_claude()),
        pending: fetch.then(|| lc_create::Pending {
            fetch: true,
            rebase: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let new = NewWorkspace {
        id: None,
        repo_id: primary.id.clone(),
        dir_name,
        title,
        branch,
        target_branch: primary.default_branch.clone(),
        base_commit: bases[0].0.clone(),
        path: folder.to_string_lossy().into_owned(),
        state: WorkspaceState::Initializing,
        lifecycle_step: Some(lifecycle.encode()),
        source: Some(WorkspaceSource::New),
        intro: Some(WorkspaceIntro {
            branched_from: bases[0].1.clone(),
            created_branch: true,
            copied_files: 0,
            fetch: if fetch {
                FetchOutcome::Pending
            } else {
                FetchOutcome::Skipped
            },
            members: Some(intro_members),
        }),
        setup: None,
        // The shared branch keeps its name: auto-rename is per repository.
        branch_named: true,
        section_id: p.section_id.clone().filter(|s| !s.is_empty()),
        linked_pr: None,
        project_id: Some(project.id.clone()),
        members: Some(members),
        stack_parent_id: None,
    };
    let ws = d
        .store
        .write_async(move |w| w.create_workspace(new))
        .await?;
    drop(guards);
    d.state_changed();
    let guard = d.claim_workspace(&ws.id)?;
    drop(root_lock);
    Ok((ws, guard))
}

/// A member's base: its default branch on its own remote (or locally),
/// as `(commit, label)` with the label remote-qualified when it matches.
fn member_base(r: &Repo) -> ApiResult<(String, String)> {
    let rp = Path::new(&r.path);
    let rev = mx_git::repo::target_rev_on(rp, &r.remote, &r.default_branch).map_err(|e| {
        ApiError::not_found(format!(
            "the default branch {} of {} was not found: {e}",
            r.default_branch, r.name
        ))
    })?;
    let commit = mx_git::repo::resolve_commit(rp, &rev).map_err(|_| {
        ApiError::not_found(format!(
            "the default branch {} of {} was not found",
            r.default_branch, r.name
        ))
    })?;
    let label = lc_create::base_label(&lc_create::remote_qualified(
        rp,
        &r.remote,
        &r.default_branch,
        &rev,
        &commit,
    ));
    Ok((commit, label))
}

/// Folder names a new workspace of this project must not use.
fn taken_dir_names(existing: &[Workspace], project_dir: &Path) -> HashSet<String> {
    let mut taken: HashSet<String> = existing
        .iter()
        .filter(|w| Path::new(&w.path).parent() == Some(project_dir))
        .map(|w| w.dir_name.clone())
        .collect();
    if let Ok(entries) = std::fs::read_dir(project_dir) {
        for e in entries.flatten() {
            taken.insert(e.file_name().to_string_lossy().into_owned());
        }
    }
    taken
}

/// The member repositories of a project workspace, in member order (from
/// `Workspace.members`, so a project edited later doesn't change it).
pub async fn member_repos(d: &Daemon, ws: &Workspace) -> ApiResult<Vec<(WorkspaceMember, Repo)>> {
    let members = ws.members.clone().unwrap_or_default();
    d.store
        .read_async(move |r| {
            members
                .into_iter()
                .map(|m| {
                    let repo = r.get_repo(&m.repo_id)?;
                    Ok((m, repo))
                })
                .collect::<mx_store::Result<Vec<_>>>()
        })
        .await
        .map_err(ApiError::from)
}

/// [`member_repos`] for archive and delete: a member whose repository was
/// removed meanwhile is `None` (its git cleanup is skipped and its worktree
/// folder is removed by path), so such a workspace can still be archived
/// or deleted.
pub async fn member_repos_lenient(
    d: &Daemon,
    ws: &Workspace,
) -> ApiResult<Vec<(WorkspaceMember, Option<Repo>)>> {
    let members = ws.members.clone().unwrap_or_default();
    d.store
        .read_async(move |r| {
            members
                .into_iter()
                .map(|m| match r.get_repo(&m.repo_id) {
                    Ok(repo) => Ok((m, Some(repo))),
                    Err(mx_store::StoreError::NotFound { .. }) => Ok((m, None)),
                    Err(e) => Err(e),
                })
                .collect::<mx_store::Result<Vec<_>>>()
        })
        .await
        .map_err(ApiError::from)
}

/// Removes the worktree of a member whose repository is gone: only the
/// folder (deletion safety first; `known` are the surviving repositories'
/// checkouts, none of which it may be or contain).
fn remove_orphan_member(root: &Path, known: &[PathBuf], p: &Path, dir: &str) -> ApiResult<()> {
    if std::fs::symlink_metadata(p).is_err() {
        return Ok(());
    }
    let guard = known.first().cloned().unwrap_or_else(|| root.to_path_buf());
    for main in known.iter().chain(std::iter::once(&guard)) {
        paths::check_deletable(root, main, p).map_err(|msg| {
            ApiError::invalid_state(format!("refusing to delete the {dir} worktree: {msg}"))
        })?;
    }
    std::fs::remove_dir_all(p)?;
    Ok(())
}

/// Updates the members of a workspace inside one write (read, change,
/// write), so concurrent member updates are never lost.
async fn update_members(
    d: &Daemon,
    id: &str,
    f: impl FnOnce(&mut Vec<WorkspaceMember>, &mut Option<WorkspaceIntro>) + Send + 'static,
) -> ApiResult<Workspace> {
    let id = id.to_owned();
    let ws = d
        .store
        .write_async(move |w| {
            let cur = w.get_workspace(&id)?;
            let mut members = cur.members.clone().unwrap_or_default();
            let mut intro = cur.intro.clone();
            f(&mut members, &mut intro);
            w.update_workspace(
                &id,
                WorkspacePatch {
                    members: Some(Some(
                        members.iter().map(WorkspaceMember::persisted).collect(),
                    )),
                    intro: (intro != cur.intro).then_some(intro),
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(ws)
}

fn set_member(
    members: &mut [WorkspaceMember],
    repo_id: &str,
    state: MemberState,
    error: Option<String>,
) {
    if let Some(m) = members.iter_mut().find(|m| m.repo_id == repo_id) {
        m.state = state;
        m.error = error;
    }
}

/// The worktree phase of a project workspace: the fetch of every member
/// (`intro.fetch` is `pending` until it ends), then the folder, its
/// `.multiplex/`, and each member's worktree on the shared branch. A member
/// that fails fails the workspace (phase `worktree`, a typed error naming
/// the member) after the other members' new worktrees are removed again.
pub(crate) async fn add_worktrees(d: &Arc<Daemon>, id: &str) -> Result<(), Failure> {
    let (ws, _, mut lc) = crate::workspace::load(d, id).await?;
    let pairs = member_repos(d, &ws).await?;
    // Each member's base commit when the fetch gave a fresh one.
    let mut fresh: Vec<Option<String>> = vec![None; pairs.len()];
    if let Some(pending) = lc.pending.clone() {
        if pending.fetch {
            let outcomes = futures_util::future::join_all(
                pairs.iter().map(|(_, r)| lc_create::fetch_remote(d, r)),
            )
            .await;
            let outcome = combined_fetch(&outcomes);
            if outcome == FetchOutcome::Failed {
                crate::m3::toast::warning(d, lc_create::FETCH_FAILED_TOAST, Some(&ws.id));
            }
            // Bases from the freshly fetched default branches.
            let repos: Vec<Repo> = pairs.iter().map(|(_, r)| r.clone()).collect();
            let bases = blocking(move || {
                Ok::<_, ApiError>(
                    repos
                        .iter()
                        .map(|r| member_base(r).ok())
                        .collect::<Vec<_>>(),
                )
            })
            .await?;
            let primary_base = bases.first().cloned().flatten();
            let labels: Vec<(String, Option<String>)> = pairs
                .iter()
                .zip(&bases)
                .map(|((m, _), b)| (m.repo_id.clone(), b.as_ref().map(|b| b.1.clone())))
                .collect();
            update_members(d, id, move |_, intro| {
                if let Some(i) = intro.as_mut() {
                    i.fetch = outcome;
                    if let Some((_, l)) = &primary_base {
                        i.branched_from = l.clone();
                    }
                    for im in i.members.iter_mut().flatten() {
                        if let Some((_, Some(l))) = labels.iter().find(|(r, _)| *r == im.repo_id) {
                            im.branched_from = l.clone();
                        }
                    }
                }
            })
            .await?;
            if let Some((commit, _)) = bases.first().cloned().flatten() {
                crate::workspace::patch(
                    d,
                    id,
                    WorkspacePatch {
                        base_commit: Some(commit),
                        ..Default::default()
                    },
                )
                .await?;
            }
            lc.pending = None;
            crate::workspace::patch(
                d,
                id,
                WorkspacePatch {
                    lifecycle_step: Some(Some(lc.encode())),
                    ..Default::default()
                },
            )
            .await?;
            fresh = bases.into_iter().map(|b| b.map(|b| b.0)).collect();
        } else {
            lc.pending = None;
        }
    }
    let folder = PathBuf::from(&ws.path);
    std::fs::create_dir_all(&folder).map_err(ApiError::from)?;
    crate::workspace::seed_scratch(&folder).map_err(ApiError::from)?;
    let mut created: Vec<(PathBuf, PathBuf, String, bool)> = Vec::new();
    for ((m, repo), base) in pairs.iter().zip(fresh) {
        let (rp, path, branch) = (
            PathBuf::from(&repo.path),
            PathBuf::from(&m.path),
            m.branch.clone(),
        );
        let repo2 = repo.clone();
        let (rp2, path2, branch2, push_auto) = (
            rp.clone(),
            path.clone(),
            branch.clone(),
            repo.settings.push_auto_setup_remote,
        );
        let r = blocking(move || -> ApiResult<Option<bool>> {
            let present = mx_git::worktree::list_worktrees(&rp2)?
                .into_iter()
                .any(|w| {
                    crate::workspace::same_path(&w.path, &path2)
                        && w.branch.as_deref().is_some_and(|b| b.ends_with(&branch2))
                });
            if present {
                return Ok(None);
            }
            let created_branch = if mx_git::repo::local_branch_exists(&rp2, &branch2)? {
                mx_git::worktree::add_worktree_for_branch(&rp2, &path2, &branch2)?;
                false
            } else {
                let base = match base {
                    Some(b) => b,
                    None => member_base(&repo2)?.0,
                };
                mx_git::worktree::add_worktree(&rp2, &path2, &branch2, &base)?;
                true
            };
            if push_auto {
                let _ = mx_git::cmd::Cmd::git(&path2)
                    .args(["config", "extensions.worktreeConfig", "true"])
                    .run();
                let _ = mx_git::cmd::Cmd::git(&path2)
                    .args(["config", "--worktree", "push.autoSetupRemote", "true"])
                    .run();
            }
            Ok(Some(created_branch))
        })
        .await;
        match r {
            Ok(added) => {
                if let Some(created_branch) = added {
                    created.push((rp, path, branch, created_branch));
                }
                let rid = m.repo_id.clone();
                update_members(d, id, move |ms, _| {
                    set_member(ms, &rid, MemberState::Ready, None)
                })
                .await?;
            }
            Err(e) => {
                let msg = format!("{}: {}", m.dir, e.message());
                let rid = m.repo_id.clone();
                let err = e.message().to_owned();
                // Clean the other members up: this attempt's worktrees and
                // the branches it created.
                let undo = std::mem::take(&mut created);
                let _ = blocking(move || {
                    for (rp, path, branch, created_branch) in undo {
                        if let Err(e) = mx_git::worktree::remove_worktree(&rp, &path) {
                            tracing::warn!("cleanup of {}: {e}", path.display());
                        }
                        if created_branch {
                            let _ = mx_git::worktree::delete_branch(&rp, &branch, true);
                        }
                    }
                    Ok::<_, ApiError>(())
                })
                .await;
                update_members(d, id, move |ms, _| {
                    for m in ms.iter_mut() {
                        if m.repo_id == rid {
                            m.state = MemberState::Failed;
                            m.error = Some(err.clone());
                        } else {
                            m.state = MemberState::Creating;
                            m.error = None;
                        }
                    }
                })
                .await?;
                return Err(Failure {
                    code: e
                        .reason()
                        .map(|r| r.as_str().to_owned())
                        .unwrap_or_else(|| "INTERNAL".to_owned()),
                    message: msg,
                });
            }
        }
    }
    crate::workspace::patch(
        d,
        id,
        WorkspacePatch {
            lifecycle_step: Some(Some(lc.with_step(step::WORKTREE_ADDED).encode())),
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// One `intro.fetch` for every member: failed if any failed, ok if any
/// fetched, else skipped.
pub fn combined_fetch(outcomes: &[FetchOutcome]) -> FetchOutcome {
    if outcomes.contains(&FetchOutcome::Failed) {
        FetchOutcome::Failed
    } else if outcomes.contains(&FetchOutcome::Ok) {
        FetchOutcome::Ok
    } else {
        FetchOutcome::Skipped
    }
}

/// Files to copy, per member (each repo's own globs from its main checkout
/// into its worktree); draft attachments move into the folder's
/// `.multiplex/attachments/`.
pub(crate) async fn copy_files(d: &Daemon, id: &str) -> Result<(), Failure> {
    let (ws, _, mut lc) = crate::workspace::load(d, id).await?;
    let pairs = member_repos(d, &ws).await?;
    let mut counts: Vec<(String, u32)> = Vec::new();
    for (m, repo) in &pairs {
        let (main, dest) = (PathBuf::from(&repo.path), PathBuf::from(&m.path));
        let globs = repo.settings.files_to_copy.clone();
        let report = blocking(move || mx_git::copy::copy_files(&main, &dest, &globs)).await?;
        counts.push((m.repo_id.clone(), report.copied.len() as u32));
    }
    if !lc.drafts.is_empty() {
        let moved = lc_create::move_drafts(d, &lc.drafts, Path::new(&ws.path))?;
        lc.attachments.extend(moved);
        lc.drafts.clear();
    }
    let total: u32 = counts.iter().map(|(_, n)| n).sum();
    update_members(d, id, move |_, intro| {
        if let Some(i) = intro.as_mut() {
            i.copied_files = total;
            for im in i.members.iter_mut().flatten() {
                if let Some((_, n)) = counts.iter().find(|(r, _)| *r == im.repo_id) {
                    im.copied_files = *n;
                }
            }
        }
    })
    .await?;
    crate::workspace::patch(
        d,
        id,
        WorkspacePatch {
            lifecycle_step: Some(Some(lc.with_step(step::FILES_COPIED).encode())),
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

// ---- scripts -----------------------------------------------------------------------

/// Which repository script a project run combines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    Setup,
    Archive,
}

impl ScriptKind {
    fn name(self) -> &'static str {
        match self {
            ScriptKind::Setup => "setup",
            ScriptKind::Archive => "archive",
        }
    }
}

/// `'…'` for zsh.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// One script that runs each member's script in its worktree, in project
/// order, with a header per member in the log; a failure is reported and
/// the next member still runs; the exit code is non-zero when any failed.
/// `files[i]` is where member `i`'s script was written.
pub fn combined_script(kind: ScriptKind, members: &[(String, PathBuf, PathBuf)]) -> String {
    let mut s = String::from("__mx_failed=0\n");
    for (dir, worktree, file) in members {
        let header = format!("==> {dir}: {} script", kind.name());
        s.push_str(&format!("printf '\\n%s\\n' {}\n", sh_quote(&header)));
        s.push_str(&format!(
            "( cd {wt} && export MULTIPLEX_MEMBER_DIR={d} MULTIPLEX_MEMBER_PATH={wt} && /bin/zsh {f} )\n",
            wt = sh_quote(&worktree.to_string_lossy()),
            d = sh_quote(dir),
            f = sh_quote(&file.to_string_lossy()),
        ));
        s.push_str(&format!(
            "__mx_s=$?; if [ $__mx_s -ne 0 ]; then __mx_failed=1; printf '%s %s\\n' {} \"$__mx_s\"; fi\n",
            sh_quote(&format!("==> {dir}: failed with exit code"))
        ));
    }
    s.push_str("exit $__mx_failed\n");
    s
}

/// The setup or archive script of a project workspace: each member's
/// script is written to `.multiplex/tmp/<kind>-<dir>.zsh` in the folder and
/// [`combined_script`] runs them. `None` when no member has one.
pub async fn compose_script(
    d: &Daemon,
    ws: &Workspace,
    kind: ScriptKind,
) -> ApiResult<Option<String>> {
    let pairs = member_repos_lenient(d, ws).await?;
    let folder = PathBuf::from(&ws.path);
    let scripts: Vec<(String, PathBuf, String)> = pairs
        .iter()
        .filter_map(|(m, r)| Some((m, r.as_ref()?)))
        .map(|(m, r)| {
            let script = match kind {
                ScriptKind::Setup => &r.settings.setup_script,
                ScriptKind::Archive => &r.settings.archive_script,
            };
            (
                m.dir.clone(),
                PathBuf::from(&m.path),
                script.trim().to_owned(),
            )
        })
        .filter(|(_, _, s)| !s.is_empty())
        .collect();
    if scripts.is_empty() {
        return Ok(None);
    }
    blocking(move || {
        let tmp = folder.join(mx_git::worktree::SCRATCH_DIR).join("tmp");
        std::fs::create_dir_all(&tmp)?;
        let mut members = Vec::new();
        for (dir, wt, script) in scripts {
            let file = tmp.join(format!("{}-{}.zsh", kind.name(), paths::safe_segment(&dir)));
            std::fs::write(&file, format!("{script}\n"))?;
            members.push((dir, wt, file));
        }
        Ok::<_, ApiError>(Some(combined_script(kind, &members)))
    })
    .await
}

/// Whether a project workspace has any member with a script of `kind`.
pub async fn has_script(d: &Daemon, ws: &Workspace, kind: ScriptKind) -> bool {
    member_repos(d, ws).await.is_ok_and(|pairs| {
        pairs.iter().any(|(_, r)| match kind {
            ScriptKind::Setup => !r.settings.setup_script.trim().is_empty(),
            ScriptKind::Archive => !r.settings.archive_script.trim().is_empty(),
        })
    })
}

// ---- environment -------------------------------------------------------------------

/// The other members' environment of a project workspace (protocols
/// §6.4.1): each non-primary member's repo files (relative to its worktree,
/// falling back to its main checkout) and repo vars, in project order.
/// Applied only where a key is not already set.
pub async fn other_member_env(
    d: &Daemon,
    ws: &Workspace,
) -> ApiResult<Vec<(String, String, bool, bool)>> {
    let pairs = member_repos(d, ws).await?;
    let mut out = Vec::new();
    for (m, repo) in pairs.into_iter().skip(1) {
        out.extend(crate::m3::lifecycle::env::repo_layer(d, &repo, Path::new(&m.path)).await?);
    }
    Ok(out)
}

/// `MULTIPLEX_PROJECT_ID` and `MULTIPLEX_MEMBER_DIRS` (`api,web`).
pub fn project_vars(ws: &Workspace) -> Vec<(String, String)> {
    let Some(pid) = ws.project_id.clone() else {
        return Vec::new();
    };
    let dirs: Vec<String> = ws
        .members
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|m| m.dir.clone())
        .collect();
    vec![
        (mx_proto::m4::lifecycle::env::PROJECT_ID.to_owned(), pid),
        (
            mx_proto::m4::lifecycle::env::MEMBER_DIRS.to_owned(),
            dirs.join(","),
        ),
    ]
}

/// The lines the first message's instruction gains in a project
/// workspace: the folder layout, each member, and the members' merged
/// general prompts.
pub async fn first_message_lines(d: &Daemon, ws: &Workspace) -> String {
    let Ok(pairs) = member_repos(d, ws).await else {
        return String::new();
    };
    let repos: Vec<Repo> = pairs.iter().map(|(_, r)| r.clone()).collect();
    let dirs: Vec<String> = pairs.iter().map(|(m, _)| m.dir.clone()).collect();
    let members: Vec<(String, String, String)> = pairs
        .iter()
        .map(|(m, _)| (m.dir.clone(), m.branch.clone(), m.base_branch.clone()))
        .collect();
    let prompts = projects::merged_prompts(&repos, &dirs);
    project_instruction(&ws.path, &members, prompts.general.as_deref())
}

/// The pure part of [`first_message_lines`]: `members` = (dir, branch,
/// base).
pub fn project_instruction(
    folder: &str,
    members: &[(String, String, String)],
    prompt: Option<&str>,
) -> String {
    let mut s = format!(
        "\n\n<project_workspace>\nThis workspace spans several repositories. {folder} is a plain folder (not a git repository); each repository is a git worktree inside it:\n"
    );
    for (dir, branch, base) in members {
        s.push_str(&format!(
            "- {dir}/ on branch \"{branch}\", based on \"{base}\"\n"
        ));
    }
    s.push_str("Run git commands inside the repository folder they concern. Keep scratch files in .multiplex/ at the top of the folder.\n");
    if let Some(p) = prompt.map(str::trim).filter(|p| !p.is_empty()) {
        s.push('\n');
        s.push_str(p);
        s.push('\n');
    }
    s.push_str("</project_workspace>");
    s
}

// ---- archive / restore / delete ------------------------------------------------------

/// Refuses an archive while a merge, rebase, cherry-pick or revert is in
/// progress in any member (`GIT_BUSY`), unless the operation is discarded.
pub async fn check_busy(ws: &Workspace) -> ApiResult<()> {
    for m in ws.members.clone().unwrap_or_default() {
        let p = PathBuf::from(&m.path);
        if !p.is_dir() {
            continue;
        }
        if let Ok(Some(op)) =
            blocking(move || mx_git::checkpoint::busy_operation(&p).map_err(ApiError::from)).await
        {
            return Err(ApiError::with_data(
                ErrorData::new(ErrorReason::GitBusy)
                    .with("kind", "operationInProgress")
                    .with("operation", op)
                    .with("repoId", &m.repo_id),
                format!(
                    "a {op} is in progress in {}; finish or discard it first",
                    m.dir
                ),
            ));
        }
    }
    Ok(())
}

/// Archive steps 2–6 for every member: checkpoint and HEAD ref per member,
/// the combined archive script, `.multiplex/` kept, the worktrees removed,
/// branches deleted per each repo's setting.
pub(crate) async fn archive_members(
    d: &Arc<Daemon>,
    ws: &Workspace,
    discard: bool,
    linger: &mut Vec<tokio::task::JoinHandle<()>>,
) -> Result<(), Failure> {
    let id = ws.id.clone();
    let pairs = member_repos_lenient(d, ws).await?;
    let folder = PathBuf::from(&ws.path);
    // 2. Checkpoint + HEAD ref in each member (not in one whose repository
    //    was removed: it can't be restored anyway).
    for (m, _) in pairs.iter().filter(|(_, r)| r.is_some()) {
        let p = PathBuf::from(&m.path);
        if !p.is_dir() {
            continue;
        }
        let (cp, head_ref, dir) = (
            crate::workspace::archive_checkpoint_id(&id),
            crate::workspace::archive_head_ref(&id),
            m.dir.clone(),
        );
        crate::workspace::capped("saving the archive checkpoint", linger, move || {
            save_archive_state(&p, &cp, &head_ref, discard).map_err(|e| Failure {
                code: if e.reason() == ErrorReason::GitBusy {
                    ErrorReason::GitBusy
                } else {
                    ErrorReason::GitFailed
                }
                .as_str()
                .to_owned(),
                message: format!(
                    "{dir}: could not save the archive checkpoint, so the worktrees were kept: {e}"
                ),
            })
        })
        .await?;
    }
    if folder.is_dir() {
        // 3. The archive scripts.
        if let Some(script) = compose_script(d, ws, ScriptKind::Archive).await?
            && let Some(repo) = pairs.iter().find_map(|(_, r)| r.as_ref())
        {
            match crate::workspace::start_script(d, ws, repo, "archive", &script, "Archive").await {
                Ok(run) => {
                    let pty = run.pty_id.clone();
                    match tokio::time::timeout(crate::workspace::ARCHIVE_STEP_CAP, run.wait()).await
                    {
                        Ok(o) if o.code != 0 => {
                            crate::workspace::archive_script_failed(d, ws, Some(o.code))
                        }
                        Ok(_) => {}
                        Err(_) => {
                            let _ = d.ptys.close(&pty).await;
                            crate::workspace::archive_script_failed(d, ws, None);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(workspace = %id, "archive script: {}", e.message());
                    crate::workspace::archive_script_failed(d, ws, None);
                }
            }
        }
        // 4. Keep `.multiplex/`.
        let scratch = folder.join(mx_git::worktree::SCRATCH_DIR);
        if scratch.is_dir()
            && !std::fs::symlink_metadata(&scratch).is_ok_and(|m| m.file_type().is_symlink())
        {
            let dest = crate::workspace::archived_scratch_dir(d, &id);
            crate::workspace::capped("keeping .multiplex", linger, move || {
                crate::workspace::move_dir(&scratch, &dest).map_err(|e| Failure {
                    code: ErrorReason::Internal.as_str().to_owned(),
                    message: format!("could not keep .multiplex before archiving: {e}"),
                })
            })
            .await?;
        }
    }
    d.ptys.close_workspace(&id).await;
    // 5. Remove each member's worktree (deletion safety first), then the
    //    folder when nothing else is left in it.
    let root = crate::workspace::workspace_root(d, &folder).await?;
    let known: Vec<PathBuf> = pairs
        .iter()
        .filter_map(|(_, r)| r.as_ref().map(|r| PathBuf::from(&r.path)))
        .collect();
    for (m, repo) in &pairs {
        let Some(repo) = repo else {
            let (root, known, p, dir) = (
                root.clone(),
                known.clone(),
                PathBuf::from(&m.path),
                m.dir.clone(),
            );
            crate::workspace::capped("removing the worktrees", linger, move || {
                remove_orphan_member(&root, &known, &p, &dir).map_err(Failure::from)
            })
            .await?;
            continue;
        };
        let (rp, p) = (PathBuf::from(&repo.path), PathBuf::from(&m.path));
        if std::fs::symlink_metadata(&p).is_ok() {
            paths::check_deletable(&root, &rp, &p).map_err(|msg| Failure {
                code: ErrorReason::InvalidState.as_str().to_owned(),
                message: format!("refusing to delete the {} worktree: {msg}", m.dir),
            })?;
        }
        let dir = m.dir.clone();
        crate::workspace::capped("removing the worktrees", linger, move || {
            mx_git::worktree::remove_worktree(&rp, &p).map_err(|e| {
                let e = ApiError::from(e);
                Failure {
                    code: e
                        .reason()
                        .map(|r| r.as_str().to_owned())
                        .unwrap_or_else(|| "INTERNAL".to_owned()),
                    message: format!("{dir}: {}", e.message()),
                }
            })
        })
        .await?;
    }
    remove_folder_if_empty(&folder);
    crate::m3::lifecycle::branch::remove_aliases(&root, ws);
    // 6. Branches, per each repository's setting.
    for (m, repo) in pairs.iter().filter_map(|(m, r)| Some((m, r.as_ref()?))) {
        if repo.settings.delete_branch_on_archive {
            let (rp, b) = (PathBuf::from(&repo.path), m.branch.clone());
            if let Err(e) = blocking(move || mx_git::worktree::delete_branch(&rp, &b, true)).await
                && !e.is(ErrorReason::NotFound)
            {
                tracing::warn!(workspace = %id, "{}: branch not deleted: {}", m.dir, e.message());
            }
        }
    }
    // The members keep their states: the workspace state says archived;
    // a restore marks them `creating` when it starts.
    Ok(())
}

/// Archive step 2 in one worktree (blocking).
fn save_archive_state(p: &Path, cp: &str, head_ref: &str, discard: bool) -> mx_git::Result<()> {
    if discard && let Some(op) = mx_git::checkpoint::busy_operation(p)? {
        let _ = mx_git::cmd::Cmd::git(p).args([op, "--abort"]).run();
    }
    if mx_git::checkpoint::has_unmerged(p)? {
        let files = mx_git::cmd::Cmd::git(p)
            .args(["diff", "--name-only", "-z", "--diff-filter=U"])
            .run()?;
        let files = mx_git::cmd::split_nul(&files);
        if !files.is_empty() {
            mx_git::cmd::Cmd::git(p)
                .args(["add", "--"])
                .args(&files)
                .run()?;
        }
    }
    mx_git::checkpoint::save(p, cp)?;
    if let Some(head) = mx_git::repo::head_commit(p)? {
        mx_git::cmd::Cmd::git(p)
            .args(["update-ref", "-m", "multiplex archive", head_ref, &head])
            .run()?;
    }
    Ok(())
}

/// Removes the workspace folder when it is empty (or holds only empty
/// directories). Anything the agent left at the top level stays.
fn remove_folder_if_empty(folder: &Path) {
    fn empty_tree(p: &Path) -> bool {
        match std::fs::read_dir(p) {
            Ok(entries) => entries.flatten().all(|e| {
                e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) && empty_tree(&e.path())
            }),
            Err(_) => false,
        }
    }
    if empty_tree(folder) {
        let _ = std::fs::remove_dir_all(folder);
    } else {
        tracing::info!("{} kept: it still holds files", folder.display());
    }
}

/// Before a project restore: a new branch is refused (`INVALID_STATE`
/// `projectRestore`), and every member's original branch must be usable
/// (the M3 kinds `branchMissing | branchMoved | checkedOut`, with
/// `data.repoId`).
pub async fn check_restore(d: &Daemon, ws: &Workspace, new_branch: bool) -> ApiResult<()> {
    if new_branch {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "projectRestore",
            "multi-repo workspaces restore on their original branches only",
        ));
    }
    for (m, repo) in member_repos_lenient(d, ws).await? {
        let Some(repo) = repo else {
            return Err(ApiError::with_data(
                ErrorData::new(ErrorReason::InvalidState).with("repoId", &m.repo_id),
                format!(
                    "{}: its repository was removed from Multiplex, so this workspace can't be restored; delete it instead",
                    m.dir
                ),
            ));
        };
        let input = crate::workspace::RestoreInput {
            repo: PathBuf::from(&repo.path),
            path: PathBuf::from(&m.path),
            branch: m.branch.clone(),
            head_ref: crate::workspace::archive_head_ref(&ws.id),
            checkpoint: crate::workspace::archive_checkpoint_id(&ws.id),
        };
        let block =
            blocking(move || crate::workspace::restore_block(&input).map_err(ApiError::from))
                .await?;
        if let Some(b) = block {
            let msg = match &b {
                crate::workspace::RestoreBlock::BranchMissing => format!(
                    "{}: nothing to restore: the archived state was pruned and branch {} no longer exists",
                    m.dir, m.branch
                ),
                crate::workspace::RestoreBlock::BranchMoved => format!(
                    "{}: branch {} has new commits since the archive and the archived uncommitted changes do not apply on top of them",
                    m.dir, m.branch
                ),
                crate::workspace::RestoreBlock::CheckedOut(at) => {
                    format!("{}: branch {} is checked out at {at}", m.dir, m.branch)
                }
            };
            let mut data = ErrorData::new(ErrorReason::InvalidState)
                .with("kind", b.kind())
                .with("repoId", &m.repo_id);
            if let crate::workspace::RestoreBlock::CheckedOut(at) = &b {
                data = data.with("path", at);
            }
            return Err(ApiError::with_data(data, msg));
        }
    }
    Ok(())
}

/// The restore of every member: its worktree back on its branch and its
/// archive checkpoint restored (as in a single-repo restore).
pub(crate) async fn restore_members(d: &Arc<Daemon>, ws: &Workspace) -> Result<(), Failure> {
    let folder = PathBuf::from(&ws.path);
    std::fs::create_dir_all(&folder).map_err(ApiError::from)?;
    let pairs = member_repos(d, ws).await?;
    update_members(d, &ws.id, |ms, _| {
        for m in ms.iter_mut() {
            m.state = MemberState::Creating;
            m.error = None;
        }
    })
    .await?;
    for (m, repo) in pairs {
        let input = crate::workspace::RestoreInput {
            repo: PathBuf::from(&repo.path),
            path: PathBuf::from(&m.path),
            branch: m.branch.clone(),
            head_ref: crate::workspace::archive_head_ref(&ws.id),
            checkpoint: crate::workspace::archive_checkpoint_id(&ws.id),
        };
        let dir = m.dir.clone();
        let r = tokio::task::spawn_blocking(move || crate::workspace::restore_worktree(&input))
            .await
            .map_err(|e| Failure::from(ApiError::internal(format!("restore task: {e}"))))?;
        let rid = m.repo_id.clone();
        match r {
            Ok(outcome) => {
                tracing::info!(workspace = %ws.id, "{dir} restored: {outcome:?}");
                update_members(d, &ws.id, move |ms, _| {
                    set_member(ms, &rid, MemberState::Ready, None)
                })
                .await?;
            }
            Err(f) => {
                let err = f.message.clone();
                update_members(d, &ws.id, move |ms, _| {
                    set_member(ms, &rid, MemberState::Failed, Some(err))
                })
                .await?;
                return Err(Failure {
                    code: f.code,
                    message: format!("{dir}: {}", f.message),
                });
            }
        }
    }
    Ok(())
}

/// `workspace.delete` of a project workspace: every member's worktree
/// (deletion safety first), its archive refs and checkpoints and the
/// sessions' checkpoints in its repository, its branch when the repo
/// deletes branches on archive, then the folder.
pub async fn delete_members(
    d: &Arc<Daemon>,
    ws: &Workspace,
    root: Option<&Path>,
    session_ids: &[String],
) -> ApiResult<()> {
    let folder = PathBuf::from(&ws.path);
    let pairs = member_repos_lenient(d, ws).await?;
    let known: Vec<PathBuf> = pairs
        .iter()
        .filter_map(|(_, r)| r.as_ref().map(|r| PathBuf::from(&r.path)))
        .collect();
    let needs_root = std::fs::symlink_metadata(&folder).is_ok();
    let root = match root {
        Some(r) => r.to_path_buf(),
        None if needs_root => {
            return Err(ApiError::invalid_state(format!(
                "{} is not inside a workspaces root; remove it by hand",
                folder.display()
            )));
        }
        None => PathBuf::new(),
    };
    for (m, repo) in &pairs {
        let Some(repo) = repo else {
            // Its repository is gone: only the folder (no refs to clean).
            let (root, known, p, dir) = (
                root.clone(),
                known.clone(),
                PathBuf::from(&m.path),
                m.dir.clone(),
            );
            blocking(move || remove_orphan_member(&root, &known, &p, &dir)).await?;
            continue;
        };
        let (rp, p) = (PathBuf::from(&repo.path), PathBuf::from(&m.path));
        if std::fs::symlink_metadata(&p).is_ok() {
            paths::check_deletable(&root, &rp, &p).map_err(|msg| {
                ApiError::invalid_state(format!("refusing to delete the {} worktree: {msg}", m.dir))
            })?;
            let (rp2, p2) = (rp.clone(), p.clone());
            blocking(move || mx_git::worktree::remove_worktree(&rp2, &p2)).await?;
        }
        let (wid, sids, branch, del) = (
            ws.id.clone(),
            session_ids.to_vec(),
            m.branch.clone(),
            repo.settings.delete_branch_on_archive,
        );
        let r = blocking(move || -> mx_git::Result<()> {
            let _ = mx_git::cmd::Cmd::git(&rp)
                .args([
                    "update-ref",
                    "-d",
                    &crate::workspace::archive_head_ref(&wid),
                ])
                .run();
            let _ = mx_git::checkpoint::delete(&rp, &crate::workspace::archive_checkpoint_id(&wid));
            for sid in &sids {
                let _ = mx_git::checkpoint::delete_checkpoints(&rp, &format!("session-{sid}-"));
            }
            if del
                && let Err(e) = mx_git::worktree::delete_branch(&rp, &branch, true)
                && e.reason() != ErrorReason::NotFound
            {
                tracing::warn!("branch {branch} not deleted: {e}");
            }
            Ok(())
        })
        .await;
        if let Err(e) = r {
            tracing::warn!(workspace = %ws.id, "{}: refs not cleaned up: {}", m.dir, e.message());
        }
    }
    if needs_root {
        let guard = known.first().cloned().unwrap_or_else(|| root.clone());
        for main in known.iter().chain(std::iter::once(&guard)) {
            paths::check_deletable(&root, main, &folder).map_err(|msg| {
                ApiError::invalid_state(format!("refusing to delete the workspace folder: {msg}"))
            })?;
        }
        let f = folder.clone();
        blocking(move || Ok::<_, ApiError>(std::fs::remove_dir_all(&f)?)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_outcome_of_members() {
        use FetchOutcome::*;
        assert_eq!(combined_fetch(&[Ok, Skipped]), Ok);
        assert_eq!(combined_fetch(&[Ok, Failed]), Failed);
        assert_eq!(combined_fetch(&[Skipped, Skipped]), Skipped);
    }

    #[test]
    fn slugs() {
        assert_eq!(project_slug("My App", "abcdef123"), "my-app");
        assert_eq!(project_slug("!!!", "abcdef123"), "project-abcdef12");
    }

    #[test]
    fn combined_script_runs_every_member() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let mut members = Vec::new();
        for (name, body) in [
            ("api", "echo api-ran > ran.txt; exit 3"),
            ("web", "echo web-ran > ran.txt"),
        ] {
            let wt = base.join(name);
            std::fs::create_dir_all(&wt).unwrap();
            let f = base.join(format!("setup-{name}.zsh"));
            std::fs::write(&f, body).unwrap();
            members.push((name.to_owned(), wt, f));
        }
        let s = combined_script(ScriptKind::Setup, &members);
        let out = std::process::Command::new("/bin/zsh")
            .arg("-c")
            .arg(&s)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{stdout}");
        assert!(stdout.contains("==> api: setup script"), "{stdout}");
        assert!(
            stdout.contains("==> api: failed with exit code 3"),
            "{stdout}"
        );
        assert!(stdout.contains("==> web: setup script"), "{stdout}");
        assert_eq!(
            std::fs::read_to_string(base.join("web/ran.txt")).unwrap(),
            "web-ran\n",
            "the next member runs after a failure"
        );
        assert_eq!(
            std::fs::read_to_string(base.join("api/ran.txt")).unwrap(),
            "api-ran\n"
        );
    }

    #[test]
    fn instruction_lists_members() {
        let s = project_instruction(
            "/w/p/oslo",
            &[
                ("api".into(), "oslo".into(), "main".into()),
                ("web".into(), "oslo".into(), "develop".into()),
            ],
            Some("In the api repository: Use Go."),
        );
        assert!(s.contains("- api/ on branch \"oslo\", based on \"main\""));
        assert!(s.contains("- web/ on branch \"oslo\", based on \"develop\""));
        assert!(s.contains("In the api repository: Use Go."));
    }
}
