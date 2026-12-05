//! M3 lifecycle wire types (protocols.md §5.2 and §5.4.1). Owner: lifecycle.

use serde::{Deserialize, Serialize};

use crate::entities::{ChecksSummary, Repo};
use crate::local::AttachmentSource;
use crate::m3::shared::ResultError;

// ---------------------------------------------------------------------------
// Entity parts

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RepoIconKind {
    Image,
    Symbol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RepoIconSource {
    Favicon,
    Upload,
}

/// `Repo.icon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIcon {
    pub kind: RepoIconKind,
    /// For kind `image`; bytes via `repo.iconData`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RepoIconSource>,
    /// SF Symbol name, for kind `symbol`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// `"#RRGGBB"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub updated_at: i64,
}

/// `RepoSettings.branchPrefixType` and `Settings.defaultBranchPrefixType`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BranchPrefixType {
    #[default]
    None,
    GithubUsername,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IssueProvider {
    Github,
    Linear,
}

/// `Workspace.source`: where a workspace's branch came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WorkspaceSource {
    New,
    /// An existing local branch checked out.
    Branch {
        branch: String,
    },
    /// `<remote>/<branch>` → local tracking branch `<branch>`.
    RemoteBranch {
        branch: String,
    },
    Pr {
        number: u64,
        url: String,
        head_ref: String,
        base_ref: String,
        fork: bool,
    },
    Issue {
        provider: IssueProvider,
        /// `"#123"` or `"ENG-42"`.
        key: String,
        title: String,
        url: String,
    },
    Checkpoint {
        workspace_id: String,
        session_id: String,
        turn_id: String,
    },
    // M4 foundation: stacked on another workspace's branch (§6.4.1).
    Stack {
        parent_workspace_id: String,
    },
}

/// `workspace.create {source}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WorkspaceSourceInput {
    New,
    Branch {
        branch: String,
    },
    RemoteBranch {
        branch: String,
    },
    /// The daemon fills url/head/base/fork.
    Pr {
        number: u64,
    },
    Issue {
        provider: IssueProvider,
        key: String,
        title: String,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    Checkpoint {
        workspace_id: String,
        session_id: String,
        turn_id: String,
    },
    // M4 foundation: branch from the parent workspace's branch tip.
    Stack {
        parent_workspace_id: String,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FetchOutcome {
    Ok,
    Failed,
    #[default]
    Skipped,
    // M4 foundation: the background fetch is still running (L9).
    Pending,
}

/// `Workspace.intro`: what creation did, for the intro timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceIntro {
    /// `"origin/main"`, `"origin/feature-x"`, `"PR #12"`.
    pub branched_from: String,
    /// False when an existing branch was checked out.
    pub created_branch: bool,
    pub copied_files: u32,
    pub fetch: FetchOutcome,
    // M4 foundation: project workspaces, one entry per member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<crate::m4::shared::IntroMember>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SetupRunState {
    /// No setup script.
    #[default]
    None,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

/// `Workspace.setup`: the latest setup run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupRun {
    pub state: SetupRunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pty_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Worktree-relative `.multiplex/tmp/setup-<ts>.log`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
}

// ---------------------------------------------------------------------------
// repo.*

/// `repo.remove` (M3 adds `archiveWorkspaces`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoRemoveParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_workspaces: Option<bool>,
}

