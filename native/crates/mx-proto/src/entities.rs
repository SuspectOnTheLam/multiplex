//! Entities of the local API (§2.3) and diff types.

use serde::{Deserialize, Serialize};

use crate::m3::chat::{ForkedFrom, Loadout, MessageSendKey, TitleSource, WaitingFor};
use crate::m3::git::{GithubAuthMode, LinkedPr, MergeQueue};
use crate::m3::lifecycle::{BranchPrefixType, RepoIcon, SetupRun, WorkspaceIntro, WorkspaceSource};
use crate::m3::panel::{PreviewUrl, RepoAction, RunMode, RunState, SpotlightState};
use crate::m3::shared::{Prompts, WorkspaceStatusLabel};
use crate::m4::shared::{AgentKind, SettingsM4, SettingsPatchM4, WorkspaceMember};

/// The SDK permission modes Multiplex exposes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    #[default]
    Default,
    AcceptEdits,
    Plan,
    BypassPermissions,
    /// M3: classifier-approved tools (feature `autoMode` + experimental flag).
    Auto,
}

impl PermissionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            PermissionMode::Default => "default",
            PermissionMode::AcceptEdits => "acceptEdits",
            PermissionMode::Plan => "plan",
            PermissionMode::BypassPermissions => "bypassPermissions",
            PermissionMode::Auto => "auto",
        }
    }
}

/// The SDK's effort levels (M2). `xhigh` is spelled as on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub const ALL: [Effort; 5] = [
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::Xhigh,
        Effort::Max,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }

    /// Parses the wire spelling.
    pub fn parse(s: &str) -> Option<Effort> {
        Effort::ALL.into_iter().find(|e| e.as_str() == s)
    }
}

/// A repository added to Multiplex.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    pub id: String,
    pub name: String,
    /// realpath of the main checkout.
    pub path: String,
    pub default_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub settings: RepoSettings,
    pub created_at: i64,
    pub updated_at: i64,
    /// M3: ≤ 100 chars; the UI shows `displayName ?? name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// M3 (default false).
    #[serde(default)]
    pub hidden: bool,
    /// M3: `repo.reorder`; ordered repos first, then by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i64>,
    /// M3: the git remote used for fetch, push and PRs (default `origin`).
    #[serde(default = "default_remote")]
    pub remote: String,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<RepoIcon>,
}

/// The default `Repo.remote`.
pub const DEFAULT_REMOTE: &str = "origin";

fn default_remote() -> String {
    DEFAULT_REMOTE.to_owned()
}

fn default_true() -> bool {
    true
}

/// Per-repo settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepoSettings {
    pub setup_script: String,
    pub run_script: String,
    pub archive_script: String,
    /// Globs; empty means `[".env*"]`. A `.worktreeinclude` in the repo wins.
    pub files_to_copy: Vec<String>,
    /// Extra write roots for agents.
    pub allowed_dirs: Vec<String>,
    /// `""` by default.
    pub branch_prefix: String,
    pub delete_branch_on_archive: bool,
    /// M3: default `custom` if `branchPrefix` ≠ "" else `none` (applied by
    /// [`RepoSettings::apply_m3_defaults`] when the key was never stored).
    pub branch_prefix_type: BranchPrefixType,
    /// M3: `null` = `Settings.archiveOnMerge`.
    pub archive_on_merge: Option<bool>,
    /// M3 (default true).
    #[serde(default = "default_true")]
    pub push_auto_setup_remote: bool,
    /// M3: dotenv files, absolute or repo-relative, loaded in order.
    pub env_files: Vec<String>,
    /// M3: the first is the default "Open" URL.
    pub preview_urls: Vec<PreviewUrl>,
    /// M3.
    pub preview_plain_localhost: bool,
    /// M3: a non-empty M2 `runScript` migrates to one default action "Run".
    pub actions: Vec<RepoAction>,
    /// M3 (default `nonconcurrent`).
    pub run_mode: RunMode,
    /// M3.
    pub spotlight: bool,
    /// M3.
    pub prompts: Prompts,
    /// M3: `"multiplex.json@<sha>"`; set once by `repo.importSettings`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<String>,
}

