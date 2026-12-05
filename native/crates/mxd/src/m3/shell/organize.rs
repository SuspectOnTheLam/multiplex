//! `workspace.update` (moved from server.rs by foundation, behaviour
//! unchanged) and the §4.6 `organize` (status, section, manual order).

use std::sync::Arc;

use mx_proto::Workspace;
use mx_proto::local::WorkspaceUpdateParams;
use mx_proto::m3::shell::{OrganizeParams, WorkspaceOrganizeManyParams};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// `workspace.update`: rename and pin (§4.6 `update_workspace`).
pub async fn update_workspace(d: &Arc<Daemon>, p: WorkspaceUpdateParams) -> ApiResult<Workspace> {
    let title = match &p.title {
        Some(t) => {
            let t = t.trim();
            let n = t.chars().count();
            if n == 0 || n > 200 {
                return Err(ApiError::invalid_params("title must be 1–200 characters"));
            }
            Some(t.to_owned())
        }
        None => None,
    };
    let id = p.id.clone();
    let pinned = p.pinned;
    let ws = d
        .store
        .write_async(move |w| {
            let ws = w.get_workspace(&id)?;
            let pinned_at = match pinned {
                Some(true) if ws.pinned_at.is_none() => Some(Some(w.now())),
                Some(false) if ws.pinned_at.is_some() => Some(None),
                _ => None,
            };
            if title.is_none() && pinned_at.is_none() {
                return Ok(ws);
            }
            w.update_workspace(
                &id,
                mx_store::WorkspacePatch {
                    title,
                    pinned_at,
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    // M3 fix-lifecycle: a renamed workspace gets a folder alias (§4.6).
    if p.title.is_some()
        && let Err(e) = crate::workspace::ensure_alias(d, &ws.id).await
    {
        tracing::warn!(workspace = %ws.id, "folder alias: {}", e.message());
    }
    Ok(ws)
}

/// Sets a workspace's manual status, section and order (§4.6; agent's
/// `SetWorkspaceStatus` and `MoveWorkspaceToSection` call it). Each field:
/// absent = unchanged, `null` = clear. An unknown section is `NOT_FOUND`.
pub async fn organize(d: &Arc<Daemon>, id: &str, p: OrganizeParams) -> ApiResult<Workspace> {
    let id = id.to_owned();
    let ws = d
        .store
        .write_async(move |w| {
            if let Some(Some(section)) = &p.section_id {
                mx_store::m3::sections::get(w, section)?;
            }
            w.update_workspace(
                &id,
                mx_store::WorkspacePatch {
                    status: p.status,
                    section_id: p.section_id,
                    sort_order: p.sort_order,
                    ..Default::default()
                },
            )
        })
        .await?;
    d.state_changed();
    Ok(ws)
}

/// `workspace.organizeMany`: sets status and/or section on several
/// workspaces in one transaction (Home's bulk bar). Every id must exist; an
/// unknown workspace or section is `NOT_FOUND` and nothing changes.
pub async fn organize_many(d: &Arc<Daemon>, p: WorkspaceOrganizeManyParams) -> ApiResult<()> {
    if p.status.is_none() && p.section_id.is_none() {
        return Ok(());
    }
    d.store
        .write_async(move |w| {
            if let Some(Some(section)) = &p.section_id {
                mx_store::m3::sections::get(w, section)?;
            }
            for id in &p.ids {
                w.update_workspace(
                    id,
                    mx_store::WorkspacePatch {
                        status: p.status,
                        section_id: p.section_id.clone(),
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        })
        .await?;
    d.state_changed();
    Ok(())
}

/// `workspace.reorder`: manual order for one sidebar group. `ids[i]` gets
/// `sortOrder = i`, all in one transaction (one state change). Every id
/// must exist; an unknown workspace is `NOT_FOUND` and nothing changes.
pub async fn reorder(d: &Arc<Daemon>, ids: Vec<String>) -> ApiResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut seen = std::collections::HashSet::new();
    if !ids.iter().all(|id| seen.insert(id.as_str())) {
        return Err(ApiError::invalid_params("ids must not repeat"));
    }
    d.store
        .write_async(move |w| {
            for (i, id) in ids.iter().enumerate() {
                let order = i64::try_from(i).unwrap_or(i64::MAX);
                if w.get_workspace(id)?.sort_order == Some(order) {
                    continue;
                }
                w.update_workspace(
                    id,
                    mx_store::WorkspacePatch {
                        sort_order: Some(Some(order)),
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        })
        .await?;
    d.state_changed();
    Ok(())
}
