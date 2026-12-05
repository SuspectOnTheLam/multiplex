//! `workspace.diff` (M3 scopes and options), `workspace.diffTurn`,
//! `workspace.discardFiles`, `workspace.mergeCheck` and the §4.6
//! `diff_text`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mx_proto::Workspace;
use mx_proto::local::{
    DiffScope, WorkspaceDiffParams, WorkspaceDiffResult, WorkspaceDiffTurnParams,
    WorkspaceDiffTurnResult,
};
use mx_proto::m3::git::{
    MergeCheckState, WorkspaceDiscardFilesParams, WorkspaceDiscardFilesResult,
    WorkspaceMergeCheckResult,
};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};
use crate::m4::git::member::{self, Target};

/// The branch a branch diff is taken against: the open PR's base when the
/// daemon knows one, else the workspace's target branch. The base is kept
/// apart from the 30 s PR cache (which pushes and ref changes drop), so the
/// diff doesn't flip between bases while the agent commits.
pub fn diff_target(d: &Daemon, ws: &Workspace) -> String {
    super::pr_base(d, &ws.id).unwrap_or_else(|| ws.target_branch.clone())
}

/// [`diff_target`] of one member of a workspace (M4).
pub fn diff_target_for(d: &Daemon, t: &Target) -> String {
    super::pr_base(d, &t.key()).unwrap_or_else(|| t.ws.target_branch.clone())
}

fn display_ref(path: &Path, target: &str) -> String {
    mx_git::status::target_ref(path, target).unwrap_or_else(|_| target.to_owned())
}

/// `workspace.diff`.
pub async fn workspace_diff(
    d: &Arc<Daemon>,
    p: WorkspaceDiffParams,
) -> ApiResult<WorkspaceDiffResult> {
    let t = member::target(d, &p.id, p.repo_id.as_deref()).await?;
    let path = t.path.clone();
    let context = p.context.unwrap_or(3);
    if context > mx_git::diff::MAX_CONTEXT {
        return Err(ApiError::invalid_params(format!(
            "context must be at most {}",
            mx_git::diff::MAX_CONTEXT
        )));
    }
    let opts = mx_git::diff::DiffOptions {
        ignore_whitespace: p.ignore_whitespace.unwrap_or(false),
        context,
    };
    let target = diff_target_for(d, &t);
    let (r, base_ref) = match p.scope {
        DiffScope::Branch => {
            let pp = path.clone();
            blocking(move || {
                let r = mx_git::diff::branch_diff_with(&pp, &target, opts)?;
                Ok::<_, mx_git::Error>((r, Some(display_ref(&pp, &target))))
            })
            .await?
        }
        DiffScope::Uncommitted => {
            let pp = path.clone();
            blocking(move || {
                let r = mx_git::diff::uncommitted_diff_with(&pp, opts)?;
                Ok::<_, mx_git::Error>((r, Some("HEAD".to_owned())))
            })
            .await?
        }
        DiffScope::Commit => {
            let commit = p
                .commit
                .clone()
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .ok_or_else(|| ApiError::invalid_params("scope \"commit\" needs `commit`"))?;
            let pp = path.clone();
            blocking(move || {
                let r = mx_git::diff::commit_diff(&pp, &commit, opts)?;
                let short = r.base.chars().take(7).collect::<String>();
                Ok::<_, mx_git::Error>((r, Some(short)))
            })
            .await?
        }
    };
    Ok(WorkspaceDiffResult {
        files: r.files,
        stats: r.stats,
        base: r.base,
        base_ref,
    })
}

/// `workspace.diffTurn`: a turn's start → end checkpoint diff (or start →
/// the worktree while the turn runs).
pub async fn diff_turn(
    d: &Arc<Daemon>,
    p: WorkspaceDiffTurnParams,
) -> ApiResult<WorkspaceDiffTurnResult> {
    use mx_store::CheckpointPhase;
    let (sid, tid) = (p.session_id.clone(), p.turn_id.clone());
    let (ws, repo, start, end) = d
        .store
        .read_async(move |r| {
            let s = r.get_session(&sid)?;
            let ws = r.get_workspace(&s.workspace_id)?;
            let repo = r.get_repo(&ws.repo_id)?;
            let start = r.get_checkpoint(&sid, &tid, CheckpointPhase::Start)?;
            let end = r.get_checkpoint(&sid, &tid, CheckpointPhase::End)?;
            Ok((ws, repo, start, end))
        })
        .await?;
    let start = start
        .ok_or_else(|| ApiError::not_found(format!("turn {} has no checkpoint", p.turn_id)))?;
    // M4: a project workspace's turn checkpoints live in each member.
    let worktree = member::view(d, ws.clone(), p.repo_id.as_deref())?.path;
    let cwd = if worktree.is_dir() {
        worktree.clone()
    } else {
        PathBuf::from(&repo.path)
    };
    let files = blocking(move || -> mx_git::Result<Vec<mx_proto::DiffFile>> {
        let from = format!("{}^{{tree}}", start.commit);
        let to = match end {
            Some(e) => format!("{}^{{tree}}", e.commit),
            // A turn still running: compare with the worktree as it is now.
            None => mx_git::worktree_tree(&worktree)?,
        };
        mx_git::diff::diff(&cwd, &from, &to)
    })
    .await?;
    let stats = mx_proto::DiffStats::from_files(&files);
    Ok(WorkspaceDiffTurnResult { files, stats })
}

