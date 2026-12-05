//! M3 cloud wire types (protocols.md §5.4.7): organizations, members,
//! remote workspaces, pairing, Linear, share links, export. Owner: cloud.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::entities::{DiffStats, PrSummary, SessionStatus, WorkspaceState};
use crate::local::OrgKind;
use crate::m3::shared::WorkspaceStatusLabel;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgPlan {
    #[default]
    Free,
    Pro,
    Team,
    Enterprise,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgRole {
    Owner,
    Admin,
    #[default]
    Member,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Org {
    pub id: String,
    pub name: String,
    pub kind: OrgKind,
    pub plan: OrgPlan,
    pub role: OrgRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgMember {
    pub user_id: String,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub role: OrgRole,
    pub joined_at: i64,
}

// ---------------------------------------------------------------------------
// account.* / org.*

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRevokeDeviceParams {
    pub device_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountExportResult {
    pub json: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgCreateParams {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgRenameParams {
    pub org_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgIdParams {
    pub org_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgMembersResult {
    pub members: Vec<OrgMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgInviteParams {
    pub org_id: String,
    /// `admin` or `member`.
    pub role: OrgRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgInviteResult {
    pub token: String,
    pub url: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgJoinParams {
    /// The token or the invite URL.
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgSetRoleParams {
    pub org_id: String,
    pub user_id: String,
    pub role: OrgRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgRemoveMemberParams {
    pub org_id: String,
    pub user_id: String,
}

// ---------------------------------------------------------------------------
// remote.*

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWorkspace {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_id: Option<u64>,
    pub title: String,
    pub repo_name: String,
    pub branch: String,
    pub state: WorkspaceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<WorkspaceStatusLabel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<DiffStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_status: Option<SessionStatus>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDevice {
    pub device_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    pub workspaces: Vec<RemoteWorkspace>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWorkspacesResult {
    pub devices: Vec<RemoteDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePairingStartResult {
    pub pairing_id: String,
    pub url: String,
    pub qr_png_b64: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePairingCancelParams {
    pub pairing_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_disconnected_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDevicesResult {
    pub devices: Vec<PairedDevice>,
}

/// State in a `remote` `pairing` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PairingState {
    Paired,
    Expired,
    Cancelled,
}

// ---------------------------------------------------------------------------
// linear.*

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearViewer {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearStatus {
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<LinearViewer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearConnectParams {
    pub api_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearIssuesParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_to_me: Option<bool>,
    /// Default 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearIssue {
    pub id: String,
    pub identifier: String,
    pub title: String,
    pub url: String,
    pub state: String,
    pub team: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearIssuesResult {
    pub issues: Vec<LinearIssue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearIssueParams {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinearIssueResult {
    pub issue: LinearIssue,
    pub markdown: String,
}

// ---------------------------------------------------------------------------
// share.*

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShareKind {
    Loadout,
    Theme,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareCreateParams {
    pub kind: ShareKind,
    /// ≤ 32 KiB.
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareCreateResult {
    pub id: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareGetParams {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareGetResult {
    pub kind: ShareKind,
    pub data: Value,
    pub created_at: i64,
}

// ---------------------------------------------------------------------------
// Method markers

pub const METHODS: &[&str] = &[
    "account.revokeDevice",
    "account.export",
    "org.create",
    "org.rename",
    "org.delete",
    "org.members",
    "org.invite",
    "org.join",
    "org.setRole",
    "org.removeMember",
    "org.leave",
    "remote.workspaces",
    "remote.pairingStart",
    "remote.pairingCancel",
    "remote.devices",
    "remote.revoke",
    "linear.status",
    "linear.connect",
    "linear.disconnect",
    "linear.issues",
    "linear.issue",
    "share.create",
    "share.get",
];

pub mod methods {
    use super::*;
    use crate::local::IdParams;
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(
        AccountRevokeDevice,
        "account.revokeDevice",
        AccountRevokeDeviceParams,
        Empty
    );
    rpc_method!(AccountExport, "account.export", Empty, AccountExportResult);
    rpc_method!(OrgCreate, "org.create", OrgCreateParams, Org);
    rpc_method!(OrgRename, "org.rename", OrgRenameParams, Org);
    rpc_method!(OrgDelete, "org.delete", OrgIdParams, Empty);
    rpc_method!(OrgMembers, "org.members", OrgIdParams, OrgMembersResult);
    rpc_method!(OrgInvite, "org.invite", OrgInviteParams, OrgInviteResult);
    rpc_method!(OrgJoin, "org.join", OrgJoinParams, Org);
    rpc_method!(OrgSetRole, "org.setRole", OrgSetRoleParams, OrgMember);
    rpc_method!(
        OrgRemoveMember,
        "org.removeMember",
        OrgRemoveMemberParams,
        Empty
    );
    rpc_method!(OrgLeave, "org.leave", OrgIdParams, Empty);
    rpc_method!(
        RemoteWorkspacesGet,
        "remote.workspaces",
        Empty,
        RemoteWorkspacesResult
    );
    rpc_method!(
        RemotePairingStart,
        "remote.pairingStart",
        Empty,
        RemotePairingStartResult
    );
    rpc_method!(
        RemotePairingCancel,
        "remote.pairingCancel",
        RemotePairingCancelParams,
        Empty
    );
    rpc_method!(RemoteDevices, "remote.devices", Empty, RemoteDevicesResult);
    rpc_method!(RemoteRevoke, "remote.revoke", IdParams, Empty);
    rpc_method!(LinearStatusGet, "linear.status", Empty, LinearStatus);
    rpc_method!(
        LinearConnect,
        "linear.connect",
        LinearConnectParams,
        LinearStatus
    );
    rpc_method!(LinearDisconnect, "linear.disconnect", Empty, Empty);
    rpc_method!(
        LinearIssues,
        "linear.issues",
        LinearIssuesParams,
        LinearIssuesResult
    );
    rpc_method!(
        LinearIssueGet,
        "linear.issue",
        LinearIssueParams,
        LinearIssueResult
    );
    rpc_method!(
        ShareCreate,
        "share.create",
        ShareCreateParams,
        ShareCreateResult
    );
    rpc_method!(ShareGet, "share.get", ShareGetParams, ShareGetResult);
}