impl Default for RepoSettings {
    fn default() -> Self {
        RepoSettings {
            setup_script: String::new(),
            run_script: String::new(),
            archive_script: String::new(),
            files_to_copy: Vec::new(),
            allowed_dirs: Vec::new(),
            branch_prefix: String::new(),
            delete_branch_on_archive: false,
            branch_prefix_type: BranchPrefixType::None,
            archive_on_merge: None,
            push_auto_setup_remote: true,
            env_files: Vec::new(),
            preview_urls: Vec::new(),
            preview_plain_localhost: false,
            actions: Vec::new(),
            run_mode: RunMode::Nonconcurrent,
            spotlight: false,
            prompts: Prompts::default(),
            imported_from: None,
        }
    }
}

impl RepoSettings {
    /// The default `filesToCopy` used when the setting is empty.
    pub const DEFAULT_FILES_TO_COPY: &'static [&'static str] = &[".env*"];

    /// `filesToCopy`, or the default when empty.
    pub fn effective_files_to_copy(&self) -> Vec<String> {
        if self.files_to_copy.is_empty() {
            Self::DEFAULT_FILES_TO_COPY
                .iter()
                .map(|s| s.to_string())
                .collect()
        } else {
            self.files_to_copy.clone()
        }
    }

    /// Applies a partial update.
    pub fn apply(&mut self, patch: &RepoSettingsPatch) {
        if let Some(v) = &patch.setup_script {
            self.setup_script = v.clone();
        }
        if let Some(v) = &patch.run_script {
            self.run_script = v.clone();
        }
        if let Some(v) = &patch.archive_script {
            self.archive_script = v.clone();
        }
        if let Some(v) = &patch.files_to_copy {
            self.files_to_copy = v.clone();
        }
        if let Some(v) = &patch.allowed_dirs {
            self.allowed_dirs = v.clone();
        }
        if let Some(v) = &patch.branch_prefix {
            self.branch_prefix = v.clone();
        }
        if let Some(v) = patch.delete_branch_on_archive {
            self.delete_branch_on_archive = v;
        }
        if let Some(v) = patch.branch_prefix_type {
            self.branch_prefix_type = v;
        }
        if let Some(v) = patch.archive_on_merge {
            self.archive_on_merge = v;
        }
        if let Some(v) = patch.push_auto_setup_remote {
            self.push_auto_setup_remote = v;
        }
        if let Some(v) = &patch.env_files {
            self.env_files = v.clone();
        }
        if let Some(v) = &patch.preview_urls {
            self.preview_urls = v.clone();
        }
        if let Some(v) = patch.preview_plain_localhost {
            self.preview_plain_localhost = v;
        }
        if let Some(v) = &patch.actions {
            self.actions = v.clone();
        }
        if let Some(v) = patch.run_mode {
            self.run_mode = v;
        }
        if let Some(v) = patch.spotlight {
            self.spotlight = v;
        }
        if let Some(v) = &patch.prompts {
            self.prompts = v.clone();
        }
    }

    /// Read-time M3 defaults for settings stored by an M2 daemon (protocols
    /// §5.2): `branchPrefixType` derives from `branchPrefix` when the key was
    /// never stored, and a non-empty `runScript` becomes one default "Run"
    /// action when `actions` was never stored.
    pub fn apply_m3_defaults(&mut self, has_branch_prefix_type: bool, has_actions: bool) {
        if !has_branch_prefix_type {
            self.branch_prefix_type = if self.branch_prefix.is_empty() {
                BranchPrefixType::None
            } else {
                BranchPrefixType::Custom
            };
        }
        if !has_actions && self.actions.is_empty() && !self.run_script.trim().is_empty() {
            self.actions = vec![RepoAction::migrated_run(&self.run_script)];
        }
    }

    /// The default action: the one marked default, else the first visible.
    pub fn default_action(&self) -> Option<&RepoAction> {
        self.actions
            .iter()
            .find(|a| a.is_default)
            .or_else(|| self.actions.iter().find(|a| !a.hidden))
    }
}

/// `Partial<RepoSettings>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_to_copy: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_dirs: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_branch_on_archive: Option<bool>,
    /// M3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_prefix_type: Option<BranchPrefixType>,
    /// M3: `null` = follow `Settings.archiveOnMerge`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub archive_on_merge: Option<Option<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_auto_setup_remote: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_files: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_urls: Option<Vec<PreviewUrl>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_plain_localhost: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<RepoAction>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_mode: Option<RunMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spotlight: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<Prompts>,
}

