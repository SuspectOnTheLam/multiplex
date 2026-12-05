//! Chat items, interactions and resolutions (§2.4).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::entities::DiffStats;
use crate::m3::chat::UserOrigin;
use crate::m3::shared::TokenUsage;
use crate::m3::transcript::{
    CompactionStatus, CompactionTrigger, SubagentInfo, SystemEvent, TurnFile,
};

/// Maximum length (in characters) of a tool item's `output`.
pub const MAX_TOOL_OUTPUT_CHARS: usize = 8000;

/// Truncates `s` to at most `max` characters, ending with `…` when cut.
pub fn truncate_chars(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    match s.char_indices().nth(max) {
        None => s.to_owned(),
        Some(_) => {
            let cut = s
                .char_indices()
                .nth(max - 1)
                .map(|(i, _)| i)
                .unwrap_or(s.len());
            let mut out = String::with_capacity(cut + 3);
            out.push_str(&s[..cut]);
            out.push('…');
            out
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// How a user message was delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UserDelivery {
    Sent,
    Steer,
    Queued,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolStatus {
    Running,
    Done,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InteractionStatus {
    Pending,
    Resolved,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnOutcome {
    Success,
    Error,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

/// A display item derived from session events. Upserted by `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ChatItem {
    User {
        id: String,
        ts: i64,
        text: String,
        delivery: UserDelivery,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attachments: Option<Vec<String>>,
        /// M3: where the message came from; absent = `user`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<UserOrigin>,
    },
    /// Markdown text.
    Assistant {
        id: String,
        ts: i64,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    Thinking {
        id: String,
        ts: i64,
        text: String,
        /// M2: from this block's SDK message to the next SDK message of the
        /// same agent; absent while it may still stream.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    Tool {
        /// The tool_use id.
        id: String,
        ts: i64,
        name: String,
        summary: String,
        input: Value,
        status: ToolStatus,
        /// At most [`MAX_TOOL_OUTPUT_CHARS`] characters.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
        /// M2: tool_use → tool_result, once done or failed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        /// M2: true when `output` was cut to [`MAX_TOOL_OUTPUT_CHARS`].
        #[serde(default, skip_serializing_if = "is_false")]
        output_truncated: bool,
    },
    Interaction {
        /// The interaction id.
        id: String,
        ts: i64,
        interaction: Interaction,
        status: InteractionStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolution: Option<InteractionResolution>,
    },
    Turn {
        /// The turn id.
        id: String,
        ts: i64,
        /// 1-based.
        index: u32,
        outcome: TurnOutcome,
        start_checkpoint: String,
        end_checkpoint: String,
        stats: DiffStats,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reverted_at: Option<i64>,
        /// M3: files changed during the turn (≤ 50, largest first).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<TurnFile>>,
        /// M3.
        #[serde(default, skip_serializing_if = "is_false")]
        files_truncated: bool,
        /// M3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// M3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TokenUsage>,
        /// M3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<i64>,
        /// M3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fast_mode: Option<bool>,
    },
    Notice {
        id: String,
        ts: i64,
        level: NoticeLevel,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// M3: a context compaction.
    Compaction {
        id: String,
        ts: i64,
        trigger: CompactionTrigger,
        status: CompactionStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pre_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// M3: a one-line system row (api retry, model change, usage limit…).
    System {
        id: String,
        ts: i64,
        event: SystemEvent,
        /// One line, ready to show.
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
}

impl ChatItem {
    pub fn id(&self) -> &str {
        match self {
            ChatItem::User { id, .. }
            | ChatItem::Assistant { id, .. }
            | ChatItem::Thinking { id, .. }
            | ChatItem::Tool { id, .. }
            | ChatItem::Interaction { id, .. }
            | ChatItem::Turn { id, .. }
            | ChatItem::Notice { id, .. }
            | ChatItem::Compaction { id, .. }
            | ChatItem::System { id, .. } => id,
        }
    }

    pub fn ts(&self) -> i64 {
        match self {
            ChatItem::User { ts, .. }
            | ChatItem::Assistant { ts, .. }
            | ChatItem::Thinking { ts, .. }
            | ChatItem::Tool { ts, .. }
            | ChatItem::Interaction { ts, .. }
            | ChatItem::Turn { ts, .. }
            | ChatItem::Notice { ts, .. }
            | ChatItem::Compaction { ts, .. }
            | ChatItem::System { ts, .. } => *ts,
        }
    }

    /// The wire `kind` tag.
    pub fn kind(&self) -> &'static str {
        match self {
            ChatItem::User { .. } => "user",
            ChatItem::Assistant { .. } => "assistant",
            ChatItem::Thinking { .. } => "thinking",
            ChatItem::Tool { .. } => "tool",
            ChatItem::Interaction { .. } => "interaction",
            ChatItem::Turn { .. } => "turn",
            ChatItem::Notice { .. } => "notice",
            ChatItem::Compaction { .. } => "compaction",
            ChatItem::System { .. } => "system",
        }
    }
}

/// One option of an AskUserQuestion question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

/// One AskUserQuestion question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub question: String,
    pub header: String,
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
}

/// The decision behind the one extra permission option.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtraDecision {
    AllowSession,
    AllowAlways,
}

impl From<ExtraDecision> for Decision {
    fn from(d: ExtraDecision) -> Self {
        match d {
            ExtraDecision::AllowSession => Decision::AllowSession,
            ExtraDecision::AllowAlways => Decision::AllowAlways,
        }
    }
}

/// The one extra choice a permission prompt offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraOption {
    pub label: String,
    pub decision: ExtraDecision,
}

/// Something the agent needs from the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Interaction {
    Permission {
        tool_name: String,
        summary: String,
        input: Value,
        tool_use_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extra_option: Option<ExtraOption>,
        /// M3: set when a subagent asked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<SubagentInfo>,
    },
    Question {
        questions: Vec<Question>,
    },
    Plan {
        /// Markdown.
        plan: String,
        plan_path: String,
    },
}

/// A resolution decision (also the `decision` param of `session.resolve`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    Allow,
    AllowSession,
    AllowAlways,
    Deny,
    Answer,
    ApprovePlan,
    RejectPlan,
    /// M3 (`planHandOff`, plan interactions only).
    HandOffPlan,
}

/// Who resolved an interaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedBy {
    pub client_kind: String,
    pub name: String,
}

/// How an interaction was resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionResolution {
    pub decision: Decision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, String>>,
    pub by: ResolvedBy,
    pub at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation() {
        assert_eq!(truncate_chars("abc", 3), "abc");
        assert_eq!(truncate_chars("abcd", 3), "ab…");
        assert_eq!(truncate_chars("ééé", 2), "é…");
        assert_eq!(truncate_chars("x", 0), "");
        let long = "y".repeat(MAX_TOOL_OUTPUT_CHARS + 10);
        assert_eq!(
            truncate_chars(&long, MAX_TOOL_OUTPUT_CHARS).chars().count(),
            MAX_TOOL_OUTPUT_CHARS
        );
    }
}
