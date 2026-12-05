//! Sidecar protocol: multiplexd ↔ mx-agent (§3).
//!
//! Bootstrap is two plain JSON lines ([`SidecarBoot`] then [`SidecarReady`]);
//! after that both directions speak JSON-RPC over stdin/stdout.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::entities::{Effort, PermissionMode};
pub use crate::local::{AgentStatus, ContextUsage};
use crate::local::{ModelInfo, SlashCommandInfo};
pub use crate::m3::agent::{McpStatus, McpStatusResult};
use crate::m4::shared::{AgentKind, HarnessSpec};
pub use crate::rpc::Empty;

// ---------------------------------------------------------------------------
// Bootstrap

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogLevel {
    Trace,
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

/// The one line the daemon writes to the sidecar's stdin first:
/// `{"protocol":"mx-sidecar-v1","logLevel":"info","claudePath":null}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarBoot {
    pub protocol: String,
    pub log_level: LogLevel,
    /// Path to a Claude Code binary; `null` uses the SDK's bundled one.
    #[serde(default)]
    pub claude_path: Option<String>,
}

impl SidecarBoot {
    pub fn new(log_level: LogLevel, claude_path: Option<String>) -> Self {
        SidecarBoot {
            protocol: crate::PROTOCOL_SIDECAR.to_owned(),
            log_level,
            claude_path,
        }
    }
}

/// The one line the sidecar answers with on stdout:
/// `{"ready":true,"protocol":"mx-sidecar-v1","version":"0.1.0","sdkVersion":"0.3.334"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarReady {
    pub ready: bool,
    pub protocol: String,
    pub version: String,
    pub sdk_version: String,
}

// ---------------------------------------------------------------------------
// Daemon → sidecar requests (§3.1)

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStartParams {
    pub session_id: String,
    pub cwd: String,
    pub permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// M2: the SDK `effort` query option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// SDK session id to resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_session_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_session: Option<bool>,
    #[serde(default)]
    pub additional_directories: Vec<String>,
    #[serde(default)]
    pub allowed_write_roots: Vec<String>,
    #[serde(default)]
    pub system_prompt_append: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// M3: managed MCP servers by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
    /// M3: the built-in `multiplex` MCP server's tools (empty = no server).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub multiplex_tools: Vec<MultiplexToolDef>,
    /// M3: SDK plugins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<PluginRef>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_mode: Option<bool>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_style: Option<String>,
    /// M3: Claude in Chrome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chrome: Option<bool>,
    /// M4: the harness (absent = `claude`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentKind>,
    /// M4: the binary of a non-Claude harness (`m4::agent::harness_for`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpServerType {
    #[default]
    Http,
    Sse,
}

/// One remote MCP server handed to the SDK (`mcpServers[name]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    #[serde(rename = "type")]
    pub kind: McpServerType,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
}

/// A tool of the in-process `multiplex` MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiplexToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema of the input.
    pub input_schema: Value,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginType {
    #[default]
    Local,
}

/// An SDK plugin (`{type: "local", path}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRef {
    #[serde(rename = "type")]
    pub kind: PluginType,
    pub path: String,
}

/// `session.setFastMode` (M3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetFastModeParams {
    pub session_id: String,
    pub fast_mode: bool,
}

/// `session.setFastMode` result: `false` = the daemon restarts the query
/// when idle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetFastModeResult {
    pub applied: bool,
}

/// `session.mcpReconnect` (M3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpReconnectParams {
    pub session_id: String,
    pub name: String,
}

