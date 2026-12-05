//! Local API (clients ↔ multiplexd, §2.2 and §2.5): params and results of
//! every method, plus typed method markers in [`methods`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::chat::{ChatItem, Decision};
use crate::entities::{
    ChecksSummary, DiffFile, DiffStats, Effort, Mergeable, PermissionMode, PrState, PrSummary,
    Repo, RepoSettingsPatch, ReviewDecision, Session, Settings, Workspace,
};
use crate::events::Topic;
use crate::m3::chat::{ForkedFrom, UserOrigin};
use crate::m3::cloud::{OrgPlan, OrgRole};
use crate::m3::git::{AutoMerge, MergeQueue, PrDeployment, PrReviewer};
use crate::m3::lifecycle::WorkspaceSourceInput;
use crate::m3::panel::{PtyApp, PtyKind, PtyOpenKind, PtyShellState};
use crate::m3::shared::Section;
use crate::m4::shared::{AgentKind, Project};
pub use crate::rpc::Empty;

fn is_false(b: &bool) -> bool {
    !*b
}

// ---------------------------------------------------------------------------
// hello (§2.2)

/// Kind of client connecting to the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientKind {
    App,
    Cli,
    Relay,
    Test,
}

impl ClientKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            ClientKind::App => "app",
            ClientKind::Cli => "cli",
            ClientKind::Relay => "relay",
            ClientKind::Test => "test",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub kind: ClientKind,
    pub version: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloParams {
    pub protocol: String,
    pub client: ClientInfo,
}

/// Health of the agent sidecar as reported in `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarHealth {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk_version: Option<String>,
    /// Why the sidecar is unavailable (only when `ok` is false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelloResult {
    pub protocol: String,
    pub daemon_version: String,
    pub data_dir: String,
    pub sidecar: SidecarHealth,
    /// M2 capabilities this daemon implements (§2.2); absent on an M1 daemon.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// M3: `"<version>+<git sha>[.dirty]-<unix secs>"`; absent on an M1/M2
    /// daemon (§5.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
}

// ---------------------------------------------------------------------------
// state / settings

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateGetResult {
    pub revision: u64,
    pub repos: Vec<Repo>,
    pub workspaces: Vec<Workspace>,
    pub sessions: Vec<Session>,
    pub settings: Settings,
    /// M3.
    #[serde(default)]
    pub sections: Vec<Section>,
    /// M4 (`projects`); omitted when empty, so M3 snapshots are unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<Project>,
}

// ---------------------------------------------------------------------------
// Common id params

/// `{id}`: repo.remove, repo.branches, workspace.retry/archive/restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdParams {
    pub id: String,
}

/// `{sessionId}`: session.interrupt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionIdParams {
    pub session_id: String,
}

/// `{ptyId}`: pty.attach, pty.close.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyIdParams {
    pub pty_id: String,
}

/// `{workspaceId}`: pty.list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIdParams {
    pub workspace_id: String,
}

// ---------------------------------------------------------------------------
// repo.*

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoAddParams {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoUpdateParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<RepoSettingsPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// M3: `null` clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub display_name: Option<Option<String>>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    /// M3: must name an existing remote (-32602).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoBranchesResult {
    pub local: Vec<String>,
    pub remote: Vec<String>,
    pub default: String,
}

