//! M3 panel wire types (protocols.md §5.2 and §5.4.2): actions, PTY
//! metadata, ports, files, search, artifacts, spotlight, resources.
//! Owner: panel.

use serde::{Deserialize, Serialize};

use crate::local::AttachmentSource;

// ---------------------------------------------------------------------------
// Repo settings parts

/// `RepoSettings.previewUrls[]`. `url` may use `$MULTIPLEX_PORT`,
/// `$MULTIPLEX_WORKSPACE_NAME` and `$MULTIPLEX_PORT+N`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewUrl {
    pub name: String,
    pub url: String,
}

/// `RepoSettings.actions[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoAction {
    /// UUIDv7 (the action migrated from an M2 `runScript` uses
    /// [`RepoAction::MIGRATED_RUN_ID`]).
    pub id: String,
    pub name: String,
    /// Runs with `/bin/zsh -lc` in a PTY.
    pub command: String,
    /// SF Symbol name.
    pub icon: String,
    /// Worktree-relative; absent = the worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub hidden: bool,
}

impl RepoAction {
    /// Stable id of the default action derived from a non-empty M2
    /// `runScript` at read time (protocols §5.2).
    pub const MIGRATED_RUN_ID: &'static str = "run-script";

    /// The default "Run" action an M2 `runScript` migrates to.
    pub fn migrated_run(command: &str) -> Self {
        RepoAction {
            id: Self::MIGRATED_RUN_ID.to_owned(),
            name: "Run".to_owned(),
            command: command.to_owned(),
            icon: "play.fill".to_owned(),
            cwd: None,
            is_default: true,
            hidden: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunMode {
    #[default]
    Nonconcurrent,
    Concurrent,
}

// ---------------------------------------------------------------------------
// Live workspace parts

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunStateKind {
    #[default]
    Idle,
    WaitingForSetup,
    Starting,
    Running,
    Stopping,
    Exited,
}

/// `Workspace.run` (live, not persisted).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    pub state: RunStateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pty_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    /// Localhost URLs seen in the output, newest first.
    #[serde(default)]
    pub urls: Vec<String>,
    /// Listening TCP ports of the action's process tree.
    #[serde(default)]
    pub ports: Vec<u16>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpotlightStateKind {
    #[default]
    Off,
    Starting,
    On,
    Syncing,
    Stopping,
    Error,
}

/// `Workspace.spotlight` (live).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotlightState {
    pub state: SpotlightStateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
}

// ---------------------------------------------------------------------------
// PTY metadata (used by `PtyInfo` in `local.rs`)

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PtyKind {
    #[default]
    Shell,
    Setup,
    Run,
    Archive,
    Action,
    BigTerminal,
}

/// A GUI app launched from a PTY's process tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyApp {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    pub pid: u32,
}

/// What an integrated shell is doing (OSC 133 marks, protocols §5.4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PtyShellState {
    /// Started, no prompt yet.
    Starting,
    /// At the prompt.
    Prompt,
    /// A command runs.
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PtyOpenKind {
    Shell,
    BigTerminal,
}

// ---------------------------------------------------------------------------
// action.* / pty.*

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionStartParams {
    pub workspace_id: String,
    /// Default action when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyOutputParams {
    pub pty_id: String,
    /// Default 200, max 5000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lines: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyOutputResult {
    /// Plain text from the mirror: scrollback + screen.
    pub text: String,
    pub lines: u32,
    pub truncated: bool,
}

// ---------------------------------------------------------------------------
// workspace.ports

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningPort {
    pub port: u16,
    pub pid: u32,
    pub process: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pty_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortsInfo {
    pub base: u16,
    /// Always 10.
    pub count: u16,
    pub listening: Vec<ListeningPort>,
    pub detected_urls: Vec<String>,
    /// Variables expanded.
    pub preview_urls: Vec<PreviewUrl>,
    /// First preview URL, else the run's newest URL, else
    /// `http://localhost:<base>`.
    pub default_url: String,
}

// ---------------------------------------------------------------------------
// Files

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListDirParams {
    pub id: String,
    /// `""` = root.
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DirEntryKind {
    File,
    Dir,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    pub name: String,
    /// Worktree-relative; directories end with `/`.
    pub path: String,
    pub kind: DirEntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    pub changed: bool,
    pub ignored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListDirResult {
    pub entries: Vec<DirEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSearchParams {
    pub id: String,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_sensitive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole_word: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    /// Default 2000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchMatch {
    pub path: String,
    /// 1-based.
    pub line: u32,
    /// 1-based, UTF-16.
    pub column: u32,
    /// The line, ≤ 400 chars.
    pub preview: String,
    /// UTF-16 offsets in `preview`.
    pub ranges: Vec<[u32; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSearchResult {
    pub matches: Vec<SearchMatch>,
    pub file_count: u32,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceWriteFileParams {
    pub id: String,
    pub path: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_mtime: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceWriteFileResult {
    pub mtime: i64,
    pub size: u64,
}

// ---------------------------------------------------------------------------
// Artifacts

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArtifactKind {
    Plan,
    Image,
    Markdown,
    Html,
    Text,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactEntry {
    /// Worktree-relative.
    pub path: String,
    pub name: String,
    pub kind: ArtifactKind,
    pub size: u64,
    pub mtime: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceArtifactsResult {
    pub artifacts: Vec<ArtifactEntry>,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceImportArtifactParams {
    pub id: String,
    pub name: String,
    pub source: AttachmentSource,
}

// ---------------------------------------------------------------------------
// Resources

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceResourcesParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessUsage {
    pub pid: u32,
    pub name: String,
    pub cpu_percent: f64,
    pub memory_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceResources {
    pub id: String,
    pub cpu_percent: f64,
    pub memory_bytes: u64,
    pub processes: Vec<ProcessUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceResourcesResult {
    pub workspaces: Vec<WorkspaceResources>,
}

// ---------------------------------------------------------------------------
// Method markers

pub const METHODS: &[&str] = &[
    "action.start",
    "action.stop",
    "pty.output",
    "pty.clearScrollback",
    "workspace.ports",
    "workspace.listDir",
    "workspace.search",
    "workspace.writeFile",
    "workspace.artifacts",
    "workspace.importArtifact",
    "spotlight.start",
    "spotlight.stop",
    "workspace.resources",
];

pub mod methods {
    use super::*;
    use crate::local::{IdParams, PtyIdParams, WorkspaceIdParams};
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(ActionStart, "action.start", ActionStartParams, RunState);
    rpc_method!(ActionStop, "action.stop", WorkspaceIdParams, Empty);
    rpc_method!(PtyOutput, "pty.output", PtyOutputParams, PtyOutputResult);
    rpc_method!(
        PtyClearScrollback,
        "pty.clearScrollback",
        PtyIdParams,
        Empty
    );
    rpc_method!(WorkspacePorts, "workspace.ports", IdParams, PortsInfo);
    rpc_method!(
        WorkspaceListDir,
        "workspace.listDir",
        WorkspaceListDirParams,
        WorkspaceListDirResult
    );
    rpc_method!(
        WorkspaceSearch,
        "workspace.search",
        WorkspaceSearchParams,
        WorkspaceSearchResult
    );
    rpc_method!(
        WorkspaceWriteFile,
        "workspace.writeFile",
        WorkspaceWriteFileParams,
        WorkspaceWriteFileResult
    );
    rpc_method!(
        WorkspaceArtifacts,
        "workspace.artifacts",
        IdParams,
        WorkspaceArtifactsResult
    );
    rpc_method!(
        WorkspaceImportArtifact,
        "workspace.importArtifact",
        WorkspaceImportArtifactParams,
        ArtifactEntry
    );
    rpc_method!(
        SpotlightStart,
        "spotlight.start",
        WorkspaceIdParams,
        SpotlightState
    );
    rpc_method!(SpotlightStop, "spotlight.stop", WorkspaceIdParams, Empty);
    rpc_method!(
        WorkspaceResourcesGet,
        "workspace.resources",
        WorkspaceResourcesParams,
        WorkspaceResourcesResult
    );
}
