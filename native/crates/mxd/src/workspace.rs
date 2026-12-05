//! Workspace lifecycle (§2.8): create (async, typed failures), retry,
//! archive, restore; names, branches, ports; deletion safety.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mx_proto::local::{SessionSendParams, WorkspaceCreateParams};
use mx_proto::{
    Effort, ErrorReason, PermissionMode, Repo, Workspace, WorkspaceFailure, WorkspaceState,
};
use mx_pty::ScriptOptions;
use mx_store::{NewSession, NewWorkspace, Queries, WorkspacePatch};
use serde::{Deserialize, Serialize};

use crate::daemon::{Daemon, WorkspaceGuard};
use crate::error::{ApiError, ApiResult, blocking};
use crate::naming;
use crate::paths;

/// How long an operation waits for another one on the same workspace.
pub(crate) const CLAIM_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long an archive waits for a create it interrupted: the worktree
/// step (its fetch is capped at 30 s) plus stopping the setup script
/// (SIGKILL after 5 s).
const INTERRUPT_WAIT: std::time::Duration = std::time::Duration::from_secs(45);

/// [`INTERRUPT_WAIT`], or `MULTIPLEX_INTERNAL_INTERRUPT_WAIT_MS` (tests
/// only: a create that outlasts the wait).
fn interrupt_wait() -> std::time::Duration {
    std::env::var("MULTIPLEX_INTERNAL_INTERRUPT_WAIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(std::time::Duration::from_millis)
        .unwrap_or(INTERRUPT_WAIT)
}

/// Seed of `.multiplex/todos.md`.
const TODOS_SEED: &str = "# Todos\n\n";

/// Lifecycle steps (stored in `lifecycle_step`, with the pending task).
pub mod step {
    pub const CREATED: &str = "created";
    pub const WORKTREE_ADDED: &str = "worktreeAdded";
    pub const FILES_COPIED: &str = "filesCopied";
    pub const READY: &str = "ready";
    pub const RESTORING: &str = "restoring";
    pub const ARCHIVING: &str = "archiving";
}

/// What `lifecycle_step` holds: the step reached plus what step 7 (create
/// the session and send the task) still needs, so a retry can finish it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Lifecycle {
    pub step: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// M2: the effort the first session starts with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// M3: the branch exists already (source branch, remoteBranch, pr,
    /// checkpoint): the worktree checks it out instead of creating it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub existing_branch: bool,
    /// M3: draft attachment ids still to move into the worktree.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drafts: Vec<String>,
    /// M3: worktree-relative attachment paths sent with the task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// M3 (`source: checkpoint`): the checkpoint to restore and the source
    /// worktree whose `.multiplex/` is copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<CheckpointCopy>,
    /// M3: PATH_OCCUPIED retries used.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub path_retries: u8,
    /// M3: the network part of the create (fetch, PR, remote branch, issue
    /// body), run before the worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<crate::m3::lifecycle::create::Pending>,
    /// M4 (`harnesses`): the first chat's harness (`None` = Claude).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<mx_proto::AgentKind>,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

/// What a `checkpoint` source copies into the new worktree.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointCopy {
    pub checkpoint_id: String,
    pub source_path: String,
}

impl Lifecycle {
    pub fn parse(raw: Option<&str>) -> Lifecycle {
        match raw {
            None => Lifecycle::default(),
            Some(s) => serde_json::from_str(s).unwrap_or_else(|_| Lifecycle {
                step: s.to_owned(),
                ..Default::default()
            }),
        }
    }

    /// At `step`, keeping only what the create never sent (an archive
    /// interrupted it): the task and the first session's options, which a
    /// restore then sends. A create that finished has none left.
    pub fn unsent(&self, step: &str) -> Lifecycle {
        Lifecycle {
            step: step.to_owned(),
            task: self.task.clone(),
            permission_mode: self.permission_mode,
            model: self.model.clone(),
            effort: self.effort,
            attachments: self.attachments.clone(),
            agent: self.agent.clone(),
            ..Default::default()
        }
    }

    pub fn with_step(&self, step: &str) -> Lifecycle {
        Lifecycle {
            step: step.to_owned(),
            ..self.clone()
        }
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| self.step.clone())
    }
}

/// The failure phase to report for a workspace caught in `initializing`.
pub fn interrupted_phase(lifecycle_step: Option<&str>) -> &'static str {
    match Lifecycle::parse(lifecycle_step).step.as_str() {
        step::WORKTREE_ADDED => "copy",
        step::FILES_COPIED => "setup",
        step::RESTORING => "restore",
        step::READY => "session",
        _ => "worktree",
    }
}

/// Where a create (or retry) resumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    Worktree,
    Copy,
    Setup,
    Session,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Worktree => "worktree",
            Phase::Copy => "copy",
            Phase::Setup => "setup",
            Phase::Session => "session",
        }
    }
}

pub(crate) struct Failure {
    pub(crate) code: String,
    pub(crate) message: String,
}

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        Failure {
            code: e
                .reason()
                .map(|r| r.as_str().to_owned())
                .unwrap_or_else(|| "INTERNAL".to_owned()),
            message: e.message().to_owned(),
        }
    }
}

pub(crate) async fn load(d: &Daemon, id: &str) -> ApiResult<(Workspace, Repo, Lifecycle)> {
    let id = id.to_owned();
    Ok(d.store
        .read_async(move |r| {
            let rec = r.get_workspace_record(&id)?;
            let repo = r.get_repo(&rec.workspace.repo_id)?;
            Ok((
                rec.workspace,
                repo,
                Lifecycle::parse(rec.lifecycle_step.as_deref()),
            ))
        })
        .await?)
}

pub(crate) async fn patch(d: &Daemon, id: &str, p: WorkspacePatch) -> ApiResult<Workspace> {
    let id = id.to_owned();
    let ws = d
        .store
        .write_async(move |w| w.update_workspace(&id, p))
        .await?;
    d.state_changed();
    Ok(ws)
}

async fn fail(d: &Daemon, id: &str, phase: &str, f: Failure) {
    tracing::warn!(workspace = %id, "{phase} failed: {} ({})", f.message, f.code);
    let (wid, phase) = (id.to_owned(), phase.to_owned());
    let r = d
        .store
        .write_async(move |w| {
            // L9: a fetch still marked pending ended with the failure.
            let intro = crate::m3::lifecycle::create::settle_pending_fetch(
                w.get_workspace(&wid)?.intro.as_ref(),
            );
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    state: Some(WorkspaceState::Failed),
                    failure: Some(Some(WorkspaceFailure {
                        phase,
                        code: f.code,
                        message: f.message,
                    })),
                    intro: intro.map(Some),
                    ..Default::default()
                },
            )
        })
        .await;
    d.state_changed();
    if let Err(e) = r {
        tracing::error!(workspace = %id, "could not record the failure: {e}");
    }
}

// ---- create ------------------------------------------------------------------------

