//! Chat, M4 (protocols §6.3, §6.4.3; owner: chat): fork with the
//! conversation, the `forked` row, live compaction, multi-repo checkpoints,
//! permission-mode clamping and split tabs (app only). Chat adds no new
//! methods; its M4 work changes M3 handlers in `session/**` and
//! `m3/chat/**`.
//!
//! - [`fork`]: the SDK transcript copy, the copied history and the
//!   `forked` row (used by `session/tabs.rs` and `m3/chat/titles.rs`).
//! - [`managed`]: the permission-mode clamp and the org prompt layer.
//! - Compaction and multi-root checkpoints live in the session actor
//!   (`session/m4.rs`).

pub mod fork;
pub mod managed;

use std::sync::Arc;

use mx_proto::features::m4 as f;
use serde_json::Value;

use super::Params;
use crate::daemon::Daemon;
use crate::error::ApiResult;
use crate::hub::Client;

/// Chat's M4 daemon-wide state.
#[derive(Default)]
pub struct State {}

pub async fn dispatch(
    _d: &Arc<Daemon>,
    _client: &Arc<Client>,
    _method: &str,
    _p: &Params,
) -> Option<ApiResult<Value>> {
    None
}

/// `forkConversation`, `compacting`, `multiRepoCheckpoints`.
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![
        f::FORK_CONVERSATION,
        f::COMPACTING,
        f::MULTI_REPO_CHECKPOINTS,
    ]
}

/// Daemon start: no agent runs yet, so no session is compacting.
pub fn start(d: &Arc<Daemon>) {
    match d.store.write(|w| w.clear_all_compacting()) {
        Ok(ids) if !ids.is_empty() => {
            tracing::info!(sessions = ids.len(), "cleared stale compacting flags");
            d.state_changed();
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("could not clear compacting flags: {e}"),
    }
    // Chats above the org's permission-mode limit come down to it.
    tokio::spawn(managed::enforce_loop(Arc::downgrade(d)));
}

pub async fn shutdown(_d: &Arc<Daemon>) {}
