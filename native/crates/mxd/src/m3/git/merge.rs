//! Archive on merge (protocols.md §5.4.4 rules; feature `archiveOnMerge`).
//!
//! When the PR poller sees a workspace's PR become merged it emits `notify`
//! (`prMerged`). It archives the workspace when
//! `repo.settings.archiveOnMerge ?? settings.archiveOnMerge` is on, no
//! session of the workspace is working, and no open PR has the workspace's
//! branch as its base; then it sends the toast "PR merged and workspace
//! archived". When an agent was working, the workspace is remembered and
//! looked at again once its sessions go idle.

use std::sync::Arc;
use std::time::Duration;

use mx_proto::m3::shared::ToastLevel;
use mx_proto::{NotifyReason, PrState, WorkspaceState};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::blocking;

/// Why a merged workspace is (not) archived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveDecision {
    Archive,
    Disabled,
    AgentWorking,
    /// Other open PRs build on this branch (or GitHub couldn't tell).
    HasDependents,
    NotReady,
}

/// The archive-on-merge rule, pure.
pub fn decide(
    enabled: bool,
    ready: bool,
    working_sessions: usize,
    dependent_prs: Option<usize>,
) -> ArchiveDecision {
    if !enabled {
        ArchiveDecision::Disabled
    } else if !ready {
        ArchiveDecision::NotReady
    } else if working_sessions > 0 {
        ArchiveDecision::AgentWorking
    } else if dependent_prs != Some(0) {
        ArchiveDecision::HasDependents
    } else {
        ArchiveDecision::Archive
    }
}

/// How often workspaces waiting on a working agent are looked at again.
const RECHECK_EVERY: Duration = Duration::from_secs(5);

/// Called by the poller when a workspace's PR became merged.
pub async fn on_merged(d: &Arc<Daemon>, ws_id: &str) {
    run(d, ws_id, false).await;
}

/// Re-checks the merged workspaces that waited for their agent, until
/// shutdown.
pub fn start(d: &Arc<Daemon>) {
    let d = d.clone();
    tokio::spawn(async move {
        let mut shutdown = d.shutdown_signal();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(RECHECK_EVERY) => {}
                _ = shutdown.changed() => {
                    if *shutdown.borrow() { return; }
                }
            }
            if d.is_shutting_down() {
                return;
            }
            let waiting: Vec<String> =
                d.m3.git
                    .pending_archive
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .cloned()
                    .collect();
            for id in waiting {
                if crate::session::api::working_count(&d, &id).await == 0 {
                    take_pending(&d, &id);
                    run(&d, &id, true).await;
                }
            }
        }
    });
}

fn take_pending(d: &Daemon, ws_id: &str) {
    d.m3.git
        .pending_archive
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(ws_id);
}

/// The decision and its effects. `recheck`: a second look after the agent
/// finished (the user was already notified of the merge).
async fn run(d: &Arc<Daemon>, ws_id: &str, recheck: bool) {
    let wid = ws_id.to_owned();
    let Ok((ws, repo)) = d
        .store
        .read_async(move |r| {
            let ws = r.get_workspace(&wid)?;
            let repo = r.get_repo(&ws.repo_id)?;
            Ok((ws, repo))
        })
        .await
    else {
        return;
    };
    // Still merged (an unlink or relink since then cancels it).
    if recheck && ws.pr.as_ref().is_none_or(|p| p.state != PrState::Merged) {
        return;
    }
    // M4 git: a project workspace is done once the primary's PR and every
    // other member's PR are merged. The members are asked first (after a
    // restart the poller may not have read them yet); one decision runs at
    // a time (a member seen merged meanwhile starts none).
    let _deciding = if crate::m4::git::member::is_project(&ws) {
        if ws.pr.as_ref().is_none_or(|p| p.state != PrState::Merged) {
            return;
        }
        let Some(guard) = d.m4.git.members.begin_decision(&ws.id) else {
            return;
        };
        if !crate::m4::git::member::refresh_for_merge(d, &ws).await {
            return;
        }
        Some(guard)
    } else {
        None
    };
    let number = ws.pr.as_ref().map(|p| p.number).unwrap_or_default();
    let title = format!("PR #{number} merged");
    let Ok(settings) = d.settings().await else {
        return;
    };
    let enabled = repo
        .settings
        .archive_on_merge
        .unwrap_or(settings.m3.archive_on_merge);
    // M4 lifecycle: a project workspace needs it on in every member.
    let enabled =
        crate::m4::lifecycle::project_archive_on_merge(d, &ws, settings.m3.archive_on_merge)
            .unwrap_or(enabled);
    let working = crate::session::api::working_count(d, &ws.id).await;
    let ready = ws.state == WorkspaceState::Ready;
    let dependents = if enabled && ready && working == 0 {
        let gh = crate::m2::gh_config(d).await;
        let (path, branch) = (crate::m4::git::member::primary_path(&ws), ws.branch.clone());
        match blocking(move || mx_git::gh::open_prs_with_base(&path, &branch, &gh)).await {
            Ok(n) => Some(n),
            Err(e) => {
                tracing::info!(workspace = %ws.id, "dependent PRs unknown: {}", e.message());
                None
            }
        }
    } else {
        None
    };
    let decision = decide(enabled, ready, working, dependents);
    tracing::info!(workspace = %ws.id, ?decision, recheck, "PR merged");
    if decision == ArchiveDecision::AgentWorking {
        d.m3.git
            .pending_archive
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ws.id.clone());
    }
    if decision != ArchiveDecision::Archive {
        if recheck {
            return;
        }
        super::super::toast::notify(
            d,
            &ws.id,
            None,
            NotifyReason::PrMerged,
            title,
            Some(ws.title.clone()),
        );
        return;
    }
    match crate::workspace::archive(d, &ws.id).await {
        Ok(_) => {
            super::super::toast::notify(
                d,
                &ws.id,
                None,
                NotifyReason::PrMerged,
                title,
                Some(format!("{} was archived", ws.title)),
            );
            let mut t = super::super::toast::toast(
                ToastLevel::Success,
                "PR merged and workspace archived",
                Some(ws.title.clone()),
            );
            t.workspace_id = Some(ws.id.clone());
            super::super::toast::send(d, t);
        }
        Err(e) => {
            tracing::warn!(workspace = %ws.id, "archive on merge failed: {}", e.message());
            super::super::toast::notify(
                d,
                &ws.id,
                None,
                NotifyReason::PrMerged,
                title,
                Some(ws.title.clone()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        use ArchiveDecision::*;
        assert_eq!(decide(true, true, 0, Some(0)), Archive);
        assert_eq!(decide(false, true, 0, Some(0)), Disabled);
        assert_eq!(decide(true, false, 0, Some(0)), NotReady);
        assert_eq!(decide(true, true, 1, Some(0)), AgentWorking);
        assert_eq!(decide(true, true, 0, Some(2)), HasDependents);
        assert_eq!(decide(true, true, 0, None), HasDependents);
    }
}
