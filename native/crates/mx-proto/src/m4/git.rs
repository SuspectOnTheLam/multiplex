//! M4 git wire types (protocols.md §6.4.2): stacked PRs. Owner: git.
//! `repoId?` on the M2/M3 `workspace.*` git methods is a field of those
//! params; `PrSummary.mergeQueue` is in `entities.rs`.

use serde::{Deserialize, Serialize};

use crate::entities::PrSummary;

/// `StackEntry.state`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StackEntryState {
    #[default]
    Open,
    Merged,
    Archived,
    #[serde(other)]
    Unknown,
}

/// One workspace of a stack (`stack.get`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackEntry {
    pub workspace_id: String,
    pub short_id: u64,
    pub title: String,
    pub branch: String,
    pub parent_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrSummary>,
    /// The parent tip is not an ancestor of this branch.
    #[serde(default)]
    pub needs_restack: bool,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    #[serde(default)]
    pub state: StackEntryState,
}

/// `{id, repoId?}`: the M4 form of `IdParams` for the M2/M3 git methods
/// that take only an id (`prUnlink`, `rerunChecks`, `reviewThreads`,
/// `mergeCheck`). Wire-compatible with `{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberIdParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

/// `{workspaceId}`: stack.get, stack.restack, stack.detach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackWorkspaceParams {
    pub workspace_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackGetResult {
    /// Root first.
    pub entries: Vec<StackEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackSubmitParams {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
}

/// A restack stopped by a conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackConflict {
    pub workspace_id: String,
    pub files: Vec<String>,
}

/// `Job.result` of a `restack` job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackRestackResult {
    pub restacked: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<StackConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackPr {
    pub workspace_id: String,
    pub number: u64,
    pub url: String,
    pub created: bool,
}

/// `Job.result` of a `stackSubmit` job.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackSubmitResult {
    pub prs: Vec<StackPr>,
    /// Open entries that got no PR: no commits on top of their base yet, or
    /// gh failed for that one (the others still got theirs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<StackSkipped>,
}

/// A stack entry `stack.submit` left without a PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackSkipped {
    pub workspace_id: String,
    /// `"noCommits"` or `"failed"`.
    pub kind: String,
    /// What happened, for people.
    pub reason: String,
}

/// Markers of the managed block in each stacked PR body.
pub const STACK_BLOCK_START: &str = "<!-- multiplex-stack -->";
pub const STACK_BLOCK_END: &str = "<!-- /multiplex-stack -->";
/// The deepest stack `workspace.create {source: stack}` allows.
pub const MAX_STACK_DEPTH: usize = 8;

pub const METHODS: &[&str] = &["stack.get", "stack.restack", "stack.submit", "stack.detach"];

pub mod methods {
    use super::*;
    use crate::entities::Workspace;
    use crate::m3::shared::Job;
    use crate::rpc::rpc_method;

    rpc_method!(StackGet, "stack.get", StackWorkspaceParams, StackGetResult);
    rpc_method!(StackRestack, "stack.restack", StackWorkspaceParams, Job);
    rpc_method!(StackSubmit, "stack.submit", StackSubmitParams, Job);
    rpc_method!(StackDetach, "stack.detach", StackWorkspaceParams, Workspace);
}