/// `workspace.create`: validates, names and records the workspace
/// (`initializing`), then continues in the background. M3: `source` (new,
/// branch, remoteBranch, pr, issue, checkpoint), draft `attachments`, the
/// fetch before create, the intro facts and placeholder branches.
pub async fn create(d: &Arc<Daemon>, p: WorkspaceCreateParams) -> ApiResult<Workspace> {
    use crate::m3::lifecycle::create as lc_create;
    use mx_proto::m3::lifecycle::{FetchOutcome, WorkspaceIntro, WorkspaceSourceInput};

    // M4 agent: the first chat's harness must be able to run now
    // (protocols §6.4.5 `harnessUnavailable`).
    if let Some(a) = &p.agent {
        crate::m4::agent::check_new_agent(d, Some(a))?;
    }

    // M4 lifecycle: a multi-repo project workspace (§6.4.1).
    if p.project_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        let (ws, guard) = crate::m4::lifecycle::project_ws::create(d, p).await?;
        tokio::spawn(run_create(d.clone(), ws.id.clone(), Phase::Worktree, guard));
        return Ok(ws);
    }

    // A root move in progress would leave this workspace under the old
    // root: refuse until it's done (held until the row is claimed).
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
    let rid = p.repo_id.clone();
    let repo = d.store.read_async(move |r| r.get_repo(&rid)).await?;
    let source = p.source.clone().unwrap_or(WorkspaceSourceInput::New);
    // Branch naming and the row insert are serialized per repository, so
    // concurrent creates never pick the same branch.
    let lock = d.m3.lifecycle.repo_lock(&repo.id);
    let _naming = lock.lock().await;
    let rid = repo.id.clone();
    let (existing, settings) = d
        .store
        .read_async(move |r| Ok((r.list_workspaces(Some(&rid))?, r.get_settings()?)))
        .await?;

    let root = paths::workspaces_root(&settings.workspaces_root)
        .map_err(|e| ApiError::invalid_state(format!("workspaces root unusable: {e}")))?;
    let repo_dir = root.join(paths::safe_segment(&repo.name));
    std::fs::create_dir_all(&repo_dir)?;

    // Folder name: a city not used by this repo's workspaces nor on disk.
    let dir_name = naming::pick_dir_name(&taken_dir_names(&existing, &repo_dir));
    let path = repo_dir.join(&dir_name);
    if !paths::is_inside(&root, &path) {
        return Err(ApiError::invalid_state(format!(
            "{} is outside the workspaces root",
            path.display()
        )));
    }

    // Local work only: the fetch and anything that needs the network run
    // in the background (`Lifecycle.pending`), so the row appears at once.
    let user_task = p.task.clone().filter(|t| !t.trim().is_empty());
    let (plan, pending) = lc_create::plan_now(
        d,
        lc_create::PlanInput {
            repo: &repo,
            existing: &existing,
            settings: &settings,
            source,
            task: user_task.clone(),
            title: p.title.clone(),
            target: p.target_branch.clone(),
            dir_name: dir_name.clone(),
        },
        p.fetch != Some(false),
    )
    .await?;

    let title = p
        .title
        .as_deref()
        .and_then(naming::clean_title)
        .or_else(|| plan.title_hint.as_deref().and_then(naming::clean_title))
        .or_else(|| user_task.as_deref().and_then(naming::title_from_task))
        .unwrap_or_else(|| naming::display_city(&dir_name));

    let lifecycle = Lifecycle {
        step: step::CREATED.to_owned(),
        task: plan.task.clone(),
        permission_mode: p.permission_mode,
        model: p.model.clone().filter(|m| !m.is_empty()),
        // Unset: the user's default effort (§2.8 M2).
        effort: p.effort.or(settings.default_effort),
        existing_branch: plan.existing_branch,
        drafts: p.attachments.clone().unwrap_or_default(),
        attachments: Vec::new(),
        checkpoint: plan.checkpoint.clone(),
        path_retries: 0,
        agent: p.agent.clone().filter(|a| !a.is_claude()),
        pending: (!pending.is_empty()).then_some(pending),
    };
    // L9: the fetch runs in the background; the intro says so until then.
    let fetch_outcome = if lifecycle.pending.as_ref().is_some_and(|p| p.fetch) {
        FetchOutcome::Pending
    } else {
        FetchOutcome::Skipped
    };
    let stack_parent_id = plan.stack_parent_id.clone();
    let new = NewWorkspace {
        id: None,
        repo_id: repo.id.clone(),
        dir_name,
        title,
        branch: plan.branch.clone(),
        target_branch: plan.target.clone(),
        base_commit: plan.base_commit.clone(),
        path: path.to_string_lossy().into_owned(),
        state: WorkspaceState::Initializing,
        lifecycle_step: Some(lifecycle.encode()),
        source: Some(plan.source.clone()),
        intro: Some(WorkspaceIntro {
            branched_from: plan.branched_from.clone(),
            created_branch: plan.created_branch,
            copied_files: 0,
            fetch: fetch_outcome,
            members: None,
        }),
        setup: None,
        branch_named: plan.branch_named,
        section_id: p.section_id.clone().filter(|s| !s.is_empty()),
        linked_pr: plan.linked_pr.clone(),
        project_id: None,
        members: None,
        stack_parent_id,
    };
    let ws = d
        .store
        .write_async(move |w| w.create_workspace(new))
        .await?;
    drop(_naming);
    d.state_changed();
    let guard = d.claim_workspace(&ws.id)?;
    drop(root_lock);
    if ws.stack_parent_id.is_some() {
        // M4: git records the new stack member.
        crate::m4::git::stack::on_workspace_created(d, &ws.id).await;
    }
    tokio::spawn(run_create(d.clone(), ws.id.clone(), Phase::Worktree, guard));
    Ok(ws)
}

/// Folder names a new workspace of this repo must not use.
fn taken_dir_names(existing: &[Workspace], repo_dir: &Path) -> HashSet<String> {
    let mut taken: HashSet<String> = existing.iter().map(|w| w.dir_name.clone()).collect();
    if let Ok(entries) = std::fs::read_dir(repo_dir) {
        for e in entries.flatten() {
            taken.insert(e.file_name().to_string_lossy().into_owned());
        }
    }
    taken
}

pub(crate) async fn run_create(d: Arc<Daemon>, id: String, from: Phase, guard: WorkspaceGuard) {
    run_phases(&d, &id, from).await;
    // An archive that interrupted this create waits for the claim; the mark
    // must not outlive the create (a later retry runs setup normally).
    crate::m3::lifecycle::setup::end_interrupts(&d, &id);
    drop(guard);
}

async fn run_phases(d: &Arc<Daemon>, id: &str, from: Phase) {
    let (d, id) = (d.clone(), id.to_owned());
    let mut phase = from;
    loop {
        let r = match phase {
            Phase::Worktree => add_worktree(&d, &id).await,
            Phase::Copy => copy_files(&d, &id).await,
            Phase::Setup => run_setup(&d, &id).await,
            Phase::Session => start_task(&d, &id).await,
        };
        if let Err(f) = r {
            fail(&d, &id, phase.name(), f).await;
            return;
        }
        phase = match phase {
            Phase::Worktree => Phase::Copy,
            Phase::Copy => Phase::Setup,
            Phase::Setup => Phase::Session,
            Phase::Session => return,
        };
    }
}

/// How many times a create picks another folder when its path is taken.
const PATH_RETRIES: u8 = 3;

