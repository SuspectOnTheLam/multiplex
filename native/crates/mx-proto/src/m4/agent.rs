//! M4 agent wire types (protocols.md §6.4.5): harnesses (Codex) and config
//! sync. Owner: agent. `Session.agent` is [`crate::m4::shared::AgentKind`];
//! the sidecar `harness` is [`crate::m4::shared::HarnessSpec`].

use serde::{Deserialize, Serialize};

use crate::m3::shared::Job;
pub use crate::m4::shared::{AgentKind, HarnessSpec};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessModel {
    pub id: String,
    pub label: String,
}

/// One agent harness (`agent.harnesses`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Harness {
    /// `"claude" | "codex"`.
    pub id: AgentKind,
    pub name: String,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub experimental: bool,
    #[serde(default)]
    pub models: Vec<HarnessModel>,
    /// Why it is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether a chat can go back to an earlier message (rewind, edit and
    /// resend, fork at a turn). `false` for Codex: those answer
    /// `INVALID_STATE` `kind: "harnessCantRollback"`.
    #[serde(default = "yes")]
    pub supports_rollback: bool,
    /// Codex only: the personality of new Codex chats
    /// (`agent.setCodexPersonality`, or `/personality` in a Codex chat);
    /// absent: Codex's own default (pragmatic).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personality: Option<CodexPersonality>,
}

/// Codex's personality (`-c personality="…"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CodexPersonality {
    /// No personality instructions.
    #[serde(rename = "none")]
    Plain,
    /// Warm, collaborative and helpful.
    Friendly,
    /// Concise, task-focused and direct (Codex's default).
    Pragmatic,
}

impl CodexPersonality {
    /// The wire (and Codex config) name.
    pub fn as_str(self) -> &'static str {
        match self {
            CodexPersonality::Plain => "none",
            CodexPersonality::Friendly => "friendly",
            CodexPersonality::Pragmatic => "pragmatic",
        }
    }

    /// Parses a wire name; `None` for anything else.
    pub fn parse(s: &str) -> Option<CodexPersonality> {
        match s {
            "none" => Some(CodexPersonality::Plain),
            "friendly" => Some(CodexPersonality::Friendly),
            "pragmatic" => Some(CodexPersonality::Pragmatic),
            _ => None,
        }
    }
}

/// `agent.setCodexPersonality`: `null` clears it (Codex's own default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSetCodexPersonalityParams {
    #[serde(default)]
    pub personality: Option<CodexPersonality>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentHarnessesResult {
    pub harnesses: Vec<Harness>,
}

/// What `agent.syncConfigs` copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncItem {
    Mcp,
    Skills,
    Commands,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSyncConfigsParams {
    /// The source harness; the target is the other one.
    pub from: AgentKind,
    pub items: Vec<SyncItem>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncAction {
    Add,
    Update,
    Skip,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncChange {
    pub item: SyncItem,
    pub name: String,
    pub action: SyncAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncChanges {
    pub changes: Vec<SyncChange>,
}

/// `agent.syncConfigs` result: the planned changes (dry run) or a `Job` of
/// kind `agentConfigSync` (whose result is [`SyncChanges`]).
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AgentSyncConfigsResult {
    Changes(SyncChanges),
    Job(Job),
}

pub const METHODS: &[&str] = &[
    "agent.harnesses",
    "agent.syncConfigs",
    "agent.setCodexPersonality",
];

pub mod methods {
    use super::*;
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(
        AgentHarnesses,
        "agent.harnesses",
        Empty,
        AgentHarnessesResult
    );
    rpc_method!(
        AgentSyncConfigs,
        "agent.syncConfigs",
        AgentSyncConfigsParams,
        AgentSyncConfigsResult
    );
    rpc_method!(
        AgentSetCodexPersonality,
        "agent.setCodexPersonality",
        AgentSetCodexPersonalityParams,
        Empty
    );
}