/// `session.stopTask` (M3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopTaskParams {
    pub session_id: String,
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopTaskResult {
    pub stopped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarSendParams {
    pub session_id: String,
    /// Becomes the SDK user message's `uuid`.
    pub message_id: String,
    pub text: String,
    pub steer: bool,
}

/// `{sessionId}`: session.interrupt, session.stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionIdParams {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPermissionModeParams {
    pub session_id: String,
    pub mode: PermissionMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPermissionModeResult {
    /// The mode now in effect.
    pub mode: PermissionMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetModelParams {
    pub session_id: String,
    pub model: String,
}

/// `session.setEffort` (M2). `effort: null` goes back to the model default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetEffortParams {
    pub session_id: String,
    pub effort: Option<Effort>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetEffortResult {
    /// False when the SDK refused it live (it applies at the next start).
    pub applied: bool,
}

/// `session.commands` result (M2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCommandsResult {
    pub commands: Vec<SlashCommandInfo>,
}

/// `catalog.models` result (M2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModelsResult {
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteParams {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteResult {
    pub text: String,
}

// ---------------------------------------------------------------------------
// Sidecar → daemon notifications (§3.2)

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessageParams {
    pub session_id: String,
    /// Raw SDK message, unmodified.
    pub message: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EndReason {
    Closed,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEndedParams {
    pub session_id: String,
    pub reason: EndReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `{sessionId, messageId}`: session.steerReceipt, session.steerUnconsumed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteerParams {
    pub session_id: String,
    pub message_id: String,
}

// ---------------------------------------------------------------------------
// Sidecar → daemon requests (§3.3)

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionParams {
    pub session_id: String,
    pub tool_name: String,
    pub input: Value,
    pub tool_use_id: String,
    /// SDK `PermissionUpdate[]`, opaque.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestions: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_path: Option<String>,
}

/// The SDK's `PermissionResult`, tagged on `behavior`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "behavior",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PermissionResult {
    Allow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_input: Option<Value>,
        /// SDK `PermissionUpdate[]`, opaque.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_permissions: Option<Vec<Value>>,
    },
    Deny {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interrupt: Option<bool>,
    },
}

/// Default deny message (§2.8).
pub const DEFAULT_DENY_MESSAGE: &str = "The user declined.";

impl PermissionResult {
    /// Allow with the original input.
    pub fn allow() -> Self {
        PermissionResult::Allow {
            updated_input: None,
            updated_permissions: None,
        }
    }

    pub fn allow_with_input(input: Value) -> Self {
        PermissionResult::Allow {
            updated_input: Some(input),
            updated_permissions: None,
        }
    }

    /// Allow plus permission updates (e.g. retargeted suggestions).
    pub fn allow_with_permissions(updates: Vec<Value>) -> Self {
        PermissionResult::Allow {
            updated_input: None,
            updated_permissions: Some(updates),
        }
    }

    pub fn deny(message: impl Into<String>) -> Self {
        PermissionResult::Deny {
            message: message.into(),
            interrupt: None,
        }
    }

    pub fn deny_and_interrupt(message: impl Into<String>) -> Self {
        PermissionResult::Deny {
            message: message.into(),
            interrupt: Some(true),
        }
    }

    pub fn is_allow(&self) -> bool {
        matches!(self, PermissionResult::Allow { .. })
    }
}

/// Where SDK permission updates are saved (`PermissionUpdate.destination`).
pub mod destination {
    /// `allowSession`.
    pub const SESSION: &str = "session";
    /// `allowAlways`.
    pub const LOCAL_SETTINGS: &str = "localSettings";
}

/// Copies SDK `suggestions` with every object's `destination` set to
/// `destination` (see [`destination`]). Non-object entries are dropped.
pub fn retarget_suggestions(suggestions: &[Value], destination: &str) -> Vec<Value> {
    suggestions
        .iter()
        .filter_map(|s| {
            let mut s = s.clone();
            let obj = s.as_object_mut()?;
            obj.insert("destination".into(), Value::String(destination.to_owned()));
            Some(s)
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolGateParams {
    pub session_id: String,
    pub tool_name: String,
    pub tool_use_id: String,
}

/// `tool.call` (M3, sidecar → daemon): one call of a built-in `multiplex`
/// MCP tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallParams {
    pub session_id: String,
    /// The tool name without the `mcp__multiplex__` prefix.
    pub tool: String,
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
}

/// One `tool.call` result content block (MCP `CallToolResult.content[]`).
/// M4 adds images (`{type: "image", data, mimeType}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ToolContent {
    Text {
        text: String,
    },
    /// M4: base64 image data.
    Image {
        data: String,
        mime_type: String,
    },
}

impl ToolContent {
    pub fn text(text: impl Into<String>) -> Self {
        ToolContent::Text { text: text.into() }
    }

    pub fn image(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        ToolContent::Image {
            data: data.into(),
            mime_type: mime_type.into(),
        }
    }

    /// The text of a text block.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            ToolContent::Text { text } => Some(text),
            ToolContent::Image { .. } => None,
        }
    }
}

/// `tool.call` result (MCP `CallToolResult` with text content).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallResult {
    pub content: Vec<ToolContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl ToolCallResult {
    pub fn text(text: impl Into<String>) -> Self {
        ToolCallResult {
            content: vec![ToolContent::text(text)],
            is_error: None,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        ToolCallResult {
            is_error: Some(true),
            ..Self::text(text)
        }
    }
}

// ---------------------------------------------------------------------------
// Method markers

/// Typed markers for every sidecar-protocol method and notification.
pub mod methods {
    use super::*;
    use crate::rpc::{rpc_method, rpc_notification};

    // Daemon → sidecar requests.
    rpc_method!(SessionStart, "session.start", SessionStartParams, Empty);
    rpc_method!(SessionSend, "session.send", SidecarSendParams, Empty);
    rpc_method!(
        SessionInterrupt,
        "session.interrupt",
        SessionIdParams,
        Empty
    );
    rpc_method!(
        SessionSetPermissionMode,
        "session.setPermissionMode",
        SetPermissionModeParams,
        SetPermissionModeResult
    );
    rpc_method!(SessionSetModel, "session.setModel", SetModelParams, Empty);
    rpc_method!(SessionStop, "session.stop", SessionIdParams, Empty);
    rpc_method!(Complete, "complete", CompleteParams, CompleteResult);
    rpc_method!(Shutdown, "shutdown", Empty, Empty);
    // M2.
    rpc_method!(
        SessionSetEffort,
        "session.setEffort",
        SetEffortParams,
        SetEffortResult
    );
    rpc_method!(
        SessionCommands,
        "session.commands",
        SessionIdParams,
        SessionCommandsResult
    );
    rpc_method!(
        SessionContextUsage,
        "session.contextUsage",
        SessionIdParams,
        ContextUsage
    );
    rpc_method!(CatalogModels, "catalog.models", Empty, CatalogModelsResult);
    rpc_method!(AgentStatusGet, "agent.status", Empty, AgentStatus);
    // M3.
    rpc_method!(
        SessionSetFastMode,
        "session.setFastMode",
        SetFastModeParams,
        SetFastModeResult
    );
    rpc_method!(
        SessionMcpStatus,
        "session.mcpStatus",
        SessionIdParams,
        McpStatusResult
    );
    rpc_method!(
        SessionMcpReconnect,
        "session.mcpReconnect",
        McpReconnectParams,
        Empty
    );
    rpc_method!(
        SessionStopTask,
        "session.stopTask",
        StopTaskParams,
        StopTaskResult
    );

    // Sidecar → daemon notifications.
    rpc_notification!(SessionMessage, "session.message", SessionMessageParams);
    rpc_notification!(SessionEnded, "session.ended", SessionEndedParams);
    rpc_notification!(SessionSteerReceipt, "session.steerReceipt", SteerParams);
    rpc_notification!(
        SessionSteerUnconsumed,
        "session.steerUnconsumed",
        SteerParams
    );

    // Sidecar → daemon requests.
    rpc_method!(
        SessionPermission,
        "session.permission",
        PermissionParams,
        PermissionResult
    );
    rpc_method!(SessionToolGate, "session.toolGate", ToolGateParams, Empty);
    // M3.
    rpc_method!(ToolCall, "tool.call", ToolCallParams, ToolCallResult);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retarget() {
        let s = vec![
            json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test"}],"behavior":"allow","destination":"session"}),
            json!("junk"),
        ];
        let out = retarget_suggestions(&s, destination::LOCAL_SETTINGS);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["destination"], "localSettings");
        assert_eq!(out[0]["rules"][0]["toolName"], "Bash");
    }

    #[test]
    fn permission_result_constructors() {
        assert_eq!(
            serde_json::to_value(PermissionResult::allow()).unwrap(),
            json!({"behavior":"allow"})
        );
        assert_eq!(
            serde_json::to_value(PermissionResult::deny(DEFAULT_DENY_MESSAGE)).unwrap(),
            json!({"behavior":"deny","message":"The user declined."})
        );
        assert_eq!(
            serde_json::to_value(PermissionResult::deny_and_interrupt("no")).unwrap(),
            json!({"behavior":"deny","message":"no","interrupt":true})
        );
        assert!(PermissionResult::allow_with_input(json!({})).is_allow());
        assert!(!PermissionResult::deny("x").is_allow());
    }
}