/// Workspace lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkspaceState {
    Initializing,
    SettingUp,
    Ready,
    Failed,
    Archiving,
    Archived,
}

/// Why a workspace is `failed`, e.g. `{phase: "setup", code: "SETUP_SCRIPT_FAILED"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFailure {
    pub phase: String,
    pub code: String,
    pub message: String,
}

/// A git worktree managed by Multiplex.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub id: String,
    pub repo_id: String,
    /// Per-repo counter, used for ports.
    pub number: u32,
    /// Folder name, e.g. `"lisbon"`; never changes.
    pub dir_name: String,
    /// Display name (task title or LLM title).
    pub title: String,
    pub branch: String,
    pub target_branch: String,
    pub base_commit: String,
    /// Derived: `<root>/<repo>/<dirName>`.
    pub path: String,
    pub state: WorkspaceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<WorkspaceFailure>,
    /// 10 ports: `portBase..portBase+9`.
    pub port_base: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session_id: Option<String>,
    /// vs. merge-base with target, including uncommitted changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<DiffStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// M2: set by `workspace.update {pinned: true}`; pins sort by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<i64>,
    /// M2: the PR poller's cached summary; absent = no PR known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrSummary>,
    pub created_at: i64,
    pub updated_at: i64,
    pub revision: u64,
    /// M3: global counter from 1, shown as `W-<shortId>` (0 = unknown, from
    /// an M2 daemon).
    #[serde(default)]
    pub short_id: u64,
    /// M3: the manual status (`workspace.organize`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<WorkspaceStatusLabel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_id: Option<String>,
    /// M3: manual order within its group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i64>,
    /// M3: OR of its open sessions' `unread`.
    #[serde(default)]
    pub unread: bool,
    /// M3: chat tabs in order (`sessionTabs`).
    #[serde(default)]
    pub open_session_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<WorkspaceSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intro: Option<WorkspaceIntro>,
    /// M3: the latest setup run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<SetupRun>,
    /// M3: live (not persisted); absent until an action ran in this daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunState>,
    /// M3: live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spotlight: Option<SpotlightState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_pr: Option<LinkedPr>,
    /// M3: false while the branch is a placeholder awaiting auto-rename.
    #[serde(default = "default_true")]
    pub branch_named: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<i64>,
    /// M4: set for project (multi-repo) workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// M4: project workspaces only, in project order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<WorkspaceMember>>,
    /// M4: stacked on that workspace's branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_parent_id: Option<String>,
}

impl Workspace {
    /// `W-<shortId>` (empty for an M2 workspace without one).
    pub fn short_label(&self) -> String {
        if self.short_id == 0 {
            String::new()
        } else {
            format!("W-{}", self.short_id)
        }
    }
}

/// State of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrState {
    Open,
    Draft,
    Merged,
    Closed,
}

/// Rolled-up state of a PR's checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChecksSummary {
    Passing,
    Failing,
    Pending,
    None,
}

/// A PR's review decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// Whether a PR can merge cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mergeable {
    Mergeable,
    Conflicting,
    Unknown,
}

/// The PR of a workspace as cached by the daemon (M2, `Workspace.pr`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrSummary {
    pub number: u64,
    pub url: String,
    pub title: String,
    pub state: PrState,
    pub checks: ChecksSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<ReviewDecision>,
    pub mergeable: Mergeable,
    /// When the daemon last refreshed it (ms).
    pub updated_at: i64,
    /// M4 (`prMergeQueue`): absent = not queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_queue: Option<MergeQueue>,
}

impl PrSummary {
    /// Equal apart from `updatedAt` (the poller writes only real changes).
    pub fn same_as(&self, other: &PrSummary) -> bool {
        PrSummary {
            updated_at: 0,
            ..self.clone()
        } == PrSummary {
            updated_at: 0,
            ..other.clone()
        }
    }
}

/// Lines changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffStats {
    pub files: u32,
    pub additions: u32,
    pub deletions: u32,
}

impl DiffStats {
    pub fn is_empty(&self) -> bool {
        self.files == 0 && self.additions == 0 && self.deletions == 0
    }

