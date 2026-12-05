//! M3 chat wire types (protocols.md §5.2 and §5.4.3): tabs, fork, focus,
//! usage limits and stats, background tasks, snippets. Owner: chat.

use serde::{Deserialize, Serialize};

use crate::entities::{Effort, Session, Workspace};
use crate::m3::shared::TokenUsage;

// ---------------------------------------------------------------------------
// Entity parts

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TitleSource {
    #[default]
    Workspace,
    Generated,
    User,
}

impl TitleSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            TitleSource::Workspace => "workspace",
            TitleSource::Generated => "generated",
            TitleSource::User => "user",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Workspace, Self::Generated, Self::User]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// `Session.forkedFrom` and `session.create {fork}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkedFrom {
    pub session_id: String,
    pub turn_id: String,
}

/// `Session.waitingFor`: why an idle agent isn't done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WaitingFor {
    Usage,
    BackgroundTasks,
}

impl WaitingFor {
    pub const fn as_str(self) -> &'static str {
        match self {
            WaitingFor::Usage => "usage",
            WaitingFor::BackgroundTasks => "backgroundTasks",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Usage, Self::BackgroundTasks]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// `Settings.loadouts[]` (≤ 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Loadout {
    pub id: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_mode: Option<bool>,
    /// M4: the harness `model` belongs to (protocols §6.4.5). Absent =
    /// `claude`, so M3 loadouts keep their meaning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<crate::m4::shared::AgentKind>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MessageSendKey {
    #[default]
    Enter,
    CmdEnter,
}

/// `UserItem.origin` and `session.send {origin}`: where a user message came
/// from. Absent = `user`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UserOrigin {
    #[default]
    User,
    Suggestion,
    Review,
    FixErrors,
    ResolveConflicts,
    CreatePr,
    CommitAndPush,
    SetupFix,
    HandOff,
    AutoResume,
    RetryInNewChat,
    Dictation,
    AgentTool,
    SlashCommand,
}

