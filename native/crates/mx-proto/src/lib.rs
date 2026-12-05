//! Wire types for Multiplex (`docs/protocols.md` §2 and §3).
//!
//! Everything here is plain data plus serde. Field names are camelCase on the
//! wire; tagged unions use an internal tag (`kind`, `type`, `behavior`).
//!
//! Layout:
//! - [`rpc`]: JSON-RPC 2.0 envelopes, ids, error objects, newline-delimited framing.
//! - [`error`]: the typed `data.reason` codes and [`error::ErrorData`].
//! - [`entities`]: Repo, Workspace, Session, Settings, diffs (§2.3).
//! - [`chat`]: ChatItem, Interaction, InteractionResolution (§2.4).
//! - [`local`]: every local-API method's params/results (§2.2, §2.5).
//! - [`events`]: daemon → client notifications (§2.6).
//! - [`session_events`]: persisted `session_events` payloads (§2.7).
//! - [`sidecar`]: daemon ↔ mx-agent protocol (§3).
//! - [`ports`]: FNV-1a 32 and the workspace port formula (§2.3).
//! - [`tools`]: one-line tool summaries (§2.4) and tool classification helpers.
//! - [`m3`]: the M3 additions (§5), one module per area.
//! - [`m4`]: the M4 additions (§6), one module per area.

pub mod chat;
pub mod entities;
pub mod error;
pub mod events;
pub mod features;
pub mod local;
pub mod m3;
pub mod m4;
pub mod nullable;
pub mod ports;
pub mod rpc;
pub mod session_events;
pub mod sidecar;
pub mod tools;

/// Protocol string of the local API (clients ↔ multiplexd).
pub const PROTOCOL_LOCAL: &str = "mx-local-v1";
/// Protocol string of the sidecar protocol (multiplexd ↔ mx-agent).
pub const PROTOCOL_SIDECAR: &str = "mx-sidecar-v1";
/// Protocol string of the cloud uplink (multiplexd ↔ UserHub DO).
pub const PROTOCOL_UPLINK: &str = "mx-uplink-v1";

pub use chat::{
    ChatItem, Decision, ExtraDecision, ExtraOption, Interaction, InteractionResolution,
    InteractionStatus, NoticeLevel, Question, QuestionOption, ResolvedBy, ToolStatus, TurnOutcome,
    UserDelivery,
};
pub use entities::{
    Account, ChecksSummary, DiffFile, DiffFileStatus, DiffHunk, DiffLine, DiffLineKind, DiffStats,
    Effort, FollowUpBehavior, Mergeable, PermissionMode, PrState, PrSummary, Repo, RepoSettings,
    RepoSettingsPatch, ReviewDecision, Session, SessionStatus, Settings, SettingsM3, SettingsPatch,
    SettingsPatchM3, Workspace, WorkspaceFailure, WorkspaceState,
};
pub use error::{ErrorData, ErrorReason};
pub use events::{Event, EventBody, InteractionKind, NotifyReason, Topic};
pub use m4::shared::{AgentKind, Project, WorkspaceMember};
pub use ports::{fnv1a32, port_base, repo_key};
pub use rpc::{
    CallError, Empty, ErrorObject, FrameDecoder, FrameError, Id, Message, Notification, Request,
    Response, RpcMethod, RpcNotification, decode_frame, decode_line, encode_error, encode_frame,
    encode_notification, encode_request, encode_result, encode_typed_notification,
    encode_typed_request,
};
pub use session_events::SessionEvent;
pub use tools::summarize_tool;

/// Splits a protocol string such as `mx-local-v1` (or `mx-local-v1.2`) into
/// its family (`mx-local`) and major version (`1`).
pub fn parse_protocol(protocol: &str) -> Option<(&str, u32)> {
    let (family, version) = protocol.rsplit_once("-v")?;
    if family.is_empty() {
        return None;
    }
    let major = version.split('.').next()?;
    if major.is_empty() || !major.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Any minor part must also be numeric.
    if version
        .split('.')
        .skip(1)
        .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some((family, major.parse().ok()?))
}

/// True when `received` names the same protocol family and major version as
/// `ours`. Receivers reject anything else loudly (§1 Versioning).
pub fn protocol_compatible(received: &str, ours: &str) -> bool {
    match (parse_protocol(received), parse_protocol(ours)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_parsing() {
        assert_eq!(parse_protocol(PROTOCOL_LOCAL), Some(("mx-local", 1)));
        assert_eq!(parse_protocol(PROTOCOL_SIDECAR), Some(("mx-sidecar", 1)));
        assert_eq!(parse_protocol("mx-local-v1.3"), Some(("mx-local", 1)));
        assert_eq!(parse_protocol("mx-local-v12"), Some(("mx-local", 12)));
        assert_eq!(parse_protocol("mx-local"), None);
        assert_eq!(parse_protocol("mx-local-v"), None);
        assert_eq!(parse_protocol("mx-local-vx"), None);
        assert_eq!(parse_protocol("mx-local-v1."), None);
        assert_eq!(parse_protocol("-v1"), None);
    }

    #[test]
    fn protocol_compat() {
        assert!(protocol_compatible("mx-local-v1", PROTOCOL_LOCAL));
        assert!(protocol_compatible("mx-local-v1.4", PROTOCOL_LOCAL));
        assert!(!protocol_compatible("mx-local-v2", PROTOCOL_LOCAL));
        assert!(!protocol_compatible("mx-sidecar-v1", PROTOCOL_LOCAL));
        assert!(!protocol_compatible("garbage", PROTOCOL_LOCAL));
    }
}
