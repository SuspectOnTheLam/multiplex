//! Managed settings in chat (protocols §6.4.3): the permission-mode clamp of
//! `session.create` / `session.setConfig`, the org layer of the
//! first-message prompts, and open chats brought under a lowered
//! `maxPermissionMode`.

use std::sync::{Arc, Weak};
use std::time::Duration;

use mx_proto::{ErrorReason, PermissionMode};
use mx_store::{Queries, SessionPatch};

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// How often open chats are checked against the org limit (the org's
/// settings themselves refresh on their own schedule).
const LIMIT_CHECK: Duration = Duration::from_secs(10);

/// The effective mode under the org's `maxPermissionMode`. With `strict`, a
/// mode above it is refused (`INVALID_STATE` `kind: "managed"`) instead.
pub fn clamp(d: &Daemon, mode: PermissionMode, strict: bool) -> ApiResult<PermissionMode> {
    let effective = crate::m4::cloud::clamp_permission_mode(d, mode);
    if strict && effective != mode {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "managed",
            "your organization does not allow this permission mode",
        ));
    }
    Ok(effective)
}

/// The mode an approved plan moves the chat to: `acceptEdits`, clamped to
/// the org's `maxPermissionMode`. Under a `default` limit the agent keeps
/// asking before edits; under a `plan` limit the chat stays in plan mode.
pub fn plan_approved_mode(d: &Daemon) -> PermissionMode {
    crate::m4::cloud::clamp_permission_mode(d, PermissionMode::AcceptEdits)
}

/// The org's general prompt, if any (it comes before the user's and the
/// repo's in the first message).
pub fn org_general_prompt(d: &Daemon) -> Option<String> {
    crate::m4::cloud::org_prompts(d)
        .general
        .filter(|p| !p.trim().is_empty())
}

/// Watches the org's `maxPermissionMode`: at daemon start, whenever it
/// changes, and on every check while a limit is set, every open chat above
/// it is brought down to it, so the stored mode (`Session.permissionMode`,
/// which the composer shows) is always the effective one, even if some
/// path raised a chat's mode without the clamp.
pub async fn enforce_loop(weak: Weak<Daemon>) {
    let Some(mut shutdown) = weak.upgrade().map(|d| d.shutdown_signal()) else {
        return;
    };
    loop {
        {
            let Some(d) = weak.upgrade() else {
                return;
            };
            if crate::m4::cloud::managed(&d).is_some_and(|m| m.max_permission_mode.is_some()) {
                enforce(&d).await;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(LIMIT_CHECK) => {}
            _ = shutdown.changed() => return,
        }
    }
}

/// Brings every open chat above the org's limit down to it: a running
/// agent through `session.setConfig` (it switches mode at once), a dormant
/// chat in the store.
pub async fn enforce(d: &Arc<Daemon>) {
    let sessions = match d.store.read_async(|r| r.list_sessions(None)).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("managed mode: could not list chats: {e}");
            return;
        }
    };
    let mut stored = false;
    for s in sessions.into_iter().filter(|s| s.closed_at.is_none()) {
        let clamped = crate::m4::cloud::clamp_permission_mode(d, s.permission_mode);
        if clamped == s.permission_mode {
            continue;
        }
        if let Some(h) = d.live_session(&s.id) {
            if let Err(e) = h.set_config(Some(clamped), None, None).await {
                tracing::warn!(session = %s.id, "managed mode: {}", e.message());
            }
            continue;
        }
        let id = s.id.clone();
        let r = d
            .store
            .write_async(move |w| {
                w.update_session(
                    &id,
                    SessionPatch {
                        permission_mode: Some(clamped),
                        ..Default::default()
                    },
                )
            })
            .await;
        match r {
            Ok(_) => stored = true,
            Err(e) => tracing::warn!(session = %s.id, "managed mode: {e}"),
        }
    }
    if stored {
        d.state_changed();
    }
}
