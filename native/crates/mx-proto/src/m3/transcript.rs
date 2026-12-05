//! M3 transcript wire types (protocols.md §5.3): turn files, compaction and
//! system item parts, subagent permission info. Owner: transcript (the
//! `SubagentInfo` field on permission interactions is filled by chat).

use serde::{Deserialize, Serialize};

/// Status letter of a file changed during a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TurnFileStatus {
    #[serde(rename = "A")]
    Added,
    #[serde(rename = "M")]
    Modified,
    #[serde(rename = "D")]
    Deleted,
    #[serde(rename = "R")]
    Renamed,
}

/// `TurnItem.files[]` (≤ 50, largest first) and `turn_ended.files[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnFile {
    pub path: String,
    pub status: TurnFileStatus,
    pub additions: u32,
    pub deletions: u32,
}

/// The most files a turn records.
pub const MAX_TURN_FILES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompactionTrigger {
    Manual,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompactionStatus {
    Running,
    Done,
}

/// `SystemItem.event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SystemEvent {
    ApiRetry,
    ModelChanged,
    UsageLimit,
    BackgroundTask,
    HandOff,
    Forked,
}

/// `PermissionInteraction.subagent`: set when a subagent asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentInfo {
    pub tool_use_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
}

pub const METHODS: &[&str] = &[];
