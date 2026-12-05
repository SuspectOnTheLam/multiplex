//! M4 chat wire types (protocols.md §6.3, §6.4.3): fork modes and the
//! `forked` system row payload. Owner: chat. The new fields live on the M3
//! params (`SessionForkParams.mode`, `SessionForkResult.fallback`,
//! `SessionCreateParams.strict`, `SessionSetConfigParams.strict`).

use serde::{Deserialize, Serialize};

/// `session.fork {mode}` for `target: "workspace"` (default `conversation`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ForkMode {
    #[default]
    Conversation,
    Summary,
}

/// `session.fork` result `fallback` when the conversation could not be
/// copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ForkFallback {
    Summary,
    #[serde(other)]
    Unknown,
}

/// `data` of the `system` `forked` item (§6.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkedItemData {
    pub from_session_id: String,
    pub from_workspace_id: String,
    pub turn_id: String,
    pub title: String,
}

/// M4 chat adds no new methods.
pub const METHODS: &[&str] = &[];