    /// Stats summed over a list of files.
    pub fn from_files(files: &[DiffFile]) -> Self {
        DiffStats {
            files: files.len() as u32,
            additions: files.iter().map(|f| f.additions).sum(),
            deletions: files.iter().map(|f| f.deletions).sum(),
        }
    }
}

/// Agent session status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionStatus {
    #[default]
    Idle,
    Working,
    NeedsPermission,
    NeedsAnswer,
    NeedsPlanReview,
    Cancelling,
    Error,
}

/// An agent chat session inside a workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub workspace_id: String,
    pub title: String,
    pub status: SessionStatus,
    pub permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// M2: absent = the model's default effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// Claude session id, for resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk_session_id: Option<String>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub queued_count: u32,
    pub created_at: i64,
    pub updated_at: i64,
    /// M3: the agent harness. M4: `claude | codex` (unknown spellings are
    /// kept in [`AgentKind::Other`]).
    #[serde(default)]
    pub agent: AgentKind,
    /// M3.
    #[serde(default)]
    pub title_source: TitleSource,
    /// M3.
    #[serde(default)]
    pub unread: bool,
    /// M3: a closed tab; absent = open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<ForkedFrom>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacting: Option<bool>,
    /// M3: `status` stays `idle`; this explains why the agent isn't done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<WaitingFor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_resets_at: Option<i64>,
    /// M3: absent = `Settings.autoResumeAfterUsageLimit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_resume: Option<bool>,
    /// M3: running background tasks.
    #[serde(default)]
    pub background_tasks: u32,
    #[serde(default)]
    pub queue_paused: bool,
    #[serde(default)]
    pub linked_workspace_ids: Vec<String>,
    /// M3: absolute folders linked with `/add-dir`.
    #[serde(default)]
    pub linked_directories: Vec<String>,
}

/// The default agent harness.
pub const DEFAULT_AGENT: &str = "claude";

/// What Enter does while an agent works.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FollowUpBehavior {
    #[default]
    Steer,
    Queue,
}

/// The signed-in cloud account (read-only; set by sign-in).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub user_id: String,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

/// User-level settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub workspaces_root: String,
    pub default_permission_mode: PermissionMode,
    pub default_model: String,
    pub follow_up_behavior: FollowUpBehavior,
    pub notify_on_finish: bool,
    pub remote_control_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// M2: absent = the model's default effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<Effort>,
    /// M2 (default true).
    #[serde(default = "default_true")]
    pub notify_on_needs_input: bool,
    /// M2 (default true).
    #[serde(default = "default_true")]
    pub notify_on_error: bool,
    /// M2: `"default"`, `"none"` or a macOS system sound name.
    #[serde(default = "default_sound")]
    pub notification_sound: String,
    #[serde(flatten)]
    pub m3: SettingsM3,
    /// M4 keys (protocols.md §6.2).
    #[serde(flatten)]
    pub m4: SettingsM4,
}

/// The M3 `Settings` keys (protocols.md §5.2), flattened into [`Settings`]
/// on the wire. Every key has a default, so M2 payloads decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsM3 {
    pub message_send_key: MessageSendKey,
    pub auto_convert_long_text: bool,
    pub auto_resume_after_usage_limit: bool,
    pub caffeinate: bool,
    pub expand_tool_calls: bool,
    pub show_artifacts_tab: bool,
    /// Off = no artifact guidance in the agent plugin or prompt append.
    pub artifacts_enabled: bool,
    pub default_fast_mode: bool,
    /// ≤ 5.
    pub loadouts: Vec<Loadout>,
    pub hidden_model_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_style: Option<String>,
    pub prompts: Prompts,
    pub default_branch_prefix_type: BranchPrefixType,
    pub default_branch_prefix: String,
    pub auto_rename_branches: bool,
    pub rename_workspace_on_branch_name: bool,
    pub archive_on_merge: bool,
    pub treat_optional_checks_as_blocking: bool,
    pub automerge_button: bool,
    pub include_workspace_link_in_pr: bool,
    pub allow_agents_edit_workspaces: bool,
    pub enterprise_privacy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_executable_path: Option<String>,
    pub chrome_mode: bool,
    pub github_auth: GithubAuthMode,
    pub terminal_scrollback_bytes: u64,
    pub terminal_presets: Vec<TerminalPreset>,
    /// `"none"`, `"claude"` or a preset name.
    pub big_terminal_preset: String,
    /// Enabled experimental flags (see [`experimental`]).
    pub experimental: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_org_id: Option<String>,
    pub remote_keep_awake: bool,
}

