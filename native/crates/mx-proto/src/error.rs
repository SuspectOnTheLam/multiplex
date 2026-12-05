//! Typed application error reasons (`error.data.reason`, §1).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The typed code carried in `error.data.reason` of application errors
/// (JSON-RPC code -32000).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorReason {
    NotFound,
    InvalidState,
    NotAGitRepo,
    NoCommits,
    PathOccupied,
    BranchExists,
    BranchCheckedOut,
    /// A merge, rebase or cherry-pick is in progress.
    GitBusy,
    GitFailed,
    SetupScriptFailed,
    AgentUnavailable,
    AlreadyResolved,
    Unauthenticated,
    GhMissing,
    GhFailed,
    Internal,
}

impl ErrorReason {
    pub const ALL: [ErrorReason; 16] = [
        ErrorReason::NotFound,
        ErrorReason::InvalidState,
        ErrorReason::NotAGitRepo,
        ErrorReason::NoCommits,
        ErrorReason::PathOccupied,
        ErrorReason::BranchExists,
        ErrorReason::BranchCheckedOut,
        ErrorReason::GitBusy,
        ErrorReason::GitFailed,
        ErrorReason::SetupScriptFailed,
        ErrorReason::AgentUnavailable,
        ErrorReason::AlreadyResolved,
        ErrorReason::Unauthenticated,
        ErrorReason::GhMissing,
        ErrorReason::GhFailed,
        ErrorReason::Internal,
    ];

    /// The wire spelling, e.g. `"NOT_A_GIT_REPO"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorReason::NotFound => "NOT_FOUND",
            ErrorReason::InvalidState => "INVALID_STATE",
            ErrorReason::NotAGitRepo => "NOT_A_GIT_REPO",
            ErrorReason::NoCommits => "NO_COMMITS",
            ErrorReason::PathOccupied => "PATH_OCCUPIED",
            ErrorReason::BranchExists => "BRANCH_EXISTS",
            ErrorReason::BranchCheckedOut => "BRANCH_CHECKED_OUT",
            ErrorReason::GitBusy => "GIT_BUSY",
            ErrorReason::GitFailed => "GIT_FAILED",
            ErrorReason::SetupScriptFailed => "SETUP_SCRIPT_FAILED",
            ErrorReason::AgentUnavailable => "AGENT_UNAVAILABLE",
            ErrorReason::AlreadyResolved => "ALREADY_RESOLVED",
            ErrorReason::Unauthenticated => "UNAUTHENTICATED",
            ErrorReason::GhMissing => "GH_MISSING",
            ErrorReason::GhFailed => "GH_FAILED",
            ErrorReason::Internal => "INTERNAL",
        }
    }
}

impl fmt::Display for ErrorReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returned by [`ErrorReason::from_str`] for an unknown reason string.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown error reason {0:?}")]
pub struct UnknownReason(pub String);

impl FromStr for ErrorReason {
    type Err = UnknownReason;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ErrorReason::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| UnknownReason(s.to_owned()))
    }
}

/// The `error.data` object of an application error: `{reason, ...extra}`.
///
/// Extra fields (for example `by` on `ALREADY_RESOLVED`) are kept in `extra`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorData {
    pub reason: ErrorReason,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ErrorData {
    pub fn new(reason: ErrorReason) -> Self {
        ErrorData {
            reason,
            extra: Map::new(),
        }
    }

    /// Adds an extra field (`data.<key>`).
    pub fn with(mut self, key: impl Into<String>, value: impl Serialize) -> Self {
        let value = serde_json::to_value(value).unwrap_or(Value::Null);
        self.extra.insert(key.into(), value);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reason_wire_names_round_trip() {
        for r in ErrorReason::ALL {
            let json = serde_json::to_string(&r).unwrap();
            assert_eq!(json, format!("\"{}\"", r.as_str()));
            let back: ErrorReason = serde_json::from_str(&json).unwrap();
            assert_eq!(back, r);
            assert_eq!(r.as_str().parse::<ErrorReason>().unwrap(), r);
        }
        assert!("NOPE".parse::<ErrorReason>().is_err());
    }

    #[test]
    fn error_data_extra_fields() {
        let data = ErrorData::new(ErrorReason::AlreadyResolved).with(
            "by",
            serde_json::json!({"clientKind": "app", "name": "Mac"}),
        );
        let v = serde_json::to_value(&data).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"reason": "ALREADY_RESOLVED", "by": {"clientKind": "app", "name": "Mac"}})
        );
        let back: ErrorData = serde_json::from_value(v).unwrap();
        assert_eq!(back, data);
    }
}
