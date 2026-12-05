//! M3 shared types (protocols.md §5.1, §5.2): jobs, toasts, sections,
//! workspace status labels, prompts and token usage. Foundation-owned and
//! frozen after the foundation phase.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Manual (or derived) workspace status (§5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkspaceStatusLabel {
    Backlog,
    InProgress,
    InReview,
    Done,
    Canceled,
}

impl WorkspaceStatusLabel {
    pub const ALL: [WorkspaceStatusLabel; 5] = [
        WorkspaceStatusLabel::Backlog,
        WorkspaceStatusLabel::InProgress,
        WorkspaceStatusLabel::InReview,
        WorkspaceStatusLabel::Done,
        WorkspaceStatusLabel::Canceled,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            WorkspaceStatusLabel::Backlog => "backlog",
            WorkspaceStatusLabel::InProgress => "inProgress",
            WorkspaceStatusLabel::InReview => "inReview",
            WorkspaceStatusLabel::Done => "done",
            WorkspaceStatusLabel::Canceled => "canceled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

/// A user-defined sidebar section (§5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Section {
    pub id: String,
    pub name: String,
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Free-text instructions (user and repo level; repo text is appended after
/// user text).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prompts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub general: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_review: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_pr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_errors: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_conflicts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_branch: Option<String>,
}

/// Token counts of a turn or an aggregate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// `{ids: string[]}`: repo.reorder, workspace.archiveMany/restoreMany,
/// reviewComments.delete/markSent, section.reorder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdsParams {
    pub ids: Vec<String>,
}

/// An error as reported inside a result (jobs, bulk results).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultError {
    /// An `ErrorReason` code, e.g. `"GIT_FAILED"`.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub message: String,
}

// ---------------------------------------------------------------------------
// Jobs (feature `jobs`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn is_finished(self) -> bool {
        !matches!(self, JobState::Running)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgress {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fraction: Option<f64>,
}

/// A long-running daemon operation (clone, quick start, root move, disk
/// scan/cleanup, export…).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    /// `"clone" | "quickStart" | "rootMove" | "diskScan" | "diskCleanup" | "export"` …
    pub kind: String,
    pub title: String,
    pub state: JobState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<JobProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ResultError>,
    /// Per kind, documented with the method that starts the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
}

/// `job.list` params.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Default false; finished jobs are kept 1 h.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_finished: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobListResult {
    pub jobs: Vec<Job>,
}

// ---------------------------------------------------------------------------
// Toasts (feature `toasts`)

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToastLevel {
    #[default]
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToastAction {
    pub label: String,
    /// A `multiplex://` deep link.
    pub url: String,
}

/// A transient in-app message (`notifications` topic, type `toast`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Toast {
    pub id: String,
    pub level: ToastLevel,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ToastAction>,
}

pub const METHODS: &[&str] = &["job.list", "job.cancel"];

pub mod methods {
    use super::*;
    use crate::local::IdParams;
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(JobList, "job.list", JobListParams, JobListResult);
    rpc_method!(JobCancel, "job.cancel", IdParams, Empty);
}