// ---------------------------------------------------------------------------
// workspace.*

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCreateParams {
    /// M4: may be absent (empty) when `projectId` is given.
    #[serde(default)]
    pub repo_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// M2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// M3 (`createFrom`): where the branch comes from; absent = new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<WorkspaceSourceInput>,
    /// M3: draft attachment ids (`draft.addAttachment`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<String>>,
    /// M3: fetch the remote first (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch: Option<bool>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_id: Option<String>,
    /// M4 (`projects`): a multi-repo project (exclusive with `repoId`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// M4 (`harnesses`): the first chat's harness (default `claude`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffScope {
    Branch,
    Uncommitted,
    /// M3: one commit (`commit` names it).
    Commit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffParams {
    pub id: String,
    pub scope: DiffScope,
    /// M3: with scope `commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_whitespace: Option<bool>,
    /// M3: context lines (default 3, max 100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u32>,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffResult {
    pub files: Vec<DiffFile>,
    pub stats: DiffStats,
    /// The commit the diff is taken against.
    pub base: String,
    /// M3: `"origin/main"` or the open PR's base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffTurnParams {
    pub session_id: String,
    pub turn_id: String,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffTurnResult {
    pub files: Vec<DiffFile>,
    pub stats: DiffStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCreatePrParams {
    pub id: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
    /// M2: overrides the target branch for `--base`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

/// `workspace.createPr` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCreatePrResult {
    pub url: String,
    /// M2: the PR as the daemon now knows it (when gh could tell).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UrlResult {
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScriptKind {
    Setup,
    Run,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRunScriptParams {
    pub id: String,
    pub which: ScriptKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyIdResult {
    pub pty_id: String,
}

// ---------------------------------------------------------------------------
// session.*

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCreateParams {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// M2 (default: the previous active session's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// M2 (default: the previous active session's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// M2 (default: the previous active session's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// M3 (`sessionTabs`, default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activate: Option<bool>,
    /// M3 (`sessionFork`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ForkedFrom>,
    /// M4 (`harnesses`): default `claude`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
    /// M4 (`managedSettings`): refuse (`INVALID_STATE` `kind: "managed"`)
    /// instead of clamping the permission mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionItemsParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionItemsResult {
    /// Oldest first.
    pub items: Vec<ChatItem>,
    pub has_more: bool,
}

/// How a `session.send` should be delivered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SendMode {
    /// Use the user's `followUpBehavior`.
    #[default]
    Auto,
    Steer,
    Queue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSendParams {
    pub session_id: String,
    pub text: String,
    /// Makes `send` idempotent.
    pub client_message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SendMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<String>>,
    /// M3: stored on the user item (default `user`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<UserOrigin>,
}

/// What `session.send` did with the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SendDelivery {
    Started,
    Steer,
    Queued,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSendResult {
    pub message_id: String,
    pub delivery: SendDelivery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCancelQueuedParams {
    pub session_id: String,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSetConfigParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// M2: `null` = the model's default effort.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub effort: Option<Option<Effort>>,
    /// M3 (`fastMode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_mode: Option<bool>,
    /// M3 (`usageLimits`): `null` = follow the setting.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub auto_resume: Option<Option<bool>>,
    /// M3 (`linkWorkspaces`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_workspace_ids: Option<Vec<String>>,
    /// M3 (`linkWorkspaces`): absolute, existing directories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_directories: Option<Vec<String>>,
    /// M4 (`managedSettings`): refuse instead of clamping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResolveParams {
    pub session_id: String,
    pub interaction_id: String,
    pub decision: Decision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRollbackParams {
    pub session_id: String,
    pub turn_id: String,
    pub restore_files: bool,
}

// ---------------------------------------------------------------------------
// pty.*

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyOpenParams {
    /// Empty (omitted) for a repository terminal (`repoId`, M3).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace_id: String,
    pub cols: u16,
    pub rows: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// M3 (`ptyMeta`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<PtyOpenKind>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// M3 (`repoTerminal`): a terminal in the repo's main checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// M3: big-terminal preset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
}

/// `pty.list` (M3 adds `repoId`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyListParams {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyOpenResult {
    pub pty_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_b64: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyAttachResult {
    pub snapshot_b64: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyInfo {
    pub pty_id: String,
    pub title: String,
    pub running: bool,
    /// M3 (`ptyMeta`).
    #[serde(default)]
    pub kind: PtyKind,
    /// M3: `"Terminal 2"`, `"Setup"`, `"Run: dev server"`.
    #[serde(default)]
    pub label: String,
    /// M3: N in "Terminal N" for shells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// M3: the foreground process name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    /// M3: a read-only snapshot from before a daemon restart.
    #[serde(default, skip_serializing_if = "is_false")]
    pub restored: bool,
    #[serde(default)]
    pub ports: Vec<u16>,
    #[serde(default)]
    pub urls: Vec<String>,
    /// M3: GUI apps launched from this PTY's process tree.
    #[serde(default)]
    pub apps: Vec<PtyApp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// M3 panel (shell integration): what the shell is doing; absent for
    /// PTYs without OSC 133 marks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_state: Option<PtyShellState>,
    /// M3 panel (shell integration): the last finished command's status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyListResult {
    pub ptys: Vec<PtyInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyWriteParams {
    pub pty_id: String,
    pub data_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyResizeParams {
    pub pty_id: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyAckParams {
    pub pty_id: String,
    pub bytes: u64,
}

/// The daemon pauses a PTY's output at this many unacked bytes.
pub const PTY_MAX_UNACKED_BYTES: u64 = 1024 * 1024;

// ---------------------------------------------------------------------------
// subscribe / account

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicsParams {
    pub topics: Vec<Topic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInCompleteParams {
    /// The `multiplex://auth/callback?...` URL the app received.
    pub callback_url: String,
}

// ---------------------------------------------------------------------------
// M2 (§2.5 "M2 methods")

/// `models.list` params.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<bool>,
}

/// A model the agent can use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    /// What `session.setConfig` / `workspace.create` take (`"default"`, `"opus"`...).
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Empty: the model has no effort control.
    #[serde(default)]
    pub efforts: Vec<Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<Effort>,
    // M3 chat (`fastMode`): the SDK's `supportsFastMode`; absent = false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_fast_mode: bool,
}

/// Where `models.list` got its list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelSource {
    Agent,
    Cloud,
    Bundled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsListResult {
    pub models: Vec<ModelInfo>,
    pub default_model_id: String,
    pub source: ModelSource,
    pub fetched_at: i64,
}

/// `workspace.update`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceUpdateParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

/// `workspace.files`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFilesParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_dirs: Option<bool>,
}

/// One file (or directory, ending in `/`) of a workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMatch {
    /// Worktree-relative, `/` separators; directories end with `/`.
    pub path: String,
    /// Higher is better; 0 without a query.
    pub score: f64,
    /// Matched positions in `path`, in Unicode scalars, ascending.
    pub indices: Vec<u32>,
    /// Changed on the branch (including uncommitted changes).
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFilesResult {
    pub files: Vec<FileMatch>,
    pub total: u64,
    pub truncated: bool,
}

/// `workspace.readFile`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReadFileParams {
    pub id: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_base64: Option<bool>,
}

/// A file's content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileContent {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    /// A NUL byte in the first 8 KiB, or invalid UTF-8.
    pub binary: bool,
    /// `size > maxBytes`.
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
}

/// What an attachment is made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AttachmentSource {
    /// An absolute path of a regular file.
    Path { path: String },
    /// Pasted bytes (an image).
    Data {
        data_b64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime: Option<String>,
    },
    /// Long pasted text.
    Text { text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AttachmentKind {
    Image,
    Text,
    File,
}

/// A file saved under `.multiplex/attachments/<id>/<name>` in the worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub id: String,
    pub name: String,
    /// Worktree-relative; pass it in `session.send.attachments`.
    pub path: String,
    pub kind: AttachmentKind,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceAddAttachmentParams {
    pub id: String,
    pub name: String,
    pub source: AttachmentSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRemoveAttachmentParams {
    pub id: String,
    pub attachment_id: String,
}

/// Where a slash command comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandScope {
    Builtin,
    Project,
    User,
    Plugin,
    Mcp,
}

/// A slash command the agent understands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommandInfo {
    /// Without the slash; namespaced commands use `:`.
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    pub scope: CommandScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandsSource {
    Agent,
    Scan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCommandsResult {
    pub commands: Vec<SlashCommandInfo>,
    pub source: CommandsSource,
}

/// `workspace.gitStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitStatusParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch: Option<bool>,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

/// One commit of a branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitInfo {
    pub sha: String,
    pub subject: String,
    pub author: String,
    /// Commit time (ms).
    pub ts: i64,
}

/// Status letter of an uncommitted file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileChange {
    #[serde(rename = "A")]
    Added,
    #[serde(rename = "M")]
    Modified,
    #[serde(rename = "D")]
    Deleted,
    #[serde(rename = "R")]
    Renamed,
    /// Unmerged (conflicted).
    #[serde(rename = "U")]
    Unmerged,
    #[serde(rename = "?")]
    Untracked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UncommittedFile {
    pub path: String,
    pub status: FileChange,
    pub staged: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Uncommitted {
    pub staged: u32,
    pub unstaged: u32,
    pub untracked: u32,
    pub conflicted: u32,
    /// At most 200, `.multiplex/` excluded.
    pub files: Vec<UncommittedFile>,
}

/// A git operation in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GitOperation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

/// The branch and working-tree status of a workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    /// `null` when HEAD is detached.
    pub branch: Option<String>,
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub target: String,
    pub target_ref: String,
    pub ahead_of_target: u32,
    pub behind_target: u32,
    /// `targetRef..HEAD`, newest first, at most 50.
    pub commits: Vec<CommitInfo>,
    pub uncommitted: Uncommitted,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<GitOperation>,
    pub has_remote: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<i64>,
}

/// `workspace.commit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCommitParams {
    pub id: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amend: Option<bool>,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCommitResult {
    pub commit: String,
    /// The commit's subject line.
    pub summary: String,
    pub stats: DiffStats,
}

/// `workspace.push`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePushParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_with_lease: Option<bool>,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePushResult {
    pub upstream: String,
    pub pushed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncSource {
    Target,
    Upstream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncStrategy {
    Rebase,
    Merge,
}

/// `workspace.sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSyncParams {
    pub id: String,
    pub source: SyncSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<SyncStrategy>,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncOutcome {
    UpToDate,
    Updated,
    Conflicts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub outcome: SyncOutcome,
    pub strategy: SyncStrategy,
    pub head: String,
    /// With `conflicts`: the operation was aborted, nothing changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicted_files: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            MergeMethod::Squash => "squash",
            MergeMethod::Merge => "merge",
            MergeMethod::Rebase => "rebase",
        }
    }
}

/// State of one PR check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckState {
    Success,
    Failure,
    Pending,
    Skipped,
    Cancelled,
    Neutral,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrCheck {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    pub state: CheckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    /// M3: GitHub Actions run id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    /// M3: GitHub Actions job id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<u64>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// The full state of a workspace's PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrStatus {
    pub number: u64,
    pub url: String,
    pub title: String,
    pub state: PrState,
    pub base: String,
    pub head: String,
    pub head_sha: String,
    pub mergeable: Mergeable,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<ReviewDecision>,
    pub checks: Vec<PrCheck>,
    pub checks_summary: ChecksSummary,
    /// From the repository settings, preferred first.
    pub allowed_merge_methods: Vec<MergeMethod>,
    pub additions: u64,
    pub deletions: u64,
    pub updated_at: i64,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_merge: Option<AutoMerge>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_queue: Option<MergeQueue>,
    /// M3.
    #[serde(default)]
    pub reviewers: Vec<PrReviewer>,
    /// M3.
    #[serde(default)]
    pub deployments: Vec<PrDeployment>,
    /// M3: `"owner/name"` when the head is a fork.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_repository: Option<String>,
    // M3 git: whether gh's account opened this PR (GitHub refuses
    // approving one's own PR, so the app hides Approve).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_did_author: Option<bool>,
}

impl PrStatus {
    /// The `Workspace.pr` summary of this status, stamped `at`.
    pub fn summary(&self, at: i64) -> PrSummary {
        PrSummary {
            number: self.number,
            url: self.url.clone(),
            title: self.title.clone(),
            state: self.state,
            checks: self.checks_summary,
            review_decision: self.review_decision,
            mergeable: self.mergeable,
            updated_at: at,
            // M4 (L10, git): copy `self.merge_queue` once `prMergeQueue`
            // ships; M3 summaries carry none.
            merge_queue: None,
        }
    }
}

/// `workspace.prStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrStatusParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<bool>,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrStatusResult {
    /// `null` when the branch has no PR.
    pub pr: Option<PrStatus>,
    pub fetched_at: i64,
}

/// `workspace.mergePr`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMergePrParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<MergeMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_branch: Option<bool>,
    /// M4 (`memberGit`): a member of a project workspace (default: the
    /// primary). `NOT_FOUND` `kind: "member"` for a repo that is not one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMergePrResult {
    pub pr: PrStatus,
}

/// `session.toolOutput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolOutputParams {
    pub session_id: String,
    pub tool_use_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionToolOutputResult {
    pub output: String,
    /// Cut at 1 MiB.
    pub truncated: bool,
}

/// `session.updateQueued`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUpdateQueuedParams {
    pub session_id: String,
    pub message_id: String,
    pub text: String,
}

/// `session.promoteQueued`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPromoteQueuedParams {
    pub session_id: String,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPromoteQueuedResult {
    pub delivery: SendDelivery,
}

/// How a context-usage category counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContextCategoryKind {
    Used,
    Free,
    Buffer,
    Deferred,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextCategory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub tokens: u64,
    pub kind: ContextCategoryKind,
}

/// The live agent's context window usage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub total_tokens: u64,
    pub max_tokens: u64,
    /// 0–100.
    pub percentage: f64,
    pub model: String,
    pub categories: Vec<ContextCategory>,
}

/// `agent.status` params.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatusParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<bool>,
}

/// How the agent is signed in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuth {
    pub logged_in: bool,
    /// `firstParty`, `bedrock`, `vertex`, `foundry`, `gateway`, or another provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// `subscription`, `apiKey` or `external`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_type: Option<String>,
}

/// Whether the agent (Claude Code) is usable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_path: Option<String>,
    #[serde(default)]
    pub auth: AgentAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub checked_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountUser {
    pub id: String,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgKind {
    Personal,
    Team,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountOrg {
    pub id: String,
    pub name: String,
    pub kind: OrgKind,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<OrgPlan>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<OrgRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountDevice {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
    pub current: bool,
}

/// `account.me`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountMe {
    pub user: AccountUser,
    pub orgs: Vec<AccountOrg>,
    pub devices: Vec<AccountDevice>,
}

// ---------------------------------------------------------------------------
// Method markers

/// Typed markers for every local-API method (see [`crate::rpc::RpcMethod`]),
/// and the `event` notification.
pub mod methods {
    use super::*;
    use crate::events::Event;
    use crate::rpc::{rpc_method, rpc_notification};

    rpc_method!(Hello, "hello", HelloParams, HelloResult);
    rpc_method!(StateGet, "state.get", Empty, StateGetResult);
    rpc_method!(
        SettingsUpdate,
        "settings.update",
        crate::entities::SettingsPatch,
        Settings
    );
    rpc_method!(RepoAdd, "repo.add", RepoAddParams, Repo);
    rpc_method!(RepoUpdate, "repo.update", RepoUpdateParams, Repo);
    rpc_method!(
        RepoRemove,
        "repo.remove",
        crate::m3::lifecycle::RepoRemoveParams,
        Empty
    );
    rpc_method!(RepoBranches, "repo.branches", IdParams, RepoBranchesResult);
    rpc_method!(
        WorkspaceCreate,
        "workspace.create",
        WorkspaceCreateParams,
        Workspace
    );
    rpc_method!(WorkspaceRetry, "workspace.retry", IdParams, Workspace);
    rpc_method!(
        WorkspaceArchive,
        "workspace.archive",
        crate::m3::lifecycle::WorkspaceArchiveParams,
        Workspace
    );
    rpc_method!(
        WorkspaceRestore,
        "workspace.restore",
        crate::m3::lifecycle::WorkspaceRestoreParams,
        Workspace
    );
    rpc_method!(
        WorkspaceDiff,
        "workspace.diff",
        WorkspaceDiffParams,
        WorkspaceDiffResult
    );
    rpc_method!(
        WorkspaceDiffTurn,
        "workspace.diffTurn",
        WorkspaceDiffTurnParams,
        WorkspaceDiffTurnResult
    );
    rpc_method!(
        WorkspaceCreatePr,
        "workspace.createPr",
        WorkspaceCreatePrParams,
        WorkspaceCreatePrResult
    );
    rpc_method!(
        WorkspaceRunScript,
        "workspace.runScript",
        WorkspaceRunScriptParams,
        PtyIdResult
    );
    rpc_method!(
        SessionCreate,
        "session.create",
        SessionCreateParams,
        Session
    );
    rpc_method!(
        SessionItems,
        "session.items",
        SessionItemsParams,
        SessionItemsResult
    );
    rpc_method!(
        SessionSend,
        "session.send",
        SessionSendParams,
        SessionSendResult
    );
    rpc_method!(
        SessionCancelQueued,
        "session.cancelQueued",
        SessionCancelQueuedParams,
        Empty
    );
    rpc_method!(
        SessionInterrupt,
        "session.interrupt",
        SessionIdParams,
        Empty
    );
    rpc_method!(
        SessionSetConfig,
        "session.setConfig",
        SessionSetConfigParams,
        Session
    );
    rpc_method!(
        SessionResolve,
        "session.resolve",
        SessionResolveParams,
        crate::m3::chat::SessionResolveResult
    );
    rpc_method!(
        SessionRollback,
        "session.rollback",
        SessionRollbackParams,
        Empty
    );
    rpc_method!(PtyOpen, "pty.open", PtyOpenParams, PtyOpenResult);
    rpc_method!(PtyAttach, "pty.attach", PtyIdParams, PtyAttachResult);
    rpc_method!(PtyList, "pty.list", PtyListParams, PtyListResult);
    rpc_method!(PtyWrite, "pty.write", PtyWriteParams, Empty);
    rpc_method!(PtyResize, "pty.resize", PtyResizeParams, Empty);
    rpc_method!(PtyAck, "pty.ack", PtyAckParams, Empty);
    rpc_method!(PtyClose, "pty.close", PtyIdParams, Empty);
    rpc_method!(Subscribe, "subscribe", TopicsParams, Empty);
    rpc_method!(Unsubscribe, "unsubscribe", TopicsParams, Empty);
    rpc_method!(AccountSignInStart, "account.signInStart", Empty, UrlResult);
    rpc_method!(
        AccountSignInComplete,
        "account.signInComplete",
        SignInCompleteParams,
        Settings
    );
    rpc_method!(AccountSignOut, "account.signOut", Empty, Empty);

    // M2.
    rpc_method!(
        ModelsList,
        "models.list",
        ModelsListParams,
        ModelsListResult
    );
    rpc_method!(
        WorkspaceUpdate,
        "workspace.update",
        WorkspaceUpdateParams,
        Workspace
    );
    rpc_method!(
        WorkspaceFiles,
        "workspace.files",
        WorkspaceFilesParams,
        WorkspaceFilesResult
    );
    rpc_method!(
        WorkspaceReadFile,
        "workspace.readFile",
        WorkspaceReadFileParams,
        FileContent
    );
    rpc_method!(
        WorkspaceAddAttachment,
        "workspace.addAttachment",
        WorkspaceAddAttachmentParams,
        Attachment
    );
    rpc_method!(
        WorkspaceRemoveAttachment,
        "workspace.removeAttachment",
        WorkspaceRemoveAttachmentParams,
        Empty
    );
    rpc_method!(
        WorkspaceCommands,
        "workspace.commands",
        IdParams,
        WorkspaceCommandsResult
    );
    rpc_method!(
        WorkspaceGitStatus,
        "workspace.gitStatus",
        WorkspaceGitStatusParams,
        GitStatus
    );
    rpc_method!(
        WorkspaceCommit,
        "workspace.commit",
        WorkspaceCommitParams,
        WorkspaceCommitResult
    );
    rpc_method!(
        WorkspacePush,
        "workspace.push",
        WorkspacePushParams,
        WorkspacePushResult
    );
    rpc_method!(
        WorkspaceSync,
        "workspace.sync",
        WorkspaceSyncParams,
        SyncResult
    );
    rpc_method!(
        WorkspacePrStatus,
        "workspace.prStatus",
        WorkspacePrStatusParams,
        WorkspacePrStatusResult
    );
    rpc_method!(
        WorkspaceMergePr,
        "workspace.mergePr",
        WorkspaceMergePrParams,
        WorkspaceMergePrResult
    );
    rpc_method!(
        SessionContextUsage,
        "session.contextUsage",
        SessionIdParams,
        ContextUsage
    );
    rpc_method!(
        SessionToolOutput,
        "session.toolOutput",
        SessionToolOutputParams,
        SessionToolOutputResult
    );
    rpc_method!(
        SessionUpdateQueued,
        "session.updateQueued",
        SessionUpdateQueuedParams,
        Empty
    );
    rpc_method!(
        SessionPromoteQueued,
        "session.promoteQueued",
        SessionPromoteQueuedParams,
        SessionPromoteQueuedResult
    );
    rpc_method!(
        AgentStatusGet,
        "agent.status",
        AgentStatusParams,
        AgentStatus
    );
    rpc_method!(AccountMeGet, "account.me", Empty, AccountMe);
    rpc_method!(DaemonShutdown, "daemon.shutdown", Empty, Empty);

    rpc_notification!(
        /// `event`: every daemon → client notification (§2.6).
        EventNotification,
        "event",
        Event
    );

    /// Every local-API method name, in the order of §2.5.
    pub const ALL: &[&str] = &[
        "hello",
        "state.get",
        "settings.update",
        "repo.add",
        "repo.update",
        "repo.remove",
        "repo.branches",
        "workspace.create",
        "workspace.retry",
        "workspace.archive",
        "workspace.restore",
        "workspace.diff",
        "workspace.diffTurn",
        "workspace.createPr",
        "workspace.runScript",
        "session.create",
        "session.items",
        "session.send",
        "session.cancelQueued",
        "session.interrupt",
        "session.setConfig",
        "session.resolve",
        "session.rollback",
        "pty.open",
        "pty.attach",
        "pty.list",
        "pty.write",
        "pty.resize",
        "pty.ack",
        "pty.close",
        "subscribe",
        "unsubscribe",
        "account.signInStart",
        "account.signInComplete",
        "account.signOut",
        // M2
        "models.list",
        "workspace.update",
        "workspace.files",
        "workspace.readFile",
        "workspace.addAttachment",
        "workspace.removeAttachment",
        "workspace.commands",
        "workspace.gitStatus",
        "workspace.commit",
        "workspace.push",
        "workspace.sync",
        "workspace.prStatus",
        "workspace.mergePr",
        "session.contextUsage",
        "session.toolOutput",
        "session.updateQueued",
        "session.promoteQueued",
        "agent.status",
        "account.me",
        "daemon.shutdown",
    ];
}