/// Steps 2–3: the worktree, `.multiplex/` excluded and seeded. M3: checks
/// out an existing branch for branch/PR sources, retries PATH_OCCUPIED with
/// the next city, sets `push.autoSetupRemote`, and restores a checkpoint
/// source.
async fn add_worktree(d: &Arc<Daemon>, id: &str) -> Result<(), Failure> {
    let (mut ws, repo, mut lc) = load(d, id).await?;
    if ws.project_id.is_some() {
        return crate::m4::lifecycle::project_ws::add_worktrees(d, id).await;
    }
    // The network part of the create first (fetch, PR, remote branch,
    // issue body); kept until it succeeds, so a retry runs it again.
    if let Some(pending) = lc.pending.clone() {
        let done = crate::m3::lifecycle::create::finish(d, &ws, &repo, &pending).await?;
        if let Some(e) = done.existing_branch {
            lc.existing_branch = e;
        }
        if done.task.is_some() {
            lc.task = done.task;
        }
        lc.pending = None;
        ws = patch(
            d,
            id,
            WorkspacePatch {
                lifecycle_step: Some(Some(lc.encode())),
                ..Default::default()
            },
        )
        .await?;
    }
    // A branch planned as new that is checked out elsewhere meanwhile gets
    // the next free name instead of failing the checkout.
    if !lc.existing_branch
        && let Some(b) = crate::m3::lifecycle::create::renamed_if_taken(d, &ws, &repo).await?
    {
        tracing::warn!(workspace = %id, "branch taken meanwhile; using {b}");
        ws.branch = b;
    }
    loop {
        let (repo_path, path) = (PathBuf::from(&repo.path), PathBuf::from(&ws.path));
        let (branch, commit, existing_branch) = (
            ws.branch.clone(),
            ws.base_commit.clone(),
            lc.existing_branch,
        );
        let r = blocking(move || -> mx_git::Result<Option<String>> {
            // A retry finds the worktree of an earlier attempt in place.
            let present = mx_git::worktree::list_worktrees(&repo_path)?
                .into_iter()
                .any(|w| {
                    same_path(&w.path, &path)
                        && w.branch.as_deref().is_some_and(|b| b.ends_with(&branch))
                });
            if present {
                return Ok(None);
            }
            // A branch planned as new may exist from an earlier attempt.
            let exists = existing_branch || mx_git::repo::local_branch_exists(&repo_path, &branch)?;
            let added = if exists {
                mx_git::worktree::add_worktree_for_branch(&repo_path, &path, &branch)?
            } else {
                mx_git::worktree::add_worktree(&repo_path, &path, &branch, &commit)?
            };
            Ok(added.warning)
        })
        .await;
        match r {
            Ok(Some(w)) => {
                tracing::warn!(workspace = %id, "git worktree add: {w}");
                break;
            }
            Ok(None) => break,
            Err(e) if e.is(ErrorReason::PathOccupied) && lc.path_retries < PATH_RETRIES => {
                // Another folder: the next free city.
                let parent = Path::new(&ws.path)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                let rid = repo.id.clone();
                let existing = d
                    .store
                    .read_async(move |r| r.list_workspaces(Some(&rid)))
                    .await
                    .map_err(ApiError::from)?;
                let dir = naming::pick_dir_name(&taken_dir_names(&existing, &parent));
                let new_path = parent.join(&dir);
                tracing::warn!(workspace = %id, "{} is occupied; using {dir}", ws.path);
                lc.path_retries += 1;
                ws = patch(
                    d,
                    id,
                    WorkspacePatch {
                        dir_name: Some(dir),
                        path: Some(new_path.to_string_lossy().into_owned()),
                        lifecycle_step: Some(Some(lc.encode())),
                        ..Default::default()
                    },
                )
                .await?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let path = PathBuf::from(&ws.path);
    {
        let (p, push_auto) = (path.clone(), repo.settings.push_auto_setup_remote);
        blocking(move || -> mx_git::Result<()> {
            mx_git::worktree::exclude_scratch_dir(&p)?;
            if push_auto {
                // Per-worktree config, so the user's other checkouts are
                // untouched.
                let _ = mx_git::cmd::Cmd::git(&p)
                    .args(["config", "extensions.worktreeConfig", "true"])
                    .run();
                let _ = mx_git::cmd::Cmd::git(&p)
                    .args(["config", "--worktree", "push.autoSetupRemote", "true"])
                    .run();
            }
            Ok(())
        })
        .await?;
    }
    seed_scratch(&path).map_err(ApiError::from)?;
    if let Some(cp) = lc.checkpoint.clone() {
        let p = path.clone();
        blocking(move || -> ApiResult<()> {
            // L1: the new worktree is on its own `<branch>-fork` at the
            // checkpoint's commit; only files and index come back (the
            // source branch is checked out in the source worktree).
            mx_git::checkpoint::restore_files(&p, &cp.checkpoint_id)?;
            // Plans, attachments and notes of the source workspace.
            let src = Path::new(&cp.source_path).join(mx_git::worktree::SCRATCH_DIR);
            if src.is_dir() {
                crate::m3::lifecycle::create::copy_dir(
                    &src,
                    &p.join(mx_git::worktree::SCRATCH_DIR),
                )?;
            }
            Ok(())
        })
        .await?;
    }
    patch(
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

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// `.multiplex/{plans,attachments,tmp}` and `todos.md`.
pub fn seed_scratch(worktree: &Path) -> std::io::Result<()> {
    let scratch = worktree.join(mx_git::worktree::SCRATCH_DIR);
    if std::fs::symlink_metadata(&scratch).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(std::io::Error::other(".multiplex is a symlink"));
    }
    for sub in ["plans", "attachments", "tmp"] {
        std::fs::create_dir_all(scratch.join(sub))?;
    }
    let todos = scratch.join("todos.md");
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&todos)
    {
        Ok(mut f) => {
            use std::io::Write;
            f.write_all(TODOS_SEED.as_bytes())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

/// Step 4: files to copy (ignored, untracked, never overwriting); the count
/// goes into `intro.copiedFiles`. M3: draft attachments move in.
async fn copy_files(d: &Daemon, id: &str) -> Result<(), Failure> {
    let (ws, repo, mut lc) = load(d, id).await?;
    if ws.project_id.is_some() {
        return crate::m4::lifecycle::project_ws::copy_files(d, id).await;
    }
    let (main, dest) = (PathBuf::from(&repo.path), PathBuf::from(&ws.path));
    let globs = repo.settings.files_to_copy.clone();
    let report = blocking(move || mx_git::copy::copy_files(&main, &dest, &globs)).await?;
    let copied = report.copied.len() as u32;
    if copied > 0 {
        tracing::info!(workspace = %id, "copied {copied} file(s)");
    }
    if !lc.drafts.is_empty() {
        let moved = crate::m3::lifecycle::create::move_drafts(d, &lc.drafts, Path::new(&ws.path))?;
        lc.attachments.extend(moved);
        lc.drafts.clear();
    }
    let intro = ws.intro.clone().map(|mut i| {
        i.copied_files = copied;
        i
    });
    patch(
        d,
        id,
        WorkspacePatch {
            lifecycle_step: Some(Some(lc.with_step(step::FILES_COPIED).encode())),
            intro: intro.map(Some),
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// Steps 5–6: `settingUp`, the setup script in a PTY, then `ready`. M3:
/// setup never blocks: a failure is recorded in `Workspace.setup` (with a
/// toast) and the workspace is ready anyway.
async fn run_setup(d: &Arc<Daemon>, id: &str) -> Result<(), Failure> {
    let (ws, repo, lc) = load(d, id).await?;
    let ws = patch(
        d,
        id,
        WorkspacePatch {
            state: Some(WorkspaceState::SettingUp),
            failure: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap_or(ws);
    if let Err(e) = crate::m3::lifecycle::setup::run_tracked(d, &ws, &repo).await {
        // Could not even start the script: record it as a failed run.
        tracing::warn!(workspace = %id, "setup not started: {}", e.message());
        let id2 = id.to_owned();
        let _ = d
            .store
            .write_async(move |w| {
                w.update_workspace(
                    &id2,
                    WorkspacePatch {
                        setup: Some(Some(mx_proto::m3::lifecycle::SetupRun {
                            state: mx_proto::m3::lifecycle::SetupRunState::Failed,
                            ended_at: Some(crate::now_ms()),
                            ..Default::default()
                        })),
                        ..Default::default()
                    },
                )
            })
            .await;
    }
    patch(
        d,
        id,
        WorkspacePatch {
            state: Some(WorkspaceState::Ready),
            failure: Some(None),
            lifecycle_step: Some(Some(lc.with_step(step::READY).encode())),
            ..Default::default()
        },
    )
    .await?;
    d.refresh_workspace_stats(id).await;
    Ok(())
}

/// Starts a script in a PTY, logged to `.multiplex/tmp/<which>-<ts>.log`.
pub async fn start_script(
    d: &Daemon,
    ws: &Workspace,
    repo: &Repo,
    which: &str,
    script: &str,
    title: &str,
) -> ApiResult<mx_pty::ScriptRun> {
    let worktree = PathBuf::from(&ws.path);
    let log = mx_pty::script_log_path(&worktree, which, crate::now_ms())?;
    let mut env = crate::scriptenv::layered_env(d, ws, repo, &Default::default()).await?;
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    let opts = ScriptOptions::new(ws.id.clone(), worktree, script.to_owned(), log)
        .envs(env)
        .inherit_env(false)
        .title(title);
    Ok(d.ptys.run_script(opts)?)
}

/// Step 7: with a task, create the session and send it (with the moved
/// draft attachments). Without a task, a `permissionMode` or `model` given
/// to `workspace.create` would otherwise be lost (the lifecycle record is
/// the only place it is kept), so the idle session is created right away
/// with them; the first `session.send` then uses it.
async fn start_task(d: &Arc<Daemon>, id: &str) -> Result<(), Failure> {
    if crate::m3::lifecycle::setup::create_interrupted(d, id) {
        // An archive is waiting: don't start an agent it would stop at once.
        // The task stays in the lifecycle record; a restore sends it.
        return Ok(());
    }
    let (ws, _repo, lc) = load(d, id).await?;
    let Some(task) = lc.task.clone() else {
        // An effort equal to the default needs no session yet: a later
        // `session.create` picks the default anyway.
        let explicit = lc.permission_mode.is_some()
            || lc.agent.is_some()
            || lc.model.as_deref().is_some_and(|m| !m.is_empty())
            || (lc.effort.is_some() && lc.effort != d.settings().await?.default_effort);
        if explicit && ws.active_session_id.is_none() {
            create_session(d, &ws, NewSessionOptions::from_lifecycle(&lc)).await?;
        }
        return Ok(());
    };
    let session_id = match &ws.active_session_id {
        Some(s) => s.clone(),
        None => {
            let s = create_session(d, &ws, NewSessionOptions::from_lifecycle(&lc)).await?;
            s.id
        }
    };
    let h = d.session(&session_id).await?;
    h.send(SessionSendParams {
        session_id: session_id.clone(),
        text: task.clone(),
        client_message_id: format!("task-{}", ws.id),
        mode: None,
        attachments: (!lc.attachments.is_empty()).then(|| lc.attachments.clone()),
        origin: None,
    })
    .await?;
    patch(
        d,
        id,
        WorkspacePatch {
            lifecycle_step: Some(Some(
                Lifecycle {
                    step: step::READY.to_owned(),
                    ..Default::default()
                }
                .encode(),
            )),
            ..Default::default()
        },
    )
    .await?;
    if !ws.branch_named {
        // Named from the task by the model (the slug if that fails).
        let text = lc_task_text(&task);
        crate::m3::lifecycle::branch::schedule_task_autorename(d, &ws.id, text);
    }
    Ok(())
}

/// The user's words of a task (an issue task carries the issue block
/// after them).
fn lc_task_text(task: &str) -> String {
    task.split("\n\n<issue ").next().unwrap_or(task).to_owned()
}

/// What a new session starts with.
#[derive(Debug, Clone, Default)]
pub struct NewSessionOptions {
    pub title: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    /// Make it the workspace's active session even when it has one
    /// (M2 "New Conversation").
    pub make_active: bool,
    /// M4: the harness (`None` = Claude).
    pub agent: Option<mx_proto::AgentKind>,
}

impl NewSessionOptions {
    fn from_lifecycle(lc: &Lifecycle) -> Self {
        NewSessionOptions {
            permission_mode: lc.permission_mode,
            model: lc.model.clone(),
            effort: lc.effort,
            agent: lc.agent.clone(),
            ..Default::default()
        }
    }
}

/// `session.create` (and step 7): a new idle session; it becomes the
/// workspace's active session when it has none, or always with
/// `make_active`.
pub async fn create_session(
    d: &Daemon,
    ws: &Workspace,
    o: NewSessionOptions,
) -> ApiResult<mx_proto::Session> {
    let NewSessionOptions {
        title,
        permission_mode,
        model,
        effort,
        make_active,
        agent,
    } = o;
    if matches!(
        ws.state,
        WorkspaceState::Archived | WorkspaceState::Archiving
    ) {
        return Err(ApiError::invalid_state("the workspace is archived"));
    }
    let settings = d.settings().await?;
    let new = NewSession {
        id: None,
        workspace_id: ws.id.clone(),
        title: title
            .as_deref()
            .and_then(naming::clean_title)
            .unwrap_or_else(|| ws.title.clone()),
        // M4 chat: the org's permission-mode limit applies when stored.
        permission_mode: crate::m4::cloud::clamp_permission_mode(
            d,
            permission_mode.unwrap_or(settings.default_permission_mode),
        ),
        model: model.filter(|m| !m.is_empty()),
        effort,
        agent: agent.unwrap_or_default(),
        ..Default::default()
    };
    let wid = ws.id.clone();
    let session = d
        .store
        .write_async(move |w| {
            let s = w.create_session(new)?;
            if make_active || w.get_workspace(&wid)?.active_session_id.is_none() {
                w.update_workspace(
                    &wid,
                    WorkspacePatch {
                        active_session_id: Some(Some(s.id.clone())),
                        ..Default::default()
                    },
                )?;
            }
            Ok(s)
        })
        .await?;
    d.state_changed();
    Ok(session)
}

// ---- retry ---------------------------------------------------------------------------

/// `workspace.retry`: re-runs the failed phase (and what follows).
pub async fn retry(d: &Arc<Daemon>, id: &str) -> ApiResult<Workspace> {
    load(d, id).await?;
    let guard = d.claim_workspace_wait(id, CLAIM_WAIT).await?;
    let (ws, _, _) = load(d, id).await?;
    if ws.state != WorkspaceState::Failed {
        return Err(ApiError::invalid_state(format!(
            "workspace is {:?}, not failed",
            ws.state
        )));
    }
    let phase = ws
        .failure
        .as_ref()
        .map(|f| f.phase.as_str())
        .unwrap_or("worktree")
        .to_owned();
    let start = match phase.as_str() {
        "archive" => {
            let ws = patch(
                d,
                id,
                WorkspacePatch {
                    state: Some(WorkspaceState::Archiving),
                    failure: Some(None),
                    ..Default::default()
                },
            )
            .await?;
            tokio::spawn(run_archive(d.clone(), id.to_owned(), false, guard));
            return Ok(ws);
        }
        "restore" => {
            let ws = patch(
                d,
                id,
                WorkspacePatch {
                    state: Some(WorkspaceState::Initializing),
                    failure: Some(None),
                    ..Default::default()
                },
            )
            .await?;
            tokio::spawn(run_restore(d.clone(), id.to_owned(), guard));
            return Ok(ws);
        }
        "copy" => Phase::Copy,
        "setup" => Phase::Setup,
        "session" => Phase::Session,
        _ => Phase::Worktree,
    };
    let state = if start >= Phase::Setup {
        WorkspaceState::SettingUp
    } else {
        WorkspaceState::Initializing
    };
    let ws = patch(
        d,
        id,
        WorkspacePatch {
            state: Some(state),
            failure: Some(None),
            ..Default::default()
        },
    )
    .await?;
    tokio::spawn(run_create(d.clone(), id.to_owned(), start, guard));
    Ok(ws)
}

// ---- archive / restore ------------------------------------------------------------------

/// `workspace.archive`: `archiving` now, `archived` when done.
pub async fn archive(d: &Arc<Daemon>, id: &str) -> ApiResult<Workspace> {
    archive_with(d, id, false).await
}

/// How long an archive (or delete) waits for a stopped setup run to end
/// (it is SIGKILLed after 5 s).
const SETUP_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long one archive step may take (M3).
pub const ARCHIVE_STEP_CAP: std::time::Duration = std::time::Duration::from_secs(600);

/// `workspace.archive {discardOperation}`. A merge, rebase, cherry-pick or
/// revert in progress is `GIT_BUSY` unless `discard_operation`, which aborts
/// it first.
pub async fn archive_with(
    d: &Arc<Daemon>,
    id: &str,
    discard_operation: bool,
) -> ApiResult<Workspace> {
    let (before, _, _) = load(d, id).await?;
    // A create (or restore) still running holds the workspace. Don't wait
    // for a setup script that may never end: stop it (SIGTERM, then SIGKILL
    // after 5 s), skip the rest, and take over once the create lets go.
    let interrupting = matches!(
        before.state,
        WorkspaceState::Initializing | WorkspaceState::SettingUp
    );
    let wait = if interrupting {
        crate::m3::lifecycle::setup::interrupt_create(d, id);
        interrupt_wait()
    } else {
        CLAIM_WAIT
    };
    let guard = match d.claim_workspace_wait(id, wait).await {
        Ok(g) => g,
        Err(e) => {
            if interrupting {
                // The create is still running (a long worktree add, copy or
                // network step): take the mark back so it finishes normally
                // and still sends its task, instead of ending ready, never
                // archived, with the task dropped.
                crate::m3::lifecycle::setup::clear_interrupt(d, id);
            }
            return Err(e);
        }
    };
    if interrupting {
        crate::m3::lifecycle::setup::clear_interrupt(d, id);
    }
    let ws = match start_archive(d, id, discard_operation).await {
        Ok(ws) => ws,
        Err(e) => {
            if interrupting {
                // The archive won't happen after all, but the create it
                // interrupted skipped its setup or its task: finish them.
                tokio::spawn(resume_interrupted(d.clone(), id.to_owned(), guard));
            }
            return Err(e);
        }
    };
    tokio::spawn(run_archive(
        d.clone(),
        id.to_owned(),
        discard_operation,
        guard,
    ));
    Ok(ws)
}

/// The archive's checks under the claim, then `archiving`.
async fn start_archive(d: &Arc<Daemon>, id: &str, discard_operation: bool) -> ApiResult<Workspace> {
    let (ws, _, _) = load(d, id).await?;
    if !matches!(ws.state, WorkspaceState::Ready | WorkspaceState::Failed) {
        return Err(ApiError::invalid_state(format!(
            "workspace is {:?}; only ready or failed workspaces can be archived",
            ws.state
        )));
    }
    let path = PathBuf::from(&ws.path);
    if ws.project_id.is_some() && !discard_operation {
        crate::m4::lifecycle::project_ws::check_busy(&ws).await?;
    } else if path.is_dir() && !discard_operation {
        let p = path.clone();
        if let Ok(Some(op)) =
            blocking(move || mx_git::checkpoint::busy_operation(&p).map_err(ApiError::from)).await
        {
            return Err(ApiError::with_data(
                mx_proto::ErrorData::new(ErrorReason::GitBusy)
                    .with("kind", "operationInProgress")
                    .with("operation", op),
                format!("a {op} is in progress in this workspace; finish or discard it first"),
            ));
        }
    }
    patch(
        d,
        id,
        WorkspacePatch {
            state: Some(WorkspaceState::Archiving),
            failure: Some(None),
            ..Default::default()
        },
    )
    .await
}

/// Finishes a create an archive interrupted and then didn't archive: the
/// setup run it skipped (one it stopped stays `cancelled`, with Rerun) and
/// the task (or session options) it didn't send.
async fn resume_interrupted(d: Arc<Daemon>, id: String, guard: WorkspaceGuard) {
    let Ok((ws, _, lc)) = load(&d, &id).await else {
        return;
    };
    if ws.state != WorkspaceState::Ready || lc.step != step::READY {
        return;
    }
    let unsent = lc.task.is_some()
        || lc.permission_mode.is_some()
        || lc.model.is_some()
        || lc.effort.is_some();
    let from = if crate::m3::lifecycle::setup::skipped_by_interrupt(&ws) {
        Phase::Setup
    } else if unsent {
        Phase::Session
    } else {
        return;
    };
    tracing::info!(workspace = %id, "archive refused; finishing the interrupted create");
    run_create(d, id, from, guard).await;
}

/// Stops a running setup run and waits for it to end, so nothing writes
/// into the worktree while an archive or delete takes it apart. A run
/// started by `workspace.setupRun` holds no workspace claim.
async fn stop_setup_and_wait(d: &Arc<Daemon>, ws: &Workspace) {
    use crate::m3::lifecycle::setup;
    if setup::stop_and_wait(d, &ws.id, SETUP_STOP_WAIT).await {
        return;
    }
    // Still not gone: close its terminal outright and wait a little more.
    let pty =
        d.m3.lifecycle
            .setups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&ws.id)
            .and_then(|r| r.pty_id.clone());
    if let Some(pty) = pty {
        let _ = d.ptys.close(&pty).await;
    }
    if !setup::stop_and_wait(d, &ws.id, SETUP_STOP_WAIT).await {
        tracing::warn!(workspace = %ws.id, "the setup script is still running");
    }
}

/// The ref that records HEAD at archive time.
pub fn archive_head_ref(workspace_id: &str) -> String {
    format!("refs/multiplex/archive-heads/{workspace_id}")
}

/// The checkpoint id taken at archive time.
pub fn archive_checkpoint_id(workspace_id: &str) -> String {
    format!("archive-{workspace_id}")
}

/// Where an archived workspace's `.multiplex/` is kept:
/// `<dataDir>/archived/<id>/scratch`.
pub fn archived_scratch_dir(d: &Daemon, workspace_id: &str) -> PathBuf {
    d.paths
        .data_dir
        .join("archived")
        .join(paths::safe_segment(workspace_id))
        .join("scratch")
}

async fn run_archive(d: Arc<Daemon>, id: String, discard: bool, _guard: WorkspaceGuard) {
    let mut linger = Vec::new();
    if let Err(f) = archive_steps(&d, &id, discard, &mut linger).await {
        fail(&d, &id, "archive", f).await;
    }
    // A step stopped by the 10-minute cap may still be running its git
    // process: keep the workspace claimed (Retry and Delete wait) until it
    // has really ended.
    for h in linger {
        let _ = h.await;
    }
}

fn step_timeout(what: &str) -> Failure {
    Failure {
        code: ErrorReason::Internal.as_str().to_owned(),
        message: format!("{what} took longer than 10 minutes and was stopped"),
    }
}

/// Runs a blocking archive step with the 10-minute cap. A step past the
/// cap fails the archive; its still-running task goes into `linger`, which
/// the caller awaits before releasing the workspace.
pub(crate) async fn capped<T: Send + 'static>(
    what: &str,
    linger: &mut Vec<tokio::task::JoinHandle<()>>,
    f: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let mut h = tokio::task::spawn_blocking(f);
    match tokio::time::timeout(ARCHIVE_STEP_CAP, &mut h).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(Failure::from(ApiError::internal(format!("{what}: {e}")))),
        Err(_) => {
            linger.push(tokio::spawn(async move {
                let _ = h.await;
            }));
            Err(step_timeout(what))
        }
    }
}

async fn archive_steps(
    d: &Arc<Daemon>,
    id: &str,
    discard: bool,
    linger: &mut Vec<tokio::task::JoinHandle<()>>,
) -> Result<(), Failure> {
    let (ws, repo, lc) = load(d, id).await?;
    // 1. Stop sessions, runs and a running setup.
    let wid = ws.id.clone();
    let sessions = d
        .store
        .read_async(move |r| r.list_sessions(Some(&wid)))
        .await
        .map_err(ApiError::from)?;
    for s in sessions {
        if let Ok(h) = d.session(&s.id).await
            && let Err(e) = h.stop("The workspace was archived.").await
        {
            tracing::warn!(session = %s.id, "stop before archive: {}", e.message());
        }
    }
    if let Err(e) = crate::m3::panel::stop_runs(d, id).await {
        tracing::warn!(workspace = %id, "stop runs before archive: {}", e.message());
    }
    stop_setup_and_wait(d, &ws).await;
    if ws.project_id.is_some() {
        // M4: steps 2–6 for every member of a project workspace.
        crate::m4::lifecycle::project_ws::archive_members(d, &ws, discard, linger).await?;
        return finish_archive(d, id, &lc).await;
    }
    let path = PathBuf::from(&ws.path);
    let repo_path = PathBuf::from(&repo.path);
    if path.is_dir() {
        // 2. Abort an operation in progress (when asked), stage conflicts,
        //    then the checkpoint + HEAD ref.
        let (p, cp, head_ref) = (
            path.clone(),
            archive_checkpoint_id(id),
            archive_head_ref(id),
        );
        let r = capped("saving the archive checkpoint", linger, move || {
            (|| -> mx_git::Result<()> {
                if discard && let Some(op) = mx_git::checkpoint::busy_operation(&p)? {
                    let _ = mx_git::cmd::Cmd::git(&p).args([op, "--abort"]).run();
                }
                if mx_git::checkpoint::has_unmerged(&p)? {
                    let files = mx_git::cmd::Cmd::git(&p)
                        .args(["diff", "--name-only", "-z", "--diff-filter=U"])
                        .run()?;
                    let files = mx_git::cmd::split_nul(&files);
                    if !files.is_empty() {
                        mx_git::cmd::Cmd::git(&p)
                            .args(["add", "--"])
                            .args(&files)
                            .run()?;
                    }
                }
                mx_git::checkpoint::save(&p, &cp)?;
                if let Some(head) = mx_git::repo::head_commit(&p)? {
                    mx_git::cmd::Cmd::git(&p)
                        .args(["update-ref", "-m", "multiplex archive", &head_ref, &head])
                        .run()?;
                }
                Ok(())
            })()
            .map_err(|e| {
                // Without the snapshot, removing the worktree would destroy
                // the uncommitted work: the archive stops here and the
                // worktree stays.
                let code = if e.reason() == ErrorReason::GitBusy {
                    ErrorReason::GitBusy
                } else {
                    ErrorReason::GitFailed
                };
                Failure {
                    code: code.as_str().to_owned(),
                    message: format!(
                        "could not save the archive checkpoint, so the worktree was kept: {e}"
                    ),
                }
            })
        })
        .await;
        r?;
        // 3. Archive script (a failure warns with a toast, 10-minute cap).
        let script = repo.settings.archive_script.trim().to_owned();
        if !script.is_empty() {
            match start_script(d, &ws, &repo, "archive", &script, "Archive").await {
                Ok(run) => {
                    let pty = run.pty_id.clone();
                    match tokio::time::timeout(ARCHIVE_STEP_CAP, run.wait()).await {
                        Ok(o) if o.code != 0 => archive_script_failed(d, &ws, Some(o.code)),
                        Ok(_) => {}
                        Err(_) => {
                            let _ = d.ptys.close(&pty).await;
                            archive_script_failed(d, &ws, None);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(workspace = %id, "archive script: {}", e.message());
                    archive_script_failed(d, &ws, None);
                }
            }
        }
        // 4. Keep `.multiplex/` (plans, attachments, logs) for a restore.
        let scratch = path.join(mx_git::worktree::SCRATCH_DIR);
        if scratch.is_dir()
            && !std::fs::symlink_metadata(&scratch).is_ok_and(|m| m.file_type().is_symlink())
        {
            let dest = archived_scratch_dir(d, id);
            capped("keeping .multiplex", linger, move || {
                move_dir(&scratch, &dest).map_err(|e| Failure {
                    code: ErrorReason::Internal.as_str().to_owned(),
                    message: format!("could not keep .multiplex before archiving: {e}"),
                })
            })
            .await?;
        }
    }
    // Terminals of the workspace go with it.
    d.ptys.close_workspace(id).await;
    // 5. Remove the worktree (deletion safety first) and its alias.
    let root = workspace_root(d, &path).await?;
    if path.exists() || std::fs::symlink_metadata(&path).is_ok() {
        paths::check_deletable(&root, &repo_path, &path).map_err(|m| Failure {
            code: ErrorReason::InvalidState.as_str().to_owned(),
            message: format!("refusing to delete the worktree: {m}"),
        })?;
    }
    let (rp, p) = (repo_path.clone(), path.clone());
    capped("removing the worktree", linger, move || {
        mx_git::worktree::remove_worktree(&rp, &p).map_err(|e| Failure::from(ApiError::from(e)))
    })
    .await?;
    crate::m3::lifecycle::branch::remove_aliases(&root, &ws);
    // 6. Delete the branch if the repo says so.
    if repo.settings.delete_branch_on_archive {
        let (rp, b) = (repo_path.clone(), ws.branch.clone());
        if let Err(e) = blocking(move || mx_git::worktree::delete_branch(&rp, &b, true)).await
            && !e.is(ErrorReason::NotFound)
        {
            tracing::warn!(workspace = %id, "branch not deleted: {}", e.message());
        }
    }
    finish_archive(d, id, &lc).await
}

/// Step 7: `archived`, then the M4 hooks.
async fn finish_archive(d: &Arc<Daemon>, id: &str, lc: &Lifecycle) -> Result<(), Failure> {
    patch(
        d,
        id,
        WorkspacePatch {
            state: Some(WorkspaceState::Archived),
            failure: Some(None),
            lifecycle_step: Some(Some(lc.unsent(step::ARCHIVING).encode())),
            ..Default::default()
        },
    )
    .await?;
    // M4 foundation: stacked children re-parent (git); shares end (team).
    crate::m4::git::stack::on_workspace_archived(d, id).await;
    crate::m4::team::on_workspace_archived(d, id).await;
    Ok(())
}

pub(crate) fn archive_script_failed(d: &Daemon, ws: &Workspace, code: Option<i32>) {
    tracing::warn!(workspace = %ws.id, "archive script failed ({code:?})");
    let body = match code {
        Some(c) => format!("It exited with code {c}. The workspace was archived anyway."),
        None => "It did not finish. The workspace was archived anyway.".to_owned(),
    };
    let mut t = crate::m3::toast::toast(
        mx_proto::m3::shared::ToastLevel::Warning,
        format!("Archive script failed in {}", ws.title),
        Some(body),
    );
    t.workspace_id = Some(ws.id.clone());
    t.action = Some(mx_proto::m3::shared::ToastAction {
        label: "View logs".to_owned(),
        url: crate::m3::lifecycle::setup::log_link(&ws.id, "archive"),
    });
    crate::m3::toast::send(d, t);
}

/// Moves a directory (rename, or copy + remove across volumes), replacing
/// `dest`.
pub fn move_dir(src: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if dest.exists() {
        std::fs::remove_dir_all(dest)?;
    }
    if std::fs::rename(src, dest).is_ok() {
        return Ok(());
    }
    crate::m3::lifecycle::create::copy_dir(src, dest)?;
    std::fs::remove_dir_all(src)
}

/// The workspaces root `path` was created under: the current root, or the
/// one in force when the workspace was made (the setting may have changed).
pub(crate) async fn workspace_root(d: &Daemon, path: &Path) -> Result<PathBuf, Failure> {
    let settings = d.settings().await?;
    let current = paths::workspaces_root(&settings.workspaces_root).ok();
    paths::root_of_workspace(current.as_deref(), path).ok_or_else(|| Failure {
        code: ErrorReason::InvalidState.as_str().to_owned(),
        message: format!("{} is not inside a workspaces root", path.display()),
    })
}

/// `workspace.restore`: re-adds the worktree on its branch, restores the
/// archive checkpoint and re-runs setup.
pub async fn restore(d: &Arc<Daemon>, id: &str) -> ApiResult<Workspace> {
    restore_with(d, id, false).await
}

/// How many `<branch>-N` names a restore to a new branch tries.
const NEW_BRANCH_TRIES: usize = 10;

/// Why the original branch can't take a restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreBlock {
    /// The branch is gone and nothing recorded where it was.
    BranchMissing,
    /// The branch gained commits the archived uncommitted changes don't
    /// apply on.
    BranchMoved,
    /// The branch is checked out somewhere else.
    CheckedOut(String),
}

impl RestoreBlock {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            RestoreBlock::BranchMissing => "branchMissing",
            RestoreBlock::BranchMoved => "branchMoved",
            RestoreBlock::CheckedOut(_) => "checkedOut",
        }
    }
}

/// Checks the original branch before a restore (blocking).
pub(crate) fn restore_block(i: &RestoreInput) -> mx_git::Result<Option<RestoreBlock>> {
    use mx_git::cmd::Cmd;
    let rp = i.repo.as_path();
    if let Some(at) = mx_git::worktree::branch_checked_out_at(rp, &i.branch)?
        && !same_path(&at, &i.path)
    {
        return Ok(Some(RestoreBlock::CheckedOut(
            at.to_string_lossy().into_owned(),
        )));
    }
    let cp = if mx_git::checkpoint::list(rp)?
        .iter()
        .any(|c| c == &i.checkpoint)
    {
        Some(mx_git::checkpoint::load(rp, &i.checkpoint)?)
    } else {
        None
    };
    let archived_head = match cp.as_ref().and_then(|c| c.head.clone()) {
        Some(h) => Some(h),
        None => mx_git::repo::try_resolve_commit(rp, &i.head_ref)?,
    };
    let tip = if mx_git::repo::local_branch_exists(rp, &i.branch)? {
        mx_git::repo::try_resolve_commit(rp, &format!("refs/heads/{}", i.branch))?
    } else {
        None
    };
    match (&tip, &archived_head) {
        (None, None) => Ok(Some(RestoreBlock::BranchMissing)),
        (Some(t), Some(h)) if t != h => {
            // Moved: fine unless the archived uncommitted changes conflict
            // with the new commits (checked in a scratch index).
            let Some(cp) = cp else { return Ok(None) };
            let patch = Cmd::git(rp)
                .args([
                    "diff",
                    "--binary",
                    "--no-color",
                    "--no-ext-diff",
                    h,
                    &cp.worktree_tree,
                ])
                .run()?;
            if patch.is_empty() {
                return Ok(None);
            }
            let tmp = mx_git::cmd::TempPath::new("mx-restore-index");
            Cmd::git(rp)
                .index_file(tmp.path())
                .args(["read-tree", t])
                .run()?;
            let ok = Cmd::git(rp)
                .index_file(tmp.path())
                .args(["apply", "--cached", "--check", "--binary"])
                .stdin(patch)
                .output()?
                .success();
            Ok((!ok).then_some(RestoreBlock::BranchMoved))
        }
        _ => Ok(None),
    }
}

/// The first free `<branch>-N` (N ≥ 2).
pub(crate) fn suggest_branch(repo: &Path, branch: &str) -> mx_git::Result<String> {
    for n in 2..(2 + NEW_BRANCH_TRIES * 10) {
        let cand = format!("{branch}-{n}");
        let p = mx_git::repo::branch_exists(repo, &cand)?;
        if !p.local && !p.remote {
            return Ok(cand);
        }
    }
    Ok(format!("{branch}-{}", crate::now_ms()))
}

/// `workspace.restore {newBranch}`. Without `new_branch`, an original
/// branch that can't be used is `INVALID_STATE` with `data.kind`
/// (`branchMissing | branchMoved | checkedOut`) and `data.suggestedBranch`.
/// With it, the workspace is restored on `<branch>-N` created at the
/// archived HEAD.
pub async fn restore_with(d: &Arc<Daemon>, id: &str, new_branch: bool) -> ApiResult<Workspace> {
    load(d, id).await?;
    let guard = d.claim_workspace_wait(id, CLAIM_WAIT).await?;
    let (ws, repo, lc) = load(d, id).await?;
    let restorable = ws.state == WorkspaceState::Archived
        || (ws.state == WorkspaceState::Failed
            && ws.failure.as_ref().is_some_and(|f| f.phase == "restore"));
    if !restorable {
        return Err(ApiError::invalid_state(format!(
            "workspace is {:?}, not archived",
            ws.state
        )));
    }
    if ws.project_id.is_some() {
        // M4: every member back on its original branch.
        crate::m4::lifecycle::project_ws::check_restore(d, &ws, new_branch).await?;
        let ws = patch(
            d,
            id,
            WorkspacePatch {
                state: Some(WorkspaceState::Initializing),
                failure: Some(None),
                lifecycle_step: Some(Some(lc.unsent(step::RESTORING).encode())),
                ..Default::default()
            },
        )
        .await?;
        tokio::spawn(run_restore(d.clone(), id.to_owned(), guard));
        return Ok(ws);
    }
    let input = RestoreInput {
        repo: PathBuf::from(&repo.path),
        path: PathBuf::from(&ws.path),
        branch: ws.branch.clone(),
        head_ref: archive_head_ref(id),
        checkpoint: archive_checkpoint_id(id),
    };
    let (block, suggested) = blocking(move || -> mx_git::Result<_> {
        let block = restore_block(&input)?;
        let suggested = suggest_branch(&input.repo, &input.branch)?;
        Ok((block, suggested))
    })
    .await?;
    let mut branch_patch = None;
    if new_branch {
        // Create <branch>-N at the archived HEAD (retrying names taken
        // meanwhile).
        let (rp, base, head_ref, cp_id) = (
            PathBuf::from(&repo.path),
            ws.branch.clone(),
            archive_head_ref(id),
            archive_checkpoint_id(id),
        );
        let created = blocking(move || -> ApiResult<String> {
            let head = match mx_git::checkpoint::list(&rp)?.iter().any(|c| c == &cp_id) {
                true => mx_git::checkpoint::load(&rp, &cp_id)?.head,
                false => None,
            }
            .or(mx_git::repo::try_resolve_commit(&rp, &head_ref)?)
            .ok_or_else(|| {
                ApiError::kinded(
                    ErrorReason::InvalidState,
                    "branchMissing",
                    "nothing to restore: the archived state of this workspace was pruned",
                )
            })?;
            let mut last = None;
            for _ in 0..NEW_BRANCH_TRIES {
                let cand = suggest_branch(&rp, &base)?;
                match mx_git::cmd::Cmd::git(&rp)
                    .args(["branch", "--no-track", "--", &cand, &head])
                    .run()
                {
                    Ok(_) => return Ok(cand),
                    Err(e) => last = Some(e),
                }
            }
            Err(last
                .map(ApiError::from)
                .unwrap_or_else(|| ApiError::new(ErrorReason::BranchExists, "no free branch name")))
        })
        .await?;
        branch_patch = Some(created);
    } else if let Some(b) = block {
        let msg = match &b {
            RestoreBlock::BranchMissing => format!(
                "nothing to restore: the archived state of this workspace was pruned \
                 (archives are kept for 30 days) and its branch {} no longer exists",
                ws.branch
            ),
            RestoreBlock::BranchMoved => format!(
                "branch {} has new commits since the archive and the archived uncommitted \
                 changes do not apply on top of them",
                ws.branch
            ),
            RestoreBlock::CheckedOut(at) => {
                format!("branch {} is checked out at {at}", ws.branch)
            }
        };
        let mut data = mx_proto::ErrorData::new(ErrorReason::InvalidState)
            .with("kind", b.kind())
            .with("suggestedBranch", &suggested);
        if let RestoreBlock::CheckedOut(at) = &b {
            data = data.with("path", at);
        }
        return Err(ApiError::with_data(data, msg));
    }
    let ws = patch(
        d,
        id,
        WorkspacePatch {
            state: Some(WorkspaceState::Initializing),
            failure: Some(None),
            branch: branch_patch,
            branch_named: new_branch.then_some(true),
            lifecycle_step: Some(Some(lc.unsent(step::RESTORING).encode())),
            ..Default::default()
        },
    )
    .await?;
    tokio::spawn(run_restore(d.clone(), id.to_owned(), guard));
    Ok(ws)
}

async fn run_restore(d: Arc<Daemon>, id: String, guard: WorkspaceGuard) {
    if let Err(f) = restore_steps(&d, &id).await {
        fail(&d, &id, "restore", f).await;
        return;
    }
    // Then setup, like a create.
    run_create(d, id, Phase::Setup, guard).await;
}

async fn restore_steps(d: &Arc<Daemon>, id: &str) -> Result<(), Failure> {
    let (ws, repo, _) = load(d, id).await?;
    let path = PathBuf::from(&ws.path);
    let root = workspace_root(d, &path).await?;
    if !paths::is_inside(&root, &path) {
        return Err(Failure {
            code: ErrorReason::InvalidState.as_str().to_owned(),
            message: format!("{} is outside the workspaces root", path.display()),
        });
    }
    if ws.project_id.is_some() {
        crate::m4::lifecycle::project_ws::restore_members(d, &ws).await?;
        restore_scratch(d, id, &path).await;
        seed_scratch(&path).map_err(ApiError::from)?;
        return Ok(());
    }
    let plan = RestoreInput {
        repo: PathBuf::from(&repo.path),
        path: path.clone(),
        branch: ws.branch.clone(),
        head_ref: archive_head_ref(id),
        checkpoint: archive_checkpoint_id(id),
    };
    let outcome = tokio::task::spawn_blocking(move || restore_worktree(&plan))
        .await
        .map_err(|e| Failure::from(ApiError::internal(format!("restore task: {e}"))))??;
    match outcome {
        RestoreOutcome::Exact { moved_aside } if moved_aside > 0 => {
            tracing::warn!(workspace = %id, "restore moved {moved_aside} item(s) aside");
        }
        RestoreOutcome::Exact { .. } => {}
        RestoreOutcome::OnMovedBranch { reapplied } => tracing::warn!(
            workspace = %id,
            "branch {} moved since the archive; restored on its new tip{}",
            ws.branch,
            if reapplied { " with the archived changes re-applied" } else { "" }
        ),
        RestoreOutcome::NoCheckpoint => tracing::warn!(
            workspace = %id,
            "no archive checkpoint (pruned); restored on branch {} as it is",
            ws.branch
        ),
    }
    restore_scratch(d, id, &path).await;
    seed_scratch(&path).map_err(ApiError::from)?;
    Ok(())
}

/// Brings the kept `.multiplex/` back into `path`.
async fn restore_scratch(d: &Daemon, id: &str, path: &Path) {
    let kept = archived_scratch_dir(d, id);
    if kept.is_dir() {
        let dest = path.join(mx_git::worktree::SCRATCH_DIR);
        let r = blocking(move || -> ApiResult<()> {
            crate::m3::lifecycle::create::copy_dir(&kept, &dest)?;
            let _ = std::fs::remove_dir_all(kept.parent().unwrap_or(&kept));
            Ok(())
        })
        .await;
        if let Err(e) = r {
            tracing::warn!(workspace = %id, ".multiplex not restored: {}", e.message());
        }
    }
}

// ---- delete ------------------------------------------------------------------------------

/// `workspace.delete`: removes a failed or archived workspace for good: its
/// worktree (with the deletion-safety checks), its refs and kept files, its
/// rows, and its branch when the repo deletes branches on archive.
pub async fn delete(d: &Arc<Daemon>, id: &str) -> ApiResult<()> {
    let (before, _, _) = load(d, id).await?;
    // A create or restore in progress (its setup script may run for a long
    // time) never ends in a deletable state: answer now instead of after
    // the claim wait.
    if matches!(
        before.state,
        WorkspaceState::Initializing | WorkspaceState::SettingUp | WorkspaceState::Ready
    ) {
        return Err(ApiError::invalid_state(format!(
            "workspace is {:?}; archive it before deleting it",
            before.state
        )));
    }
    let _guard = d.claim_workspace_wait(id, CLAIM_WAIT).await?;
    let (ws, repo, _) = load(d, id).await?;
    if !matches!(ws.state, WorkspaceState::Failed | WorkspaceState::Archived) {
        return Err(ApiError::invalid_state(format!(
            "workspace is {:?}; archive it before deleting it",
            ws.state
        )));
    }
    let wid = ws.id.clone();
    let sessions = d
        .store
        .read_async(move |r| r.list_sessions(Some(&wid)))
        .await?;
    for s in &sessions {
        if let Ok(h) = d.session(&s.id).await {
            let _ = h.stop("The workspace was deleted.").await;
        }
    }
    let _ = crate::m3::panel::stop_runs(d, id).await;
    stop_setup_and_wait(d, &ws).await;
    d.ptys.close_workspace(id).await;
    let path = PathBuf::from(&ws.path);
    let repo_path = PathBuf::from(&repo.path);
    let root = workspace_root(d, &path).await.ok();
    if ws.project_id.is_some() {
        // M4: every member's worktree, refs and branch, then the folder.
        let sids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
        crate::m4::lifecycle::project_ws::delete_members(d, &ws, root.as_deref(), &sids).await?;
    } else if std::fs::symlink_metadata(&path).is_ok() {
        let root = root.clone().ok_or_else(|| {
            ApiError::invalid_state(format!(
                "{} is not inside a workspaces root; remove it by hand",
                path.display()
            ))
        })?;
        paths::check_deletable(&root, &repo_path, &path).map_err(|m| {
            ApiError::invalid_state(format!("refusing to delete the worktree: {m}"))
        })?;
        let (rp, p) = (repo_path.clone(), path.clone());
        blocking(move || mx_git::worktree::remove_worktree(&rp, &p)).await?;
    }
    if let Some(root) = &root {
        crate::m3::lifecycle::branch::remove_aliases(root, &ws);
    }
    // Refs: archive head and checkpoints of the workspace and its sessions.
    let (rp, wid2, sids, branch, del_branch) = (
        repo_path.clone(),
        ws.id.clone(),
        sessions.iter().map(|s| s.id.clone()).collect::<Vec<_>>(),
        ws.branch.clone(),
        repo.settings.delete_branch_on_archive,
    );
    let r = blocking(move || -> mx_git::Result<()> {
        let _ = mx_git::cmd::Cmd::git(&rp)
            .args(["update-ref", "-d", &archive_head_ref(&wid2)])
            .run();
        let _ = mx_git::checkpoint::delete(&rp, &archive_checkpoint_id(&wid2));
        for sid in &sids {
            let _ = mx_git::checkpoint::delete_checkpoints(&rp, &format!("session-{sid}-"));
        }
        if del_branch
            && let Err(e) = mx_git::worktree::delete_branch(&rp, &branch, true)
            && e.reason() != ErrorReason::NotFound
        {
            tracing::warn!("branch {branch} not deleted: {e}");
        }
        Ok(())
    })
    .await;
    if let Err(e) = r {
        tracing::warn!(workspace = %id, "refs not cleaned up: {}", e.message());
    }
    let kept = archived_scratch_dir(d, id);
    if let Some(dir) = kept.parent()
        && dir.is_dir()
    {
        let _ = std::fs::remove_dir_all(dir);
    }
    // The share ends (team) before the row goes: `team_shares` cascades on
    // the workspace's delete, and the hook reads the share row to revoke it
    // in the cloud (and to remember the revoke until the Worker confirms).
    crate::m4::team::on_workspace_archived(d, id).await;
    let wid = ws.id.clone();
    d.store
        .write_async(move |w| w.delete_workspace(&wid))
        .await?;
    for s in sessions {
        d.forget_session(&s.id);
    }
    d.state_changed();
    // M4 foundation: stacked children re-parent (git).
    crate::m4::git::stack::on_workspace_archived(d, id).await;
    Ok(())
}

/// What [`restore_worktree`] works on.
pub(crate) struct RestoreInput {
    pub(crate) repo: PathBuf,
    pub(crate) path: PathBuf,
    pub(crate) branch: String,
    pub(crate) head_ref: String,
    pub(crate) checkpoint: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestoreOutcome {
    /// The archive checkpoint was restored as saved (HEAD, index, files).
    Exact { moved_aside: usize },
    /// The branch gained commits after the archive. They are kept: the
    /// worktree is on the new tip, with the archived uncommitted changes
    /// (if any) applied on top as unstaged changes.
    OnMovedBranch { reapplied: bool },
    /// Retention pruned the checkpoint; the branch is restored as it is.
    NoCheckpoint,
}

fn git_failure(e: mx_git::Error) -> Failure {
    Failure::from(ApiError::from(e))
}

/// The blocking part of a restore. Never moves a branch backwards: when the
/// branch tip is not the archived HEAD any more, its new commits stay.
pub(crate) fn restore_worktree(i: &RestoreInput) -> Result<RestoreOutcome, Failure> {
    use mx_git::cmd::Cmd;
    let (rp, p) = (i.repo.as_path(), i.path.as_path());
    let cp = if mx_git::checkpoint::list(rp)
        .map_err(git_failure)?
        .iter()
        .any(|c| c == &i.checkpoint)
    {
        Some(mx_git::checkpoint::load(rp, &i.checkpoint).map_err(git_failure)?)
    } else {
        None
    };
    let archived_head = match cp.as_ref().and_then(|c| c.head.clone()) {
        Some(h) => Some(h),
        None => mx_git::repo::try_resolve_commit(rp, &i.head_ref).map_err(git_failure)?,
    };
    let branch_ref = format!("refs/heads/{}", i.branch);
    let tip = if mx_git::repo::local_branch_exists(rp, &i.branch).map_err(git_failure)? {
        mx_git::repo::try_resolve_commit(rp, &branch_ref).map_err(git_failure)?
    } else {
        None
    };
    let moved = match (&tip, &archived_head) {
        (Some(t), Some(h)) => t != h,
        _ => false,
    };
    if tip.is_none() {
        // The branch was deleted (deleteBranchOnArchive): recreate it where
        // the archive left it.
        let Some(start) = archived_head.clone() else {
            return Err(Failure {
                code: ErrorReason::NotFound.as_str().to_owned(),
                message: format!(
                    "nothing to restore: the archived state of this workspace was pruned \
                     (archives are kept for 30 days) and its branch {} no longer exists",
                    i.branch
                ),
            });
        };
        Cmd::git(rp)
            .args(["branch", "--no-track", "--", &i.branch, &start])
            .run()
            .map_err(git_failure)?;
    }
    let existing = mx_git::worktree::list_worktrees(rp)
        .map_err(git_failure)?
        .into_iter()
        .any(|w| same_path(&w.path, p));
    if !existing {
        mx_git::worktree::add_worktree_for_branch(rp, p, &i.branch).map_err(git_failure)?;
    }
    mx_git::worktree::exclude_scratch_dir(p).map_err(git_failure)?;
    let Some(cp) = cp else {
        return Ok(RestoreOutcome::NoCheckpoint);
    };
    if !moved {
        let restored = mx_git::checkpoint::restore(p, &cp.id).map_err(git_failure)?;
        return Ok(RestoreOutcome::Exact {
            moved_aside: restored.moved_aside.len(),
        });
    }
    // The branch moved: keep its commits and re-apply what was uncommitted
    // at archive time (the diff from the archived HEAD to the saved files).
    let head = archived_head.unwrap_or_default();
    let patch = Cmd::git(p)
        .args([
            "diff",
            "--binary",
            "--no-color",
            "--no-ext-diff",
            &head,
            &cp.worktree_tree,
        ])
        .run()
        .map_err(git_failure)?;
    if patch.is_empty() {
        return Ok(RestoreOutcome::OnMovedBranch { reapplied: false });
    }
    // `git apply` is all-or-nothing: on a conflict nothing is written.
    let applied = Cmd::git(p)
        .args(["apply", "--binary", "--whitespace=nowarn"])
        .stdin(patch)
        .output()
        .map_err(git_failure)?;
    if applied.success() {
        return Ok(RestoreOutcome::OnMovedBranch { reapplied: true });
    }
    if !existing {
        let _ = mx_git::worktree::remove_worktree(rp, p);
    }
    Err(Failure {
        code: ErrorReason::GitFailed.as_str().to_owned(),
        message: format!(
            "branch {} has new commits since the archive and the archived uncommitted \
             changes do not apply on top of them ({}). Nothing was changed; the archived \
             state is kept in {}. Reset or delete the branch to restore it as archived.",
            i.branch,
            applied.stderr.trim(),
            cp.ref_name
        ),
    })
}

// ---- M3 (§4.6 lifecycle functions; foundation stubs) ------------------------------

/// `workspace.setTargetBranch` (§4.6; agent's `SetTargetBranch`). `None` =
/// the repo's default branch. `INVALID_STATE` when archived; refreshes the
/// workspace's stats.
pub async fn set_target_branch(
    d: &Arc<Daemon>,
    id: &str,
    branch: Option<String>,
) -> ApiResult<Workspace> {
    let (ws, repo, _) = load(d, id).await?;
    if matches!(
        ws.state,
        WorkspaceState::Archived | WorkspaceState::Archiving
    ) {
        return Err(ApiError::invalid_state(
            "the workspace is archived; restore it first",
        ));
    }
    let target = branch
        .map(|b| b.trim().to_owned())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| repo.default_branch.clone());
    // Accept "origin/x" for a remote branch by its plain name.
    let target = target
        .strip_prefix(&format!("{}/", repo.remote))
        .map(str::to_owned)
        .unwrap_or(target);
    let (rp, t, rem) = (
        PathBuf::from(&repo.path),
        target.clone(),
        repo.remote.clone(),
    );
    let known = blocking(move || -> mx_git::Result<bool> {
        let p = mx_git::repo::branch_exists(&rp, &t)?;
        Ok(p.local || p.remote || mx_git::repo::remote_branch_exists(&rp, &rem, &t)?)
    })
    .await?;
    if !known {
        return Err(ApiError::not_found(format!("branch {target} not found")));
    }
    patch(
        d,
        id,
        WorkspacePatch {
            target_branch: Some(target),
            ..Default::default()
        },
    )
    .await?;
    d.refresh_workspace_stats(id).await;
    let (ws, _, _) = load(d, id).await?;
    Ok(ws)
}

/// The workspace's latest setup run (`Workspace.setup`; `none` when it has
/// none recorded).
pub async fn setup_state(
    d: &Arc<Daemon>,
    id: &str,
) -> ApiResult<mx_proto::m3::lifecycle::SetupRun> {
    let wid = id.to_owned();
    let ws = d.store.read_async(move |r| r.get_workspace(&wid)).await?;
    Ok(ws.setup.unwrap_or_default())
}

/// Waits until the workspace's setup is not `running` and returns the run
/// (panel's actions wait for setup).
pub async fn wait_for_setup(
    d: &Arc<Daemon>,
    id: &str,
) -> ApiResult<mx_proto::m3::lifecycle::SetupRun> {
    use mx_proto::m3::lifecycle::SetupRunState;
    loop {
        let run = setup_state(d, id).await?;
        if run.state != SetupRunState::Running || d.is_shutting_down() {
            return Ok(run);
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// Ensures the workspace's slugified directory alias exists after a user
/// rename (§4.6; shell's `workspace.update` calls it): a symlink
/// `<workspacesRoot>/<repo>/<slug>` → the worktree. The folder itself never
/// moves.
pub async fn ensure_alias(d: &Arc<Daemon>, id: &str) -> ApiResult<()> {
    crate::m3::lifecycle::branch::ensure_alias(d, id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_round_trip() {
        let lc = Lifecycle {
            step: step::WORKTREE_ADDED.into(),
            task: Some("Fix it".into()),
            permission_mode: Some(PermissionMode::Plan),
            model: None,
            effort: Some(Effort::High),
            ..Default::default()
        };
        assert_eq!(Lifecycle::parse(Some(&lc.encode())), lc);
        assert_eq!(Lifecycle::parse(Some("created")).step, "created");
        assert_eq!(interrupted_phase(Some(&lc.encode())), "copy");
        assert_eq!(interrupted_phase(None), "worktree");
        assert_eq!(
            interrupted_phase(Some(&lc.with_step(step::RESTORING).encode())),
            "restore"
        );
    }

    #[test]
    fn scratch_seed_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        seed_scratch(dir.path()).unwrap();
        std::fs::write(dir.path().join(".multiplex/todos.md"), "mine").unwrap();
        seed_scratch(dir.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".multiplex/todos.md")).unwrap(),
            "mine"
        );
        assert!(dir.path().join(".multiplex/plans").is_dir());
    }
}
