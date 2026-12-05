//! Payloads of the append-only `session_events` table (§2.7).
//!
//! Stored as JSON tagged on `type` (snake_case); fields are camelCase.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{Interaction, InteractionResolution, NoticeLevel, TurnOutcome, UserDelivery};
use crate::entities::DiffStats;
use crate::m3::chat::UserOrigin;
use crate::m3::transcript::TurnFile;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SessionEvent {
    UserMessage {
        message_id: String,
        text: String,
        delivery: UserDelivery,
        #[serde(default)]
        attachments: Vec<String>,
        /// M3: absent = `user`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<UserOrigin>,
    },
    /// The raw SDK message from the sidecar, unmodified.
    Sdk { message: Value },
    TurnStarted {
        turn_id: String,
        start_checkpoint: String,
        /// For a turn the CLI started on its own: the ids of the user
        /// messages it runs that were appended before an earlier turn ended
        /// (steers reported `steerUnconsumed`). They are this turn's prompt:
        /// rolling the turn back reverts them too. Empty (and omitted) for a
        /// turn whose prompt directly precedes `turn_started`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        message_ids: Vec<String>,
    },
    TurnEnded {
        turn_id: String,
        outcome: TurnOutcome,
        end_checkpoint: String,
        stats: DiffStats,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// M3: files changed between the turn's start and end checkpoints
        /// (≤ 50, largest first); absent for older turns.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<TurnFile>>,
        /// M3: more than 50 files changed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        files_truncated: bool,
    },
    Interaction {
        interaction_id: String,
        interaction: Interaction,
    },
    InteractionResolved {
        interaction_id: String,
        resolution: InteractionResolution,
    },
    Notice {
        level: NoticeLevel,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Rollback {
        to_turn_id: String,
        restored_files: bool,
    },
}

impl SessionEvent {
    /// The `type` column value.
    pub fn kind(&self) -> &'static str {
        match self {
            SessionEvent::UserMessage { .. } => "user_message",
            SessionEvent::Sdk { .. } => "sdk",
            SessionEvent::TurnStarted { .. } => "turn_started",
            SessionEvent::TurnEnded { .. } => "turn_ended",
            SessionEvent::Interaction { .. } => "interaction",
            SessionEvent::InteractionResolved { .. } => "interaction_resolved",
            SessionEvent::Notice { .. } => "notice",
            SessionEvent::Rollback { .. } => "rollback",
        }
    }

    /// Splits the event into the `type` column and a `payload` object without
    /// the `type` field.
    pub fn to_parts(&self) -> (&'static str, Value) {
        let mut v = serde_json::to_value(self).expect("SessionEvent always serializes");
        if let Value::Object(m) = &mut v {
            m.remove("type");
        }
        (self.kind(), v)
    }

    /// Rebuilds an event from the `type` column and its `payload` object
    /// (which may or may not repeat `type`).
    pub fn from_parts(kind: &str, payload: Value) -> Result<Self, serde_json::Error> {
        let mut payload = match payload {
            Value::Null => Value::Object(Default::default()),
            v => v,
        };
        if let Value::Object(m) = &mut payload {
            m.insert("type".into(), Value::String(kind.to_owned()));
        }
        serde_json::from_value(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parts_round_trip() {
        let ev = SessionEvent::Rollback {
            to_turn_id: "t1".into(),
            restored_files: true,
        };
        let (kind, payload) = ev.to_parts();
        assert_eq!(kind, "rollback");
        assert_eq!(payload, json!({"toTurnId": "t1", "restoredFiles": true}));
        assert_eq!(SessionEvent::from_parts(kind, payload).unwrap(), ev);
        assert!(SessionEvent::from_parts("nope", json!({})).is_err());
        assert!(
            SessionEvent::from_parts(
                "rollback",
                json!({"type": "sdk", "toTurnId": "x", "restoredFiles": false})
            )
            .is_ok()
        );
    }
}
