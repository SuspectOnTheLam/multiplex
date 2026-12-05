//! Git, M4 (protocols §6.4.2; owner: git): stacked PRs, per-member git of
//! project workspaces, the merge queue in `PrSummary` and checks
//! pagination.
//!
//! - [`member`]: `repoId` on every git method (the M2/M3 handlers resolve
//!   their worktree through it), live `members[].pr` / `stats`, the
//!   "Part of a multi-repo change" PR body line;
//! - [`stack`]: `stack.*`, the parent-merged retarget and the lifecycle
//!   hooks;
//! - [`block`]: managed blocks in PR bodies.

pub mod block;
pub mod member;
pub mod stack;

use std::sync::Arc;

use mx_proto::features::m4 as feat;
use serde_json::Value;

pub use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::ApiResult;
use crate::hub::Client;

/// Git's M4 daemon-wide state.
#[derive(Default)]
pub struct State {
    /// Live PR summaries and stats of project workspace members.
    pub members: member::MemberState,
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    stack::dispatch(d, method, p).await
}

/// `memberGit`, `stacks`, `prMergeQueue`.
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![feat::MEMBER_GIT, feat::STACKS, feat::PR_MERGE_QUEUE]
}

pub fn start(_d: &Arc<Daemon>) {}

pub async fn shutdown(_d: &Arc<Daemon>) {}
