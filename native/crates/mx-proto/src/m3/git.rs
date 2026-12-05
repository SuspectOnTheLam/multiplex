//! M3 git wire types (protocols.md §5.2 and §5.4.4): PR actions, check
//! logs, review threads, review comments, discard, merge check, AI review,
//! GitHub auth. Owner: git.

use serde::{Deserialize, Serialize};

use crate::local::{MergeMethod, PrStatus};

// ---------------------------------------------------------------------------
// Entity parts

/// How a PR got linked to a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrProvenance {
    Branch,
    Created,
    User,
    Agent,
}

/// `Workspace.linkedPr`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedPr {
    pub number: u64,
    pub url: String,
    pub provenance: PrProvenance,
}

// ---------------------------------------------------------------------------
// PrStatus / PrCheck additions (used by `local.rs`)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoMerge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_by: Option<String>,
    pub method: MergeMethod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MergeQueueState {
    Queued,
    AwaitingChecks,
    Mergeable,
    Locked,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeQueue {
    pub state: MergeQueueState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewerState {
    Approved,
    ChangesRequested,
    Commented,
    Pending,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrReviewer {
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub state: ReviewerState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeploymentState {
    Success,
    Failure,
    Pending,
    Inactive,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrDeployment {
    pub environment: String,
    pub state: DeploymentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub updated_at: i64,
}

// ---------------------------------------------------------------------------
// workspace.pr*

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrReadyParams {
    pub id: String,
    pub ready: bool,
    // M4 foundation (`memberGit`): a project member (default the primary).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

/// `{pr: PrStatus}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrResult {
    pub pr: PrStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrEditParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrAutoMergeParams {
    pub id: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<MergeMethod>,
    // M4 foundation (`memberGit`): a project member (default the primary).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

/// A PR by number or URL (`workspace.prLink`, `LinkPullRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PrRef {
    Number(u64),
    Url(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrLinkParams {
    pub id: String,
    pub pr: PrRef,
    // M4 foundation (`memberGit`): a project member (default the primary).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrApproveParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrRequestReviewParams {
    pub id: String,
    pub reviewers: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePrReviewerCandidatesParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubUser {
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewerCandidatesResult {
    pub users: Vec<GithubUser>,
}

// ---------------------------------------------------------------------------
// Checks

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCheckLogsParams {
    pub id: String,
    pub check_name: String,
    /// Default 1000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<u32>,
    /// The check's `jobId`, which names it exactly when two workflows have
    /// a job of the same name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<u64>,
    // M4 foundation (`memberGit`): a project member (default the primary).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckLogSource {
    Actions,
    Annotations,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckLog {
    pub text: String,
    pub truncated: bool,
    pub source: CheckLogSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RerunChecksResult {
    pub rerun: u32,
}

// ---------------------------------------------------------------------------
// Review threads (GitHub) and review comments (local)

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewSide {
    Old,
    #[default]
    New,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewThreadComment {
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    pub body: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewThread {
    pub id: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_line: Option<u32>,
    pub side: ReviewSide,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub url: String,
    pub comments: Vec<ReviewThreadComment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewThreadsResult {
    pub threads: Vec<ReviewThread>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceResolveThreadParams {
    pub id: String,
    pub thread_id: String,
    pub resolved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommentAuthor {
    User,
    Agent,
}

impl CommentAuthor {
    pub const fn as_str(self) -> &'static str {
        match self {
            CommentAuthor::User => "user",
            CommentAuthor::Agent => "agent",
        }
    }
}

/// §4.6 name for the author of new comments.
pub type Author = CommentAuthor;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewCommentState {
    #[default]
    Draft,
    Sent,
    Resolved,
}

impl ReviewCommentState {
    pub const fn as_str(self) -> &'static str {
        match self {
            ReviewCommentState::Draft => "draft",
            ReviewCommentState::Sent => "sent",
            ReviewCommentState::Resolved => "resolved",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComment {
    pub id: String,
    pub workspace_id: String,
    pub path: String,
    pub line: u32,
    pub side: ReviewSide,
    pub line_text: String,
    pub body: String,
    pub author: CommentAuthor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub state: ReviewCommentState,
    /// `DiffFile.contentHash` when written; a mismatch = outdated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// A comment to add (§4.6 `m3::git::comments::add`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewReviewComment {
    pub path: String,
    pub line: u32,
    #[serde(default)]
    pub side: ReviewSide,
    #[serde(default)]
    pub line_text: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCommentsListParams {
    pub workspace_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCommentsListResult {
    pub comments: Vec<ReviewComment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCommentAddParams {
    pub workspace_id: String,
    pub path: String,
    pub line: u32,
    pub side: ReviewSide,
    pub line_text: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCommentUpdateParams {
    pub id: String,
    pub body: String,
}

// ---------------------------------------------------------------------------
// Discard, merge check, review, commit message, auth

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiscardFilesParams {
    pub id: String,
    pub paths: Vec<String>,
    // M4 foundation (`memberGit`): a project member (default the primary).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiscardFilesResult {
    /// The checkpoint holding the previous contents; absent when nothing
    /// had changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    /// The paths that had uncommitted changes and were put back.
    #[serde(default)]
    pub discarded: Vec<String>,
    /// What the agent should be told (the app attaches it to the
    /// workspace's next message); absent when nothing changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MergeCheckState {
    Clean,
    Conflicts,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMergeCheckResult {
    pub state: MergeCheckState,
    pub files: Vec<String>,
    pub target_ref: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReviewParams {
    pub id: String,
    /// Default `Settings.reviewModel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReviewResult {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestCommitMessageResult {
    pub message: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GithubAuthMode {
    #[default]
    Gh,
    Token,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GhCliAuth {
    pub installed: bool,
    pub logged_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubTokenAuth {
    pub set: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubAuthStatus {
    pub mode: GithubAuthMode,
    pub gh: GhCliAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<GithubTokenAuth>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubSetTokenParams {
    /// `null` removes the stored token.
    pub token: Option<String>,
}

// ---------------------------------------------------------------------------
// Method markers

pub const METHODS: &[&str] = &[
    "workspace.prReady",
    "workspace.prEdit",
    "workspace.prAutoMerge",
    "workspace.prLink",
    "workspace.prUnlink",
    "workspace.prApprove",
    "workspace.prRequestReview",
    "workspace.prReviewerCandidates",
    "workspace.checkLogs",
    "workspace.rerunChecks",
    "workspace.reviewThreads",
    "workspace.resolveThread",
    "reviewComments.list",
    "reviewComments.add",
    "reviewComments.update",
    "reviewComments.delete",
    "reviewComments.markSent",
    "workspace.discardFiles",
    "workspace.mergeCheck",
    "workspace.review",
    "workspace.suggestCommitMessage",
    "github.authStatus",
    "github.setToken",
];

pub mod methods {
    use super::*;
    use crate::entities::Workspace;
    use crate::local::IdParams;
    use crate::m3::shared::IdsParams;
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(
        WorkspacePrReady,
        "workspace.prReady",
        WorkspacePrReadyParams,
        PrResult
    );
    rpc_method!(
        WorkspacePrEdit,
        "workspace.prEdit",
        WorkspacePrEditParams,
        PrResult
    );
    rpc_method!(
        WorkspacePrAutoMerge,
        "workspace.prAutoMerge",
        WorkspacePrAutoMergeParams,
        PrResult
    );
    rpc_method!(
        WorkspacePrLink,
        "workspace.prLink",
        WorkspacePrLinkParams,
        Workspace
    );
    rpc_method!(WorkspacePrUnlink, "workspace.prUnlink", IdParams, Workspace);
    rpc_method!(
        WorkspacePrApprove,
        "workspace.prApprove",
        WorkspacePrApproveParams,
        PrResult
    );
    rpc_method!(
        WorkspacePrRequestReview,
        "workspace.prRequestReview",
        WorkspacePrRequestReviewParams,
        PrResult
    );
    rpc_method!(
        WorkspacePrReviewerCandidates,
        "workspace.prReviewerCandidates",
        WorkspacePrReviewerCandidatesParams,
        ReviewerCandidatesResult
    );
    rpc_method!(
        WorkspaceCheckLogs,
        "workspace.checkLogs",
        WorkspaceCheckLogsParams,
        CheckLog
    );
    rpc_method!(
        WorkspaceRerunChecks,
        "workspace.rerunChecks",
        IdParams,
        RerunChecksResult
    );
    rpc_method!(
        WorkspaceReviewThreads,
        "workspace.reviewThreads",
        IdParams,
        ReviewThreadsResult
    );
    rpc_method!(
        WorkspaceResolveThread,
        "workspace.resolveThread",
        WorkspaceResolveThreadParams,
        ReviewThread
    );
    rpc_method!(
        ReviewCommentsList,
        "reviewComments.list",
        ReviewCommentsListParams,
        ReviewCommentsListResult
    );
    rpc_method!(
        ReviewCommentsAdd,
        "reviewComments.add",
        ReviewCommentAddParams,
        ReviewComment
    );
    rpc_method!(
        ReviewCommentsUpdate,
        "reviewComments.update",
        ReviewCommentUpdateParams,
        ReviewComment
    );
    rpc_method!(
        ReviewCommentsDelete,
        "reviewComments.delete",
        IdsParams,
        Empty
    );
    rpc_method!(
        ReviewCommentsMarkSent,
        "reviewComments.markSent",
        IdsParams,
        Empty
    );
    rpc_method!(
        WorkspaceDiscardFiles,
        "workspace.discardFiles",
        WorkspaceDiscardFilesParams,
        WorkspaceDiscardFilesResult
    );
    rpc_method!(
        WorkspaceMergeCheck,
        "workspace.mergeCheck",
        IdParams,
        WorkspaceMergeCheckResult
    );
    rpc_method!(
        WorkspaceReview,
        "workspace.review",
        WorkspaceReviewParams,
        WorkspaceReviewResult
    );
    rpc_method!(
        WorkspaceSuggestCommitMessage,
        "workspace.suggestCommitMessage",
        IdParams,
        SuggestCommitMessageResult
    );
    rpc_method!(
        GithubAuthStatusGet,
        "github.authStatus",
        Empty,
        GithubAuthStatus
    );
    rpc_method!(
        GithubSetToken,
        "github.setToken",
        GithubSetTokenParams,
        GithubAuthStatus
    );
}
