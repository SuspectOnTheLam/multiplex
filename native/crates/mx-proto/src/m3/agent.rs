//! M3 agent wire types (protocols.md §5.4.6): managed MCP servers, live MCP
//! status, providers, login, output styles. Owner: agent.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Managed MCP servers

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpTransport {
    #[default]
    Http,
    Sse,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpAuth {
    #[default]
    None,
    Oauth,
    Bearer,
    Headers,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpScope {
    #[default]
    User,
    Repo,
    // M4 foundation: an org server (`id: "org:<serverId>"`, read-only
    // except `enabled`).
    Org,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpSource {
    #[default]
    Manual,
    Imported,
    // M4 foundation.
    Org,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpServerStatus {
    Connected,
    NeedsAuth,
    Error,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServer {
    pub id: String,
    /// `^[a-zA-Z0-9_-]{1,40}$`, unique.
    pub name: String,
    pub url: String,
    pub transport: McpTransport,
    pub auth: McpAuth,
    /// Header values are secret.
    pub header_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    pub scope: McpScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    pub enabled: bool,
    pub source: McpSource,
    pub status: McpServerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u32>,
    pub updated_at: i64,
    // M4 foundation: org servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    /// M4: an org server hidden by a local server of the same name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerInput {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<McpTransport>,
    pub auth: McpAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<McpScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// `mcp.update`: `{id} & Partial<McpServerInput>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpUpdateParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<McpTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<McpAuth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<McpScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpListResult {
    pub servers: Vec<McpServer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpConnectResult {
    pub auth_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOauthCompleteParams {
    pub callback_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTestResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpImportTransport {
    Http,
    Sse,
    Stdio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpImportSourceKind {
    ClaudeCode,
    ClaudeCodePlugin,
    ClaudeDesktop,
    Cursor,
    Codex,
    Opencode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportCandidate {
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub transport: McpImportTransport,
    pub source_kind: McpImportSourceKind,
    pub source_file: String,
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Claude Code already loads it through its own settings.
    pub already_loaded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportCandidatesResult {
    pub candidates: Vec<McpImportCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportParams {
    pub keys: Vec<String>,
}

// ---------------------------------------------------------------------------
// Live MCP status (also the sidecar `session.mcpStatus` result)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpLiveStatus {
    Connected,
    Failed,
    NeedsAuth,
    Pending,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpStatusScope {
    Multiplex,
    Managed,
    User,
    Project,
    Local,
    Plugin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatus {
    pub name: String,
    pub status: McpLiveStatus,
    pub tool_count: u32,
    pub scope: McpStatusScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatusResult {
    pub servers: Vec<McpStatus>,
    /// The chat's agent isn't running yet: the daemon checked the servers
    /// the chat will start with itself (`session.mcpStatus` preview).
    #[serde(default, skip_serializing_if = "is_false")]
    pub preview: bool,
    /// A preview whose slower checks are still running; ask again shortly.
    #[serde(default, skip_serializing_if = "is_false")]
    pub checking: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// `session.mcpStatus`: a chat (`sessionId`) or, for a workspace without a
/// chat yet, the workspace (`workspaceId`). `force` checks the previewed
/// servers again instead of using recent results (only `name`, if given).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatusParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub force: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMcpReconnectParams {
    pub session_id: String,
    pub name: String,
}

// ---------------------------------------------------------------------------
// Providers

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderKind {
    #[default]
    Subscription,
    OauthToken,
    ApiKey,
    Bedrock,
    Vertex,
    Foundry,
    Gateway,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderEntry {
    pub kind: ProviderKind,
    pub configured: bool,
    pub label: String,
    /// Non-secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub active: ProviderKind,
    pub providers: Vec<ProviderEntry>,
    /// E.g. `["ANTHROPIC_API_KEY"]` found in the login env.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_imported: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum BedrockAuth {
    Keys {
        access_key_id: String,
        secret_access_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_token: Option<String>,
    },
    ApiKey {
        api_key: String,
    },
    Profile {
        profile: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ProviderInput {
    /// Claude Code's own login.
    Subscription,
    /// `CLAUDE_CODE_OAUTH_TOKEN`.
    OauthToken {
        token: String,
    },
    /// `ANTHROPIC_API_KEY`.
    ApiKey {
        api_key: String,
    },
    Bedrock {
        region: String,
        auth: BedrockAuth,
    },
    Vertex {
        project_id: String,
        region: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credentials_file: Option<String>,
    },
    Foundry {
        resource: String,
        api_key: String,
    },
    /// `ANTHROPIC_BASE_URL` + `ANTHROPIC_AUTH_TOKEN`.
    Gateway {
        base_url: String,
        auth_token: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTestResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLoginStartResult {
    pub login_id: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLoginCompleteParams {
    pub login_id: String,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLoginCancelParams {
    pub login_id: String,
}

// ---------------------------------------------------------------------------
// Output styles

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOutputStylesParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutputStyleSource {
    Builtin,
    User,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputStyle {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub source: OutputStyleSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOutputStylesResult {
    pub styles: Vec<OutputStyle>,
}

// ---------------------------------------------------------------------------
// Method markers

pub const METHODS: &[&str] = &[
    "mcp.list",
    "mcp.add",
    "mcp.update",
    "mcp.remove",
    "mcp.connect",
    "mcp.oauthComplete",
    "mcp.test",
    "mcp.importCandidates",
    "mcp.import",
    "session.mcpStatus",
    "session.mcpReconnect",
    "agent.providers",
    "agent.setProvider",
    "agent.testProvider",
    "agent.loginStart",
    "agent.loginComplete",
    "agent.loginCancel",
    "agent.outputStyles",
];

pub mod methods {
    use super::*;
    use crate::local::{AgentStatus, IdParams};
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(McpList, "mcp.list", Empty, McpListResult);
    rpc_method!(McpAdd, "mcp.add", McpServerInput, McpServer);
    rpc_method!(McpUpdate, "mcp.update", McpUpdateParams, McpServer);
    rpc_method!(McpRemove, "mcp.remove", IdParams, Empty);
    rpc_method!(McpConnect, "mcp.connect", IdParams, McpConnectResult);
    rpc_method!(
        McpOauthComplete,
        "mcp.oauthComplete",
        McpOauthCompleteParams,
        McpServer
    );
    rpc_method!(McpTest, "mcp.test", IdParams, McpTestResult);
    rpc_method!(
        McpImportCandidates,
        "mcp.importCandidates",
        Empty,
        McpImportCandidatesResult
    );
    rpc_method!(McpImport, "mcp.import", McpImportParams, McpListResult);
    rpc_method!(
        SessionMcpStatus,
        "session.mcpStatus",
        McpStatusParams,
        McpStatusResult
    );
    rpc_method!(
        SessionMcpReconnect,
        "session.mcpReconnect",
        SessionMcpReconnectParams,
        Empty
    );
    rpc_method!(AgentProviders, "agent.providers", Empty, ProviderConfig);
    rpc_method!(
        AgentSetProvider,
        "agent.setProvider",
        ProviderInput,
        AgentStatus
    );
    rpc_method!(
        AgentTestProvider,
        "agent.testProvider",
        ProviderInput,
        ProviderTestResult
    );
    rpc_method!(
        AgentLoginStart,
        "agent.loginStart",
        Empty,
        AgentLoginStartResult
    );
    rpc_method!(
        AgentLoginComplete,
        "agent.loginComplete",
        AgentLoginCompleteParams,
        AgentStatus
    );
    rpc_method!(
        AgentLoginCancel,
        "agent.loginCancel",
        AgentLoginCancelParams,
        Empty
    );
    rpc_method!(
        AgentOutputStyles,
        "agent.outputStyles",
        AgentOutputStylesParams,
        AgentOutputStylesResult
    );
}