impl Default for SettingsM3 {
    fn default() -> Self {
        SettingsM3 {
            message_send_key: MessageSendKey::Enter,
            auto_convert_long_text: true,
            auto_resume_after_usage_limit: false,
            caffeinate: false,
            expand_tool_calls: false,
            show_artifacts_tab: true,
            artifacts_enabled: true,
            default_fast_mode: false,
            loadouts: Vec::new(),
            hidden_model_ids: Vec::new(),
            review_model: None,
            output_style: None,
            prompts: Prompts::default(),
            default_branch_prefix_type: BranchPrefixType::None,
            default_branch_prefix: String::new(),
            auto_rename_branches: true,
            rename_workspace_on_branch_name: true,
            archive_on_merge: false,
            treat_optional_checks_as_blocking: false,
            automerge_button: false,
            include_workspace_link_in_pr: false,
            allow_agents_edit_workspaces: false,
            enterprise_privacy: false,
            claude_executable_path: None,
            chrome_mode: false,
            github_auth: GithubAuthMode::Gh,
            terminal_scrollback_bytes: SettingsM3::DEFAULT_SCROLLBACK_BYTES,
            terminal_presets: Vec::new(),
            big_terminal_preset: "none".to_owned(),
            experimental: Vec::new(),
            active_org_id: None,
            remote_keep_awake: false,
        }
    }
}

impl SettingsM3 {
    /// The default `terminalScrollbackBytes` (4 MiB).
    pub const DEFAULT_SCROLLBACK_BYTES: u64 = 4 * 1024 * 1024;

    /// Whether an experimental flag is on.
    pub fn experiment(&self, flag: &str) -> bool {
        self.experimental.iter().any(|f| f == flag)
    }
}

/// Experimental flag names (`Settings.experimental`).
pub mod experimental {
    pub const AUTO_PERMISSION_MODE: &str = "autoPermissionMode";
    pub const BIG_TERMINAL: &str = "bigTerminal";
    pub const VOICE: &str = "voice";
    pub const SHIP_IT: &str = "shipIt";
    pub const RESOURCE_USAGE: &str = "resourceUsage";
    pub const PASSPORT: &str = "passport";
    pub const PULL_REQUESTS_PAGE: &str = "pullRequestsPage";
    pub const SEND_ANIMATION: &str = "sendAnimation";
    // M4 (protocols.md §6.1).
    pub const MULTI_REPO: &str = "multiRepo";
    pub const SPLIT_TABS: &str = "splitTabs";
    pub const STACKED_PRS: &str = "stackedPrs";
    pub const CODEX_AGENT: &str = "codexAgent";
    pub const CLOUD_WORKSPACES: &str = "cloudWorkspaces";
    pub const POKES: &str = "pokes";
    pub const ARTIFACTS_PAGE: &str = "artifactsPage";
    /// The M4 flags.
    pub const M4: &[&str] = &[
        MULTI_REPO,
        SPLIT_TABS,
        STACKED_PRS,
        CODEX_AGENT,
        CLOUD_WORKSPACES,
        POKES,
        ARTIFACTS_PAGE,
    ];
    pub const ALL: &[&str] = &[
        AUTO_PERMISSION_MODE,
        BIG_TERMINAL,
        VOICE,
        SHIP_IT,
        RESOURCE_USAGE,
        PASSPORT,
        PULL_REQUESTS_PAGE,
        SEND_ANIMATION,
        MULTI_REPO,
        SPLIT_TABS,
        STACKED_PRS,
        CODEX_AGENT,
        CLOUD_WORKSPACES,
        POKES,
        ARTIFACTS_PAGE,
    ];
}

/// `Settings.terminalPresets[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalPreset {
    pub name: String,
    pub command: String,
}

fn default_sound() -> String {
    Settings::DEFAULT_SOUND.to_owned()
}

impl Settings {
    /// The default `notificationSound`.
    pub const DEFAULT_SOUND: &'static str = "default";