// ---------------------------------------------------------------------------
// session.* (tabs)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListParams {
    pub workspace_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListResult {
    /// Open and closed, newest first.
    pub sessions: Vec<Session>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCloseParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionReorderParams {
    pub workspace_id: String,
    pub session_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRenameParams {
    pub session_id: String,
    /// 1–100 chars.
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ForkTarget {
    Tab,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionForkParams {
    pub session_id: String,
    pub turn_id: String,
    pub target: ForkTarget,
    // M4 foundation: for `target: "workspace"` (default `conversation`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<crate::m4::chat::ForkMode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionForkResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Session>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Workspace>,
    // M4 foundation: set when the conversation could not be copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<crate::m4::chat::ForkFallback>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientFocusParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub app_active: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRestartParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}

/// `session.resolve` result (M3; `{}` before).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResolveResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handed_off_session_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Background tasks

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackgroundTaskKind {
    Shell,
    Agent,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackgroundTaskState {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundTask {
    pub id: String,
    pub kind: BackgroundTaskKind,
    pub description: String,
    pub state: BackgroundTaskState,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// Absolute path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionBackgroundTasksResult {
    pub tasks: Vec<BackgroundTask>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStopBackgroundTaskParams {
    pub session_id: String,
    pub task_id: String,
}

// ---------------------------------------------------------------------------
// Queue

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionReorderQueuedParams {
    pub session_id: String,
    pub message_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPauseQueueParams {
    pub session_id: String,
    pub paused: bool,
}

// ---------------------------------------------------------------------------
// Usage

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UsageWindowStatus {
    Allowed,
    Warning,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    pub status: UsageWindowStatus,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UsageStatus {
    Ok,
    Warning,
    Limited,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<UsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day: Option<UsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day_opus: Option<UsageWindow>,
    pub status: UsageStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UsageRange {
    #[default]
    #[serde(rename = "7d")]
    Days7,
    #[serde(rename = "30d")]
    Days30,
    #[serde(rename = "90d")]
    Days90,
}

impl UsageRange {
    pub const fn days(self) -> i64 {
        match self {
            UsageRange::Days7 => 7,
            UsageRange::Days30 => 30,
            UsageRange::Days90 => 90,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageStatsParams {
    pub range: UsageRange,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDay {
    /// `YYYY-MM-DD`, local time.
    pub day: String,
    pub cost_usd: f64,
    pub tokens: u64,
    pub chats: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageByModel {
    pub model: String,
    pub cost_usd: f64,
    pub tokens: u64,
    /// 0–1.
    pub share: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageByWorkspace {
    pub workspace_id: String,
    pub title: String,
    pub deleted: bool,
    pub cost_usd: f64,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageStats {
    pub range: UsageRange,
    pub chats: u32,
    pub turns: u32,
    pub cost_usd: f64,
    pub tokens: TokenUsage,
    pub by_day: Vec<UsageDay>,
    pub by_model: Vec<UsageByModel>,
    pub by_workspace: Vec<UsageByWorkspace>,
}

// ---------------------------------------------------------------------------
// Snippets

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snippet {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    pub body: String,
    pub created_at: i64,
    pub updated_at: i64,
    // M4 foundation: `"user" | "org"` (org snippets are read-only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SnippetSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
}

/// M4: where a snippet comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetSource {
    #[default]
    User,
    Org,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetsListResult {
    pub snippets: Vec<Snippet>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetSaveParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    /// `^[a-z0-9-]{1,32}$`, unique.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    /// ≤ 20,000 chars.
    pub body: String,
}

// ---------------------------------------------------------------------------
// Method markers

pub const METHODS: &[&str] = &[
    "session.list",
    "session.open",
    "session.close",
    "session.activate",
    "session.reorder",
    "session.rename",
    "session.fork",
    "session.markRead",
    "session.markUnread",
    "client.focus",
    "session.restart",
    "session.resumeNow",
    "session.retryInNewChat",
    "session.backgroundTasks",
    "session.stopBackgroundTask",
    "session.reorderQueued",
    "session.pauseQueue",
    "usage.get",
    "usage.stats",
    "snippets.list",
    "snippets.save",
    "snippets.delete",
];

pub mod methods {
    use super::*;
    use crate::local::{IdParams, SessionIdParams};
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(
        SessionList,
        "session.list",
        SessionListParams,
        SessionListResult
    );
    rpc_method!(SessionOpen, "session.open", SessionIdParams, Session);
    rpc_method!(SessionClose, "session.close", SessionCloseParams, Empty);
    rpc_method!(SessionActivate, "session.activate", SessionIdParams, Empty);
    rpc_method!(
        SessionReorder,
        "session.reorder",
        SessionReorderParams,
        Empty
    );
    rpc_method!(
        SessionRename,
        "session.rename",
        SessionRenameParams,
        Session
    );
    rpc_method!(
        SessionFork,
        "session.fork",
        SessionForkParams,
        SessionForkResult
    );
    rpc_method!(SessionMarkRead, "session.markRead", SessionIdParams, Empty);
    rpc_method!(
        SessionMarkUnread,
        "session.markUnread",
        SessionIdParams,
        Empty
    );
    rpc_method!(ClientFocus, "client.focus", ClientFocusParams, Empty);
    rpc_method!(
        SessionRestart,
        "session.restart",
        SessionRestartParams,
        Empty
    );
    rpc_method!(
        SessionResumeNow,
        "session.resumeNow",
        SessionIdParams,
        Empty
    );
    rpc_method!(
        SessionRetryInNewChat,
        "session.retryInNewChat",
        SessionIdParams,
        Session
    );
    rpc_method!(
        SessionBackgroundTasks,
        "session.backgroundTasks",
        SessionIdParams,
        SessionBackgroundTasksResult
    );
    rpc_method!(
        SessionStopBackgroundTask,
        "session.stopBackgroundTask",
        SessionStopBackgroundTaskParams,
        Empty
    );
    rpc_method!(
        SessionReorderQueued,
        "session.reorderQueued",
        SessionReorderQueuedParams,
        Empty
    );
    rpc_method!(
        SessionPauseQueue,
        "session.pauseQueue",
        SessionPauseQueueParams,
        Empty
    );
    rpc_method!(UsageGet, "usage.get", Empty, UsageLimits);
    rpc_method!(UsageStatsGet, "usage.stats", UsageStatsParams, UsageStats);
    rpc_method!(SnippetsList, "snippets.list", Empty, SnippetsListResult);
    rpc_method!(SnippetsSave, "snippets.save", SnippetSaveParams, Snippet);
    rpc_method!(SnippetsDelete, "snippets.delete", IdParams, Empty);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::m4::shared::AgentKind;

    #[test]
    fn loadout_agent_round_trips_and_defaults_to_absent() {
        // An M3 loadout has no agent and keeps none on the way out.
        let m3: Loadout = serde_json::from_str(r#"{"id":"l1","model":"m","effort":"high"}"#).unwrap();
        assert_eq!(m3.agent, None);
        assert_eq!(serde_json::to_string(&m3).unwrap(), r#"{"id":"l1","model":"m","effort":"high"}"#);

        // M4: a Codex loadout keeps its harness through a settings round trip.
        let codex: Loadout = serde_json::from_str(r#"{"id":"l2","model":"gpt-5-codex","agent":"codex"}"#).unwrap();
        assert_eq!(codex.agent, Some(AgentKind::Codex));
        assert_eq!(serde_json::to_value(&codex).unwrap()["agent"], "codex");
    }
}
