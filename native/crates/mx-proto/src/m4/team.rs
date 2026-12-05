//! M4 team wire types (protocols.md §6.4.6): presence, pokes, workspace
//! sharing, watchers, comments and team notifications. Owner: team.

use serde::{Deserialize, Serialize};

use crate::chat::ChatItem;
use crate::entities::PrSummary;
use crate::m3::shared::WorkspaceStatusLabel;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PresenceState {
    Active,
    Idle,
    #[default]
    #[serde(other)]
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceEntry {
    pub user_id: String,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub state: PresenceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_id: Option<String>,
    pub last_seen_at: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShareAccess {
    #[default]
    Org,
    Users,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedWorkspace {
    /// The share id.
    pub id: String,
    pub org_id: String,
    pub owner_id: String,
    pub owner_login: String,
    pub workspace_id: String,
    pub device_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<WorkspaceStatusLabel>,
    pub access: ShareAccess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_ids: Option<Vec<String>>,
    #[serde(default)]
    pub watching: bool,
    #[serde(default)]
    pub watchers: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_at: Option<i64>,
    #[serde(default)]
    pub mine: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareComment {
    pub id: String,
    pub share_id: String,
    pub user_id: String,
    pub login: String,
    pub body: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TeamNotificationKind {
    Poke,
    Mention,
    Comment,
    Activity,
    Share,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamNotification {
    pub id: String,
    pub org_id: String,
    pub kind: TeamNotificationKind,
    pub actor_id: String,
    pub actor_login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_id: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<i64>,
}

// ---------------------------------------------------------------------------
// Params and results

/// `{orgId?}` (default: the active org): team.presence, team.shared.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamOrgParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamPresenceResult {
    pub members: Vec<PresenceEntry>,
    /// Answered from the cache while offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamPokeParams {
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamShareParams {
    pub workspace_id: String,
    pub access: ShareAccess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamSharedResult {
    pub workspaces: Vec<SharedWorkspace>,
}

/// `{shareId}`: team.sharedItems, team.comments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareIdParams {
    pub share_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamSharedItemsResult {
    pub items: Vec<ChatItem>,
    pub snapshot_at: i64,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamWatchParams {
    pub share_id: String,
    pub watching: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamCommentsResult {
    pub comments: Vec<ShareComment>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamCommentParams {
    pub share_id: String,
    /// ≤ 4,000 chars.
    pub body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamNotificationsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamNotificationsResult {
    pub notifications: Vec<TeamNotification>,
    pub unread: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMarkReadParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMarkReadResult {
    pub unread: u32,
}

/// Max `team.comment` body length.
pub const MAX_COMMENT_CHARS: usize = 4_000;

pub const METHODS: &[&str] = &[
    "team.presence",
    "team.poke",
    "team.share",
    "team.unshare",
    "team.shared",
    "team.sharedItems",
    "team.watch",
    "team.comments",
    "team.comment",
    "team.notifications",
    "team.markRead",
];

pub mod methods {
    use super::*;
    use crate::local::WorkspaceIdParams;
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(
        TeamPresence,
        "team.presence",
        TeamOrgParams,
        TeamPresenceResult
    );
    rpc_method!(TeamPoke, "team.poke", TeamPokeParams, Empty);
    rpc_method!(TeamShare, "team.share", TeamShareParams, SharedWorkspace);
    rpc_method!(TeamUnshare, "team.unshare", WorkspaceIdParams, Empty);
    rpc_method!(TeamShared, "team.shared", TeamOrgParams, TeamSharedResult);
    rpc_method!(
        TeamSharedItems,
        "team.sharedItems",
        ShareIdParams,
        TeamSharedItemsResult
    );
    rpc_method!(TeamWatch, "team.watch", TeamWatchParams, SharedWorkspace);
    rpc_method!(
        TeamComments,
        "team.comments",
        ShareIdParams,
        TeamCommentsResult
    );
    rpc_method!(TeamComment, "team.comment", TeamCommentParams, ShareComment);
    rpc_method!(
        TeamNotifications,
        "team.notifications",
        TeamNotificationsParams,
        TeamNotificationsResult
    );
    rpc_method!(
        TeamMarkRead,
        "team.markRead",
        TeamMarkReadParams,
        TeamMarkReadResult
    );
}