/// `repo.setIcon {source}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RepoIconInput {
    Favicon {
        /// Repo-relative; absent = the best candidate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Data {
        data_b64: String,
        mime: String,
    },
    Symbol {
        symbol: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSetIconParams {
    pub id: String,
    pub source: RepoIconInput,
}

/// `repo.iconData` result (the method returns `null` when there is none).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIconData {
    pub data_b64: String,
    /// Always `"image/png"`.
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoFaviconCandidatesResult {
    /// Repo-relative.
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRemote {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoRemotesResult {
    pub remotes: Vec<GitRemote>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoFilesToCopyPreviewParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilesToCopySource {
    Worktreeinclude,
    Settings,
    Default,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoFilesToCopyPreviewResult {
    pub source: FilesToCopySource,
    pub patterns: Vec<String>,
    /// ≤ 500 files.
    pub files: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoImportSettingsResult {
    pub imported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub repo: Repo,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoCloneParams {
    pub url: String,
    /// Default `<workspacesRoot>/../repos`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `Job.result` of a `clone` job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneJobResult {
    pub repo_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickStartGithub {
    pub owner: String,
    pub private: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuickStartTemplate {
    #[default]
    Empty,
    Nextjs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoQuickStartParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<QuickStartGithub>,
    pub template: QuickStartTemplate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// `Job.result` of a `quickStart` job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickStartJobResult {
    pub repo_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

// ---------------------------------------------------------------------------
// github.*

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubReposParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Default 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubRepo {
    pub full_name: String,
    pub url: String,
    pub ssh_url: String,
    pub private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubReposResult {
    pub repos: Vec<GithubRepo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GithubOwnerKind {
    User,
    Org,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubOwner {
    pub login: String,
    pub kind: GithubOwnerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubOwnersResult {
    pub owners: Vec<GithubOwner>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubRepoAvailableParams {
    pub owner: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubRepoAvailableResult {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrListState {
    #[default]
    Open,
    Closed,
    Merged,
    All,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubPullRequestsParams {
    pub repo_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<PrListState>,
    /// Default 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrItemState {
    Open,
    Draft,
    Merged,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrListItem {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub head_ref_name: String,
    pub base_ref_name: String,
    pub state: PrItemState,
    pub is_cross_repository: bool,
    pub url: String,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<ChecksSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubPullRequestsResult {
    pub prs: Vec<PrListItem>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IssueListState {
    #[default]
    Open,
    All,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubIssuesParams {
    pub repo_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<IssueListState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IssueState {
    Open,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueListItem {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub labels: Vec<String>,
    pub state: IssueState,
    pub url: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubIssuesResult {
    pub issues: Vec<IssueListItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubIssueParams {
    pub repo_id: String,
    pub number: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueComment {
    pub author: String,
    pub body: String,
    pub created_at: i64,
}

/// `IssueListItem & {body, comments}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDetail {
    #[serde(flatten)]
    pub item: IssueListItem,
    pub body: String,
    pub comments: Vec<IssueComment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubIssueResult {
    pub issue: IssueDetail,
}

// ---------------------------------------------------------------------------
// draft.*

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftAddAttachmentParams {
    pub name: String,
    pub source: AttachmentSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftRemoveAttachmentParams {
    pub attachment_id: String,
}

// ---------------------------------------------------------------------------
// workspace.* (lifecycle)

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScriptLogKind {
    #[default]
    Setup,
    Archive,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSetupLogParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub which: Option<ScriptLogKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSetupLogResult {
    /// ≤ 1 MiB tail, ANSI kept.
    pub text: String,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// `workspace.archive` (M3 adds `discardOperation`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceArchiveParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discard_operation: Option<bool>,
}

/// `workspace.restore` (M3 adds `newBranch`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRestoreParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_branch: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkItemResult {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ResultError>,
}

/// `workspace.archiveMany` / `workspace.restoreMany` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkResult {
    pub results: Vec<BulkItemResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSetTargetBranchParams {
    pub id: String,
    /// `null` = the repo default.
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRenameBranchParams {
    pub id: String,
    /// Absent = generate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMoveRootParams {
    pub new_root: String,
}

// ---------------------------------------------------------------------------
// env.*

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EnvScope {
    #[default]
    User,
    Repo,
}

/// `{scope: "user"} | {scope: "repo", repoId}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvScopeParams {
    pub scope: EnvScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvVar {
    pub key: String,
    /// Absent for secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub secret: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvVarInput {
    pub key: String,
    /// `null` deletes; absent keeps a secret's stored value.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub value: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvConfig {
    pub vars: Vec<EnvVar>,
    pub files: Vec<String>,
    pub unset: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvSetParams {
    pub scope: EnvScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vars: Option<Vec<EnvVarInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unset: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvResolveParams {
    pub workspace_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EnvSource {
    Login,
    UserFile,
    User,
    RepoFile,
    Repo,
    Multiplex,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedEnvVar {
    pub key: String,
    pub source: EnvSource,
    pub secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvResolveResult {
    pub vars: Vec<ResolvedEnvVar>,
}

// ---------------------------------------------------------------------------
// disk.* / cities.*

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiskCleanupItem {
    Logs,
    Caches,
    DraftAttachments,
    ArchivedScratch,
    OrphanedWorkspaces,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskCleanupParams {
    pub items: Vec<DiskCleanupItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskCategory {
    pub id: String,
    pub label: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FolderOwner {
    Active,
    Archived,
    Orphaned,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFolderUsage {
    pub path: String,
    pub bytes: u64,
    pub owner: FolderOwner,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// `Job.result` of a `diskScan` job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskReport {
    pub total_bytes: u64,
    pub categories: Vec<DiskCategory>,
    pub workspace_folders: Vec<WorkspaceFolderUsage>,
}

/// `Job.result` of a `diskCleanup` job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskCleanupJobResult {
    pub freed_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CityTier {
    Common,
    Uncommon,
    Rare,
    Legendary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisitedCity {
    pub name: String,
    pub country: String,
    pub lat: f64,
    pub lon: f64,
    pub tier: CityTier,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitiesVisitedResult {
    pub cities: Vec<VisitedCity>,
}

// ---------------------------------------------------------------------------
// Method markers

pub const METHODS: &[&str] = &[
    "repo.reorder",
    "repo.setIcon",
    "repo.iconData",
    "repo.faviconCandidates",
    "repo.remotes",
    "repo.filesToCopyPreview",
    "repo.importSettings",
    "repo.clone",
    "repo.quickStart",
    "github.repos",
    "github.owners",
    "github.repoAvailable",
    "github.pullRequests",
    "github.issues",
    "github.issue",
    "draft.addAttachment",
    "draft.removeAttachment",
    "workspace.setupRun",
    "workspace.setupStop",
    "workspace.setupLog",
    "workspace.delete",
    "workspace.archiveMany",
    "workspace.restoreMany",
    "workspace.setTargetBranch",
    "workspace.renameBranch",
    "workspace.moveRoot",
    "env.get",
    "env.set",
    "env.resolve",
    "disk.scan",
    "disk.cleanup",
    "cities.visited",
];

pub mod methods {
    use super::*;
    use crate::entities::Workspace;
    use crate::local::{Attachment, IdParams};
    use crate::m3::shared::{IdsParams, Job};
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(RepoReorder, "repo.reorder", IdsParams, Empty);
    rpc_method!(RepoSetIcon, "repo.setIcon", RepoSetIconParams, Repo);
    rpc_method!(
        RepoIconDataGet,
        "repo.iconData",
        IdParams,
        Option<RepoIconData>
    );
    rpc_method!(
        RepoFaviconCandidates,
        "repo.faviconCandidates",
        IdParams,
        RepoFaviconCandidatesResult
    );
    rpc_method!(RepoRemotes, "repo.remotes", IdParams, RepoRemotesResult);
    rpc_method!(
        RepoFilesToCopyPreview,
        "repo.filesToCopyPreview",
        RepoFilesToCopyPreviewParams,
        RepoFilesToCopyPreviewResult
    );
    rpc_method!(
        RepoImportSettings,
        "repo.importSettings",
        IdParams,
        RepoImportSettingsResult
    );
    rpc_method!(RepoClone, "repo.clone", RepoCloneParams, Job);
    rpc_method!(RepoQuickStart, "repo.quickStart", RepoQuickStartParams, Job);
    rpc_method!(
        GithubRepos,
        "github.repos",
        GithubReposParams,
        GithubReposResult
    );
    rpc_method!(GithubOwners, "github.owners", Empty, GithubOwnersResult);
    rpc_method!(
        GithubRepoAvailable,
        "github.repoAvailable",
        GithubRepoAvailableParams,
        GithubRepoAvailableResult
    );
    rpc_method!(
        GithubPullRequests,
        "github.pullRequests",
        GithubPullRequestsParams,
        GithubPullRequestsResult
    );
    rpc_method!(
        GithubIssues,
        "github.issues",
        GithubIssuesParams,
        GithubIssuesResult
    );
    rpc_method!(
        GithubIssue,
        "github.issue",
        GithubIssueParams,
        GithubIssueResult
    );
    rpc_method!(
        DraftAddAttachment,
        "draft.addAttachment",
        DraftAddAttachmentParams,
        Attachment
    );
    rpc_method!(
        DraftRemoveAttachment,
        "draft.removeAttachment",
        DraftRemoveAttachmentParams,
        Empty
    );
    rpc_method!(WorkspaceSetupRun, "workspace.setupRun", IdParams, SetupRun);
    rpc_method!(WorkspaceSetupStop, "workspace.setupStop", IdParams, Empty);
    rpc_method!(
        WorkspaceSetupLog,
        "workspace.setupLog",
        WorkspaceSetupLogParams,
        WorkspaceSetupLogResult
    );
    rpc_method!(WorkspaceDelete, "workspace.delete", IdParams, Empty);
    rpc_method!(
        WorkspaceArchiveMany,
        "workspace.archiveMany",
        IdsParams,
        BulkResult
    );
    rpc_method!(
        WorkspaceRestoreMany,
        "workspace.restoreMany",
        IdsParams,
        BulkResult
    );
    rpc_method!(
        WorkspaceSetTargetBranch,
        "workspace.setTargetBranch",
        WorkspaceSetTargetBranchParams,
        Workspace
    );
    rpc_method!(
        WorkspaceRenameBranch,
        "workspace.renameBranch",
        WorkspaceRenameBranchParams,
        Workspace
    );
    rpc_method!(
        WorkspaceMoveRoot,
        "workspace.moveRoot",
        WorkspaceMoveRootParams,
        Job
    );
    rpc_method!(EnvGet, "env.get", EnvScopeParams, EnvConfig);
    rpc_method!(EnvSet, "env.set", EnvSetParams, EnvConfig);
    rpc_method!(
        EnvResolve,
        "env.resolve",
        EnvResolveParams,
        EnvResolveResult
    );
    rpc_method!(DiskScan, "disk.scan", Empty, Job);
    rpc_method!(DiskCleanup, "disk.cleanup", DiskCleanupParams, Job);
    rpc_method!(CitiesVisited, "cities.visited", Empty, CitiesVisitedResult);
}