    /// Applies a partial update (`account` is never patchable).
    pub fn apply(&mut self, patch: &SettingsPatch) {
        if let Some(v) = &patch.workspaces_root {
            self.workspaces_root = v.clone();
        }
        if let Some(v) = patch.default_permission_mode {
            self.default_permission_mode = v;
        }
        if let Some(v) = &patch.default_model {
            self.default_model = v.clone();
        }
        if let Some(v) = patch.follow_up_behavior {
            self.follow_up_behavior = v;
        }
        if let Some(v) = patch.notify_on_finish {
            self.notify_on_finish = v;
        }
        if let Some(v) = patch.remote_control_enabled {
            self.remote_control_enabled = v;
        }
        if let Some(v) = patch.default_effort {
            self.default_effort = v;
        }
        if let Some(v) = patch.notify_on_needs_input {
            self.notify_on_needs_input = v;
        }
        if let Some(v) = patch.notify_on_error {
            self.notify_on_error = v;
        }
        if let Some(v) = &patch.notification_sound {
            self.notification_sound = v.clone();
        }
        self.m3.apply(&patch.m3);
        self.m4.apply(&patch.m4);
    }
}

impl SettingsM3 {
    /// Applies the M3 part of a `settings.update`.
    pub fn apply(&mut self, p: &SettingsPatchM3) {
        macro_rules! set {
            ($($f:ident),* $(,)?) => {$(
                if let Some(v) = &p.$f {
                    self.$f = v.clone();
                }
            )*};
        }
        set!(
            message_send_key,
            auto_convert_long_text,
            auto_resume_after_usage_limit,
            caffeinate,
            expand_tool_calls,
            show_artifacts_tab,
            artifacts_enabled,
            default_fast_mode,
            loadouts,
            hidden_model_ids,
            review_model,
            output_style,
            prompts,
            default_branch_prefix_type,
            default_branch_prefix,
            auto_rename_branches,
            rename_workspace_on_branch_name,
            archive_on_merge,
            treat_optional_checks_as_blocking,
            automerge_button,
            include_workspace_link_in_pr,
            allow_agents_edit_workspaces,
            enterprise_privacy,
            claude_executable_path,
            chrome_mode,
            github_auth,
            terminal_scrollback_bytes,
            terminal_presets,
            big_terminal_preset,
            experimental,
            active_org_id,
            remote_keep_awake,
        );
    }
}

/// `Partial<Settings>` without `account` (params of `settings.update`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspaces_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_behavior: Option<FollowUpBehavior>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_on_finish: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_control_enabled: Option<bool>,
    /// M2: `null` clears it (back to the model default).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub default_effort: Option<Option<Effort>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_on_needs_input: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_on_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_sound: Option<String>,
    #[serde(flatten)]
    pub m3: SettingsPatchM3,
    /// M4 keys (protocols.md §6.2); `managed` is never patchable.
    #[serde(flatten)]
    pub m4: SettingsPatchM4,
}

/// The M3 keys of `settings.update` (flattened into [`SettingsPatch`]).
/// Optional settings take `null` to clear.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatchM3 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_send_key: Option<MessageSendKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_convert_long_text: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_resume_after_usage_limit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caffeinate: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expand_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_artifacts_tab: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_fast_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loadouts: Option<Vec<Loadout>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_model_ids: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub review_model: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub output_style: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<Prompts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch_prefix_type: Option<BranchPrefixType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_rename_branches: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_workspace_on_branch_name: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_on_merge: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub treat_optional_checks_as_blocking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automerge_button: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_workspace_link_in_pr: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_agents_edit_workspaces: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enterprise_privacy: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub claude_executable_path: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chrome_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_auth: Option<GithubAuthMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_scrollback_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_presets: Option<Vec<TerminalPreset>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub big_terminal_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub active_org_id: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_keep_awake: Option<bool>,
}

// ---------------------------------------------------------------------------
// Diffs (shape of the prototype's shared/types.ts DiffFile)

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffFileStatus {
    Added,
    Deleted,
    Modified,
    Renamed,
}

/// One line of a hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffLineKind {
    Context,
    Add,
    Del,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_no: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_no: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffHunk {
    /// The `@@ -a,b +c,d @@ ...` line.
    pub header: String,
    pub lines: Vec<DiffLine>,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: DiffFileStatus,
    pub binary: bool,
    pub additions: u32,
    pub deletions: u32,
    pub hunks: Vec<DiffHunk>,
}
