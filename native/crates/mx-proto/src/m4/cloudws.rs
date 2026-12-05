//! M4 cloud-workspace wire types (protocols.md §6.4.9). Owner: cloudws.

use serde::{Deserialize, Serialize};

use crate::chat::ChatItem;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudWorkspaceState {
    #[default]
    Initializing,
    Starting,
    Running,
    Sleeping,
    Archived,
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudWorkspaceFailure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudWorkspace {
    pub id: String,
    pub org_id: String,
    pub repo_url: String,
    pub branch: String,
    pub title: String,
    pub state: CloudWorkspaceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<CloudWorkspaceFailure>,
    pub session_id: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// The task the workspace was created with (Worker as built; absent
    /// from older servers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The model it runs, when one was chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// What the container last reported about its checkout (cloudws, as
/// built): work that no remote has and that stopping the container loses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudCheckout {
    /// Uncommitted changes.
    #[serde(default)]
    pub dirty: bool,
    /// Commits on no remote branch.
    #[serde(default)]
    pub unpushed_commits: u64,
}

/// The newest kept changes, counted (`cloudws.items`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudChangesSummary {
    pub files: u64,
    pub additions: u64,
    pub deletions: u64,
    pub at: i64,
}

/// One file of a change run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudChangedFile {
    pub path: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

/// What one container generation changed relative to the remote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudChangeRun {
    pub generation: u64,
    pub at: i64,
    /// The newest commit the remote had (the patch's base).
    #[serde(default)]
    pub base: String,
    pub files: Vec<CloudChangedFile>,
    /// `git apply`-able; empty when `truncated`.
    #[serde(default)]
    pub patch: String,
    /// Too large to keep: only the file list.
    #[serde(default)]
    pub truncated: bool,
}

/// `cloudws.changes`: newest container generation first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudwsChangesResult {
    pub runs: Vec<CloudChangeRun>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudwsListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudwsListResult {
    pub workspaces: Vec<CloudWorkspace>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudwsCreateParams {
    /// https only.
    pub repo_url: String,
    pub branch: String,
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudwsItemsParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudwsItemsResult {
    pub items: Vec<ChatItem>,
    pub revision: u64,
    /// The cloud session's status (cloudws, as built): `working` while a
    /// turn runs, so the composer offers Queue and Steer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<crate::entities::SessionStatus>,
    /// The checkout's unsaved work, once the container reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<CloudCheckout>,
    /// The newest kept changes (`cloudws.changes` has them), once any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<CloudChangesSummary>,
}

/// `cloudws.send {mode}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudSendMode {
    #[default]
    Queue,
    Steer,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudwsSendParams {
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<CloudSendMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudwsSendResult {
    pub message_id: String,
}

pub const METHODS: &[&str] = &[
    "cloudws.list",
    "cloudws.create",
    "cloudws.get",
    "cloudws.items",
    "cloudws.send",
    "cloudws.sleep",
    "cloudws.wake",
    "cloudws.archive",
    "cloudws.changes",
];

pub mod methods {
    use super::*;
    use crate::local::IdParams;
    use crate::rpc::rpc_method;

    rpc_method!(
        CloudwsList,
        "cloudws.list",
        CloudwsListParams,
        CloudwsListResult
    );
    rpc_method!(
        CloudwsCreate,
        "cloudws.create",
        CloudwsCreateParams,
        CloudWorkspace
    );
    rpc_method!(CloudwsGet, "cloudws.get", IdParams, CloudWorkspace);
    rpc_method!(
        CloudwsItems,
        "cloudws.items",
        CloudwsItemsParams,
        CloudwsItemsResult
    );
    rpc_method!(
        CloudwsSend,
        "cloudws.send",
        CloudwsSendParams,
        CloudwsSendResult
    );
    rpc_method!(CloudwsSleep, "cloudws.sleep", IdParams, CloudWorkspace);
    rpc_method!(CloudwsWake, "cloudws.wake", IdParams, CloudWorkspace);
    rpc_method!(CloudwsArchive, "cloudws.archive", IdParams, CloudWorkspace);
    rpc_method!(
        CloudwsChanges,
        "cloudws.changes",
        IdParams,
        CloudwsChangesResult
    );
}