/// The checkpoint id of a discard (`discard-<uuid>`).
pub fn discard_checkpoint_id() -> String {
    format!("discard-{}", crate::new_id())
}

/// `workspace.discardFiles`: checkpoints the worktree, then puts the
/// `paths` that have uncommitted changes back to HEAD (deleting the ones
/// HEAD doesn't have). Paths without uncommitted changes are left alone;
/// when none had any, nothing is checkpointed and no note is made. The
/// result's `note` is for the agent: the app attaches it to the
/// workspace's next message.
pub async fn discard_files(
    d: &Arc<Daemon>,
    p: WorkspaceDiscardFilesParams,
) -> ApiResult<WorkspaceDiscardFilesResult> {
    let mut paths: Vec<String> = p
        .paths
        .iter()
        .map(|s| s.trim().trim_start_matches("./").to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Err(ApiError::invalid_params("paths must not be empty"));
    }
    if let Some(bad) = paths.iter().find(|p| !mx_git::status::safe_relative(p)) {
        return Err(ApiError::invalid_params(format!(
            "{bad:?} is not a path inside the worktree"
        )));
    }
    let t = member::live(d, &p.id, p.repo_id.as_deref()).await?;
    let (ws, path) = (t.ws.clone(), t.path.clone());
    let _guard = d
        .claim_workspace_wait(&ws.id, std::time::Duration::from_secs(15))
        .await?;
    let cp = discard_checkpoint_id();
    let (pp, cpid, ps) = (path.clone(), cp.clone(), paths.clone());
    let discarded = blocking(move || -> mx_git::Result<Vec<String>> {
        let changed = mx_git::status::changed_paths(&pp, &ps)?;
        if changed.is_empty() {
            return Ok(changed);
        }
        mx_git::checkpoint::save(&pp, &cpid)?;
        mx_git::status::discard_paths(&pp, &changed)
    })
    .await?;
    if discarded.is_empty() {
        return Ok(WorkspaceDiscardFilesResult {
            checkpoint: None,
            discarded,
            note: None,
        });
    }
    let note = discard_note(&discarded, &cp);
    d.m2.workspace_changed(&ws.id);
    d.refresh_workspace_stats(&ws.id).await;
    Ok(WorkspaceDiscardFilesResult {
        checkpoint: Some(cp),
        discarded,
        note: Some(note),
    })
}

/// The note the agent gets after a discard.
pub fn discard_note(paths: &[String], checkpoint: &str) -> String {
    let list = paths
        .iter()
        .map(|p| format!("`{p}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "The user discarded the uncommitted changes to {list}; those files are back to their \
         last committed state (new files were deleted). Re-read them before editing. \
         (Checkpoint {checkpoint} has the previous contents.)"
    )
}

/// `workspace.mergeCheck`: would merging the target branch conflict?
pub async fn merge_check(
    d: &Arc<Daemon>,
    id: &str,
    repo: Option<&str>,
) -> ApiResult<WorkspaceMergeCheckResult> {
    let t = member::live(d, id, repo).await?;
    let path = t.path.clone();
    let target = diff_target_for(d, &t);
    blocking(move || -> mx_git::Result<WorkspaceMergeCheckResult> {
        let target_ref = mx_git::status::target_ref(&path, &target)?;
        let r = mx_git::status::merge_check(&path, &target_ref)?;
        let (state, files) = match r {
            mx_git::status::MergeCheck::Clean => (MergeCheckState::Clean, Vec::new()),
            mx_git::status::MergeCheck::Conflicts(f) => (MergeCheckState::Conflicts, f),
            mx_git::status::MergeCheck::Unknown(why) => {
                tracing::info!("merge check unknown: {why}");
                (MergeCheckState::Unknown, Vec::new())
            }
        };
        Ok(WorkspaceMergeCheckResult {
            state,
            files,
            target_ref,
        })
    })
    .await
}

/// Unified diff text of a workspace (§4.6; agent's `GetWorkspaceDiff`),
/// cut at `max_bytes`. Scope `commit` is not meaningful without a commit
/// and reads as `branch`.
pub async fn diff_text(
    d: &Arc<Daemon>,
    ws_id: &str,
    scope: DiffScope,
    paths: &[String],
    max_bytes: usize,
) -> ApiResult<String> {
    diff_text_member(d, ws_id, None, scope, paths, max_bytes).await
}

/// [`diff_text`] of one member of a project workspace (M4; `None` = the
/// primary).
pub async fn diff_text_member(
    d: &Arc<Daemon>,
    ws_id: &str,
    repo: Option<&str>,
    scope: DiffScope,
    paths: &[String],
    max_bytes: usize,
) -> ApiResult<String> {
    let t = member::target(d, ws_id, repo).await?;
    let path = t.path.clone();
    if let Some(bad) = paths.iter().find(|p| !mx_git::status::safe_relative(p)) {
        return Err(ApiError::invalid_params(format!(
            "{bad:?} is not a path inside the worktree"
        )));
    }
    let target = diff_target_for(d, &t);
    let paths = paths.to_vec();
    blocking(move || -> mx_git::Result<String> {
        let base = match scope {
            DiffScope::Uncommitted => mx_git::diff::base_for_uncommitted(&path)?,
            DiffScope::Branch | DiffScope::Commit => mx_git::diff::base_for_branch(&path, &target)?,
        };
        mx_git::diff::diff_text(&path, &base, None, &paths, max_bytes.max(1024))
    })
    .await
}
