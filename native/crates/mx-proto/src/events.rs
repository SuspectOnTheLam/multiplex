//! Daemon → client notifications (§2.6). All use method `event` with
//! `params.topic` and `params.type`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::chat::ChatItem;
use crate::entities::{Repo, Session, Settings, Workspace};
use crate::local::PtyInfo;
use crate::m3::chat::UsageLimits;
use crate::m3::cloud::{PairedDevice, PairingState};
use crate::m3::git::ReviewComment;
use crate::m3::shared::{Job, Section, Toast};
use crate::m4::panel::BrowserCall;
use crate::m4::shared::Project;
use crate::m4::team::{PresenceEntry, TeamNotification};

/// The method name of every daemon → client notification.
pub const EVENT_METHOD: &str = "event";

/// A subscription topic: `state`, `session:<id>`, `pty:<id>`,
/// `notifications`, in M3 `jobs`, `usage`, `remote`, `workspace:<id>`, and in
/// M4 `browser`, `team`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Topic {
    State,
    Session(String),
    Pty(String),
    Notifications,
    /// M3: job state and progress.
    Jobs,
    /// M3: usage limits.
    Usage,
    /// M3: remote workspaces and pairing.
    Remote,
    /// M3: live per-workspace data (terminals, file changes, review
    /// comments, artifacts).
    Workspace(String),
    /// M4: browser-bridge calls to the app (panel).
    Browser,
    /// M4: presence, team notifications, shares and comments (team).
    Team,
}

impl Topic {
    pub fn session(id: impl Into<String>) -> Self {
        Topic::Session(id.into())
    }

    pub fn pty(id: impl Into<String>) -> Self {
        Topic::Pty(id.into())
    }

    pub fn workspace(id: impl Into<String>) -> Self {
        Topic::Workspace(id.into())
    }
}

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Topic::State => f.write_str("state"),
            Topic::Session(id) => write!(f, "session:{id}"),
            Topic::Pty(id) => write!(f, "pty:{id}"),
            Topic::Notifications => f.write_str("notifications"),
            Topic::Jobs => f.write_str("jobs"),
            Topic::Usage => f.write_str("usage"),
            Topic::Remote => f.write_str("remote"),
            Topic::Workspace(id) => write!(f, "workspace:{id}"),
            Topic::Browser => f.write_str("browser"),
            Topic::Team => f.write_str("team"),
        }
    }
}

/// Returned when a topic string is not one of the known forms.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown topic {0:?}")]
pub struct UnknownTopic(pub String);

impl FromStr for Topic {
    type Err = UnknownTopic;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "state" => Ok(Topic::State),
            "notifications" => Ok(Topic::Notifications),
            "jobs" => Ok(Topic::Jobs),
            "usage" => Ok(Topic::Usage),
            "remote" => Ok(Topic::Remote),
            "browser" => Ok(Topic::Browser),
            "team" => Ok(Topic::Team),
            _ => {
                if let Some(id) = s.strip_prefix("session:").filter(|id| !id.is_empty()) {
                    Ok(Topic::Session(id.to_owned()))
                } else if let Some(id) = s.strip_prefix("pty:").filter(|id| !id.is_empty()) {
                    Ok(Topic::Pty(id.to_owned()))
                } else if let Some(id) = s.strip_prefix("workspace:").filter(|id| !id.is_empty()) {
                    Ok(Topic::Workspace(id.to_owned()))
                } else {
                    Err(UnknownTopic(s.to_owned()))
                }
            }
        }
    }
}

impl Serialize for Topic {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Topic {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Why a desktop notification is raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotifyReason {
    Finished,
    NeedsInput,
    Error,
    /// M3: a PR merged (and the workspace may have been archived).
    PrMerged,
    /// M3: the agent's `NotifyUser` tool.
    AgentMessage,
    /// M4: a teammate poked you.
    TeamPoke,
    /// M4: you were mentioned in a shared-workspace comment.
    TeamMention,
    /// M4: activity in a watched shared workspace (or a comment on one).
    TeamActivity,
}

/// What kind of request a `needsInput` notification is about (M2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InteractionKind {
    Permission,
    Question,
    Plan,
}

/// The params of an `event` notification: `{topic, type, ...}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub topic: Topic,
    #[serde(flatten)]
    pub body: EventBody,
}

