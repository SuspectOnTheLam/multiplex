//! M4 chat in the session actor (protocols §6.4.3): live compaction state,
//! checkpoints across every root of a project workspace, the managed
//! permission-mode clamp at query start, and the note for a chat forked
//! into another worktree.

use std::path::PathBuf;

use mx_proto::{DiffFile, DiffStats, PermissionMode, Workspace};
use mx_store::{CheckpointPhase, NewCheckpoint, Queries, SessionPatch};
use serde_json::Value;

use super::{Actor, Ctx, checkpoint_id};
use crate::daemon::Daemon;
use crate::error::{ApiResult, blocking};

/// One place turn checkpoints are taken: the worktree and, for a member of
/// a project workspace, the folder its paths are prefixed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    pub dir: Option<String>,
    pub path: PathBuf,
}

/// The checkpoint roots of a workspace (lifecycle's `checkpoint_roots`),
/// with each member's folder name.
pub fn roots(d: &Daemon, ws: &Workspace) -> Vec<Root> {
    let members = crate::m4::lifecycle::members(d, ws);
    crate::m4::lifecycle::checkpoint_roots(d, ws)
        .into_iter()
        .map(|(repo, path)| {
            let dir = repo.map(|r| {
                members
                    .iter()
                    .find(|m| m.repo_id == r)
                    .map(|m| m.dir.clone())
                    .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or(r)
            });
            Root { dir, path }
        })
        .collect()
}

/// A root's paths prefixed with its folder (`<dir>/path`).
pub fn prefixed(dir: Option<&str>, mut files: Vec<DiffFile>) -> Vec<DiffFile> {
    if let Some(dir) = dir {
        for f in &mut files {
            f.path = format!("{dir}/{}", f.path);
            if let Some(o) = f.old_path.as_mut() {
                *o = format!("{dir}/{o}");
            }
        }
    }
    files
}