/// The `type`-tagged part of an [`Event`]. Events are encoded and dropped
/// right away, so the size of the `state` upsert variant does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EventBody {
    /// `state`: entities created or changed.
    Upsert {
        revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repos: Option<Vec<Repo>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspaces: Option<Vec<Workspace>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sessions: Option<Vec<Session>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<Settings>,
        /// M3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sections: Option<Vec<Section>>,
        /// M4 (`projects`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        projects: Option<Vec<Project>>,
    },
    /// `state`: entities removed.
    Delete {
        revision: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_ids: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_ids: Option<Vec<String>>,
        /// M3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        section_ids: Option<Vec<String>>,
        /// M4.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_ids: Option<Vec<String>>,
    },
    /// `session:<id>`: item upserts, in order.
    Items { items: Vec<ChatItem> },
    /// `session:<id>`: after rollback; re-fetch `session.items`.
    Reset,
    /// `pty:<id>`: output bytes.
    Data { data_b64: String, seq: u64 },
    /// `pty:<id>`: the process exited.
    Exit { code: i32 },
    /// `notifications`. M3: `sessionId` is `""` when no session is involved
    /// (`prMerged`).
    Notify {
        workspace_id: String,
        session_id: String,
        reason: NotifyReason,
        title: String,
        body: String,
        /// M2: with `needsInput`, which kind of request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interaction: Option<InteractionKind>,
    },
    /// M3 `jobs`: every state or progress change.
    Job { job: Job },
    /// M3 `notifications`: an in-app toast.
    Toast { toast: Toast },
    /// M3 `usage`.
    Usage { usage: UsageLimits },
    /// M3 `remote`: re-read `remote.workspaces`.
    Changed,
    /// M3 `remote`: a pairing finished.
    Pairing {
        pairing_id: String,
        state: PairingState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<PairedDevice>,
    },
    /// M3 `workspace:<id>`: the full PTY list on any change.
    Ptys { ptys: Vec<PtyInfo> },
    /// M3 `workspace:<id>`: worktree-relative paths; `overflow` = re-list
    /// everything.
    FsChanged { paths: Vec<String>, overflow: bool },
    /// M3 `workspace:<id>`: re-read `workspace.artifacts`.
    Artifacts,
    /// M3 `workspace:<id>`.
    ReviewComments { comments: Vec<ReviewComment> },
    /// M4 `browser`: a browser action for the app to run.
    Call { call: BrowserCall },
    /// M4 `team`: the org's presence list.
    Presence {
        org_id: String,
        members: Vec<PresenceEntry>,
    },
    /// M4 `team`: a new team notification.
    Notification { notification: TeamNotification },
    /// M4 `team`: re-read `team.shared`; `share_id` names the share that
    /// changed when one did (its snapshot may be newer).
    Shared {
        org_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        share_id: Option<String>,
    },
    /// M4 `team`: re-read `team.comments`.
    Comments { share_id: String },
}

impl Event {
    pub fn new(topic: Topic, body: EventBody) -> Self {
        Event { topic, body }
    }

    /// The wire `type`.
    pub fn kind(&self) -> &'static str {
        match self.body {
            EventBody::Upsert { .. } => "upsert",
            EventBody::Delete { .. } => "delete",
            EventBody::Items { .. } => "items",
            EventBody::Reset => "reset",
            EventBody::Data { .. } => "data",
            EventBody::Exit { .. } => "exit",
            EventBody::Notify { .. } => "notify",
            EventBody::Job { .. } => "job",
            EventBody::Toast { .. } => "toast",
            EventBody::Usage { .. } => "usage",
            EventBody::Changed => "changed",
            EventBody::Pairing { .. } => "pairing",
            EventBody::Ptys { .. } => "ptys",
            EventBody::FsChanged { .. } => "fsChanged",
            EventBody::Artifacts => "artifacts",
            EventBody::ReviewComments { .. } => "reviewComments",
            EventBody::Call { .. } => "call",
            EventBody::Presence { .. } => "presence",
            EventBody::Notification { .. } => "notification",
            EventBody::Shared { .. } => "shared",
            EventBody::Comments { .. } => "comments",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_parse_and_print() {
        for (s, t) in [
            ("state", Topic::State),
            ("notifications", Topic::Notifications),
            ("session:abc", Topic::session("abc")),
            ("pty:p-1", Topic::pty("p-1")),
            ("session:a:b", Topic::session("a:b")),
            ("jobs", Topic::Jobs),
            ("usage", Topic::Usage),
            ("remote", Topic::Remote),
            ("workspace:w1", Topic::workspace("w1")),
            ("browser", Topic::Browser),
            ("team", Topic::Team),
        ] {
            assert_eq!(s.parse::<Topic>().unwrap(), t);
            assert_eq!(t.to_string(), s);
            assert_eq!(serde_json::to_string(&t).unwrap(), format!("\"{s}\""));
            assert_eq!(
                serde_json::from_str::<Topic>(&format!("\"{s}\"")).unwrap(),
                t
            );
        }
        for bad in ["", "session:", "pty:", "states", "workspace:", "job"] {
            assert!(bad.parse::<Topic>().is_err(), "{bad}");
        }
    }
}