/// Whether an SDK message changes `Session.compacting`: `Some(true)` for a
/// `status: "compacting"`, `Some(false)` for the boundary or a
/// `compact_result` (failed or not), `None` otherwise.
pub fn compacting_change(msg: &Value) -> Option<bool> {
    if msg.get("type").and_then(Value::as_str) != Some("system") {
        return None;
    }
    match msg.get("subtype").and_then(Value::as_str) {
        Some("compact_boundary") => Some(false),
        Some("status") => {
            if msg.get("status").and_then(Value::as_str) == Some("compacting") {
                Some(true)
            } else if msg.get("compact_result").is_some_and(|r| !r.is_null()) {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Restores one root to checkpoint `cp_id`.
///
/// A checkpoint of one of this chat's own turns (`own`), or one saved on
/// the branch the root is on now, is a full restore (files, index, branch
/// and HEAD). A turn copied by a fork into another worktree was saved on
/// the source worktree's branch, which is not this worktree's (and usually
/// checked out over there): only files and index come back, and this
/// worktree's own branch moves back (soft) to the saved commit when that
/// commit is behind it. The source branch is never touched.
pub fn restore_root(
    path: &std::path::Path,
    cp_id: &str,
    own: bool,
) -> mx_git::Result<mx_git::checkpoint::Restored> {
    let saved = mx_git::checkpoint::load(path, cp_id)?;
    let current = mx_git::repo::head_ref(path)?;
    if own || saved.branch == current {
        return mx_git::checkpoint::restore(path, cp_id);
    }
    let r = mx_git::checkpoint::restore_files(path, cp_id)?;
    if let (Some(head), Some(now)) = (saved.head.as_deref(), mx_git::repo::head_commit(path)?)
        && head != now
        && mx_git::repo::is_ancestor(path, head, &now)?
    {
        mx_git::cmd::Cmd::git(path)
            .args(["reset", "--soft", head])
            .run()?;
    }
    Ok(r)
}

/// The instruction line for a chat that continues a conversation from
/// another worktree.
pub fn moved_note(old_path: &str, new_path: &str) -> String {
    format!(
        "<system_instruction>\nThis chat was forked from another workspace. Earlier messages refer to \
         {old_path}; that worktree belongs to another chat now. From here on, read and edit files \
         only in {new_path}.\n</system_instruction>"
    )
}

impl Actor {
    /// SDK `system` messages that start or end a compaction.
    pub(super) async fn on_system_m4(&mut self, msg: &Value) {
        if let Some(on) = compacting_change(msg) {
            self.set_compacting(on).await;
        }
    }

    /// Stores `Session.compacting` when it changes (a state upsert).
    pub(super) async fn set_compacting(&mut self, on: bool) {
        if self.compacting == on {
            return;
        }
        self.compacting = on;
        let sid = self.id.clone();
        let r = self
            .d
            .store
            .write_async(move |w| {
                w.update_session(
                    &sid,
                    SessionPatch {
                        compacting: Some(on),
                        ..Default::default()
                    },
                )
            })
            .await;
        match r {
            Ok(_) => self.d.state_changed(),
            Err(e) => tracing::warn!(session = %self.id, "could not store compacting: {e}"),
        }
    }

    /// Takes a turn checkpoint in every root under one id and records the
    /// first root's (`workspace.diffTurn` with a `repoId` reads the same id
    /// in that member's repository).
    pub(super) async fn checkpoint(
        &self,
        ctx: &Ctx,
        turn_id: &str,
        phase: CheckpointPhase,
    ) -> ApiResult<String> {
        let cp_id = checkpoint_id(&self.id, turn_id, phase);
        let roots = roots(&self.d, &ctx.ws);
        let mut recorded = None;
        for (i, root) in roots.into_iter().enumerate() {
            let (path, id2) = (root.path.clone(), cp_id.clone());
            match blocking(move || mx_git::checkpoint::save(&path, &id2)).await {
                Ok(cp) => {
                    if recorded.is_none() {
                        recorded = Some(cp);
                    }
                }
                // The primary root decides; a member that cannot be
                // checkpointed (removed meanwhile) is left out.
                Err(e) if i == 0 => return Err(e),
                Err(e) => tracing::warn!(
                    session = %self.id,
                    root = %root.path.display(),
                    "member checkpoint failed: {}",
                    e.message()
                ),
            }
        }
        let Some(cp) = recorded else {
            return Ok(cp_id);
        };
        let new = NewCheckpoint {
            id: None,
            session_id: self.id.clone(),
            turn_id: turn_id.to_owned(),
            phase,
            ref_name: cp.ref_name,
            commit: cp.commit,
        };
        self.d
            .store
            .write_async(move |w| w.record_checkpoint(new))
            .await?;
        Ok(cp_id)
    }

    /// The turn's stats and files across every root (paths of members
    /// prefixed with `<dir>/`), best effort.
    pub(super) async fn turn_diff(
        &self,
        ctx: &Ctx,
        start: &str,
        end: &str,
    ) -> (
        DiffStats,
        Option<Vec<mx_proto::m3::transcript::TurnFile>>,
        bool,
    ) {
        let roots = roots(&self.d, &ctx.ws);
        let (a, b) = (start.to_owned(), end.to_owned());
        let r = blocking(move || {
            let mut stats = DiffStats::default();
            let mut files: Option<Vec<DiffFile>> = None;
            for root in &roots {
                let s = match mx_git::checkpoint::diff_stats(&root.path, &a, &b) {
                    Ok(s) => s,
                    Err(e) if root == &roots[0] => return Err(e),
                    Err(_) => continue,
                };
                stats.files += s.files;
                stats.additions += s.additions;
                stats.deletions += s.deletions;
                if let Ok(f) = mx_git::checkpoint::diff(&root.path, &a, &b) {
                    files
                        .get_or_insert_with(Vec::new)
                        .extend(prefixed(root.dir.as_deref(), f));
                }
            }
            Ok::<_, mx_git::Error>((stats, files))
        })
        .await;
        match r {
            Ok((stats, files)) => {
                let (f, t) = files.map(super::m3::turn_files).unzip();
                (stats, f, t.unwrap_or(false))
            }
            Err(_) => Default::default(),
        }
    }

    /// Restores a turn's start checkpoint in every root. The id comes from
    /// the recorded ref (a turn copied by a fork points at its copy of the
    /// source chat's checkpoint), else the turn's own id; see
    /// [`restore_root`] for copied turns.
    pub(super) async fn restore_turn_start(
        &self,
        ctx: &Ctx,
        turn_id: &str,
    ) -> ApiResult<Vec<mx_git::checkpoint::MovedAside>> {
        let (sid, tid) = (self.id.clone(), turn_id.to_owned());
        let recorded = self
            .d
            .store
            .read_async(move |r| r.get_checkpoint(&sid, &tid, CheckpointPhase::Start))
            .await?;
        let cp = recorded
            .as_ref()
            .and_then(|c| crate::m4::chat::fork::checkpoint_id_from_ref(&c.ref_name))
            .map(str::to_owned)
            .unwrap_or_else(|| checkpoint_id(&self.id, turn_id, CheckpointPhase::Start));
        let own = crate::m4::chat::fork::is_own_checkpoint(&self.id, &cp);
        let roots = roots(&self.d, &ctx.ws);
        let mut moved = Vec::new();
        for (i, root) in roots.into_iter().enumerate() {
            let (path, cp) = (root.path.clone(), cp.clone());
            match blocking(move || restore_root(&path, &cp, own)).await {
                Ok(r) => moved.extend(r.moved_aside.into_iter().map(|mut m| {
                    if let Some(dir) = &root.dir {
                        m.path = format!("{dir}/{}", m.path);
                    }
                    m
                })),
                Err(e) if i == 0 => return Err(e),
                Err(e) => tracing::warn!(
                    session = %self.id,
                    root = %root.path.display(),
                    "member restore failed: {}",
                    e.message()
                ),
            }
        }
        Ok(moved)
    }

    /// The managed clamp of a permission mode (cloud's
    /// `clamp_permission_mode`).
    pub(super) fn clamp_mode(&self, mode: PermissionMode) -> PermissionMode {
        crate::m4::cloud::clamp_permission_mode(&self.d, mode)
    }

    /// For a chat forked into another worktree that has no turn of its own
    /// yet (none, or all rolled back, which takes the conversation back to
    /// before the note): the source worktree's path (the first message
    /// tells the agent it moved).
    pub(super) async fn moved_from(
        &self,
        rec: &mx_store::SessionRecord,
        ctx: &Ctx,
    ) -> Option<String> {
        rec.resume_at.as_ref()?;
        let from = rec.session.forked_from.clone()?;
        let (sid, created) = (self.id.clone(), rec.session.created_at);
        let src = self
            .d
            .store
            .read_async(move |r| {
                // Copied turns keep the source's times, before this chat
                // was created; a turn of its own starts after.
                let own_turn = r.list_events(&sid, false)?.iter().any(|e| {
                    e.ts >= created && matches!(e.event, mx_proto::SessionEvent::TurnStarted { .. })
                });
                if own_turn {
                    return Ok(None);
                }
                let s = r.get_session(&from.session_id)?;
                r.get_workspace(&s.workspace_id).map(Some)
            })
            .await
            .ok()??;
        (src.id != ctx.ws.id && src.path != ctx.ws.path).then_some(src.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compaction_messages() {
        let s = |v: Value| compacting_change(&v);
        assert_eq!(
            s(json!({"type": "system", "subtype": "status", "status": "compacting"})),
            Some(true)
        );
        assert_eq!(
            s(json!({"type": "system", "subtype": "compact_boundary"})),
            Some(false)
        );
        assert_eq!(
            s(
                json!({"type": "system", "subtype": "status", "status": null, "compact_result": "failed"})
            ),
            Some(false)
        );
        assert_eq!(
            s(json!({"type": "system", "subtype": "status", "status": "requesting"})),
            None
        );
        assert_eq!(s(json!({"type": "assistant"})), None);
    }

    #[test]
    fn member_paths_are_prefixed() {
        let f = DiffFile {
            path: "src/a.rs".into(),
            old_path: Some("src/b.rs".into()),
            status: mx_proto::DiffFileStatus::Renamed,
            binary: false,
            additions: 1,
            deletions: 0,
            hunks: vec![],
        };
        let out = prefixed(Some("api"), vec![f.clone()]);
        assert_eq!(out[0].path, "api/src/a.rs");
        assert_eq!(out[0].old_path.as_deref(), Some("api/src/b.rs"));
        assert_eq!(prefixed(None, vec![f.clone()])[0].path, "src/a.rs");
    }
}
