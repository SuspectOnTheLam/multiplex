//! M4 shared types (protocols.md §6.2, §6.6): projects and workspace
//! members, the harness kind of a session, the M4 `Settings` keys with
//! managed state, the sidecar harness spec and the new job kinds.
//! Foundation-owned and frozen after the foundation phase.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::entities::{DiffStats, PermissionMode, PrSummary};

// ---------------------------------------------------------------------------
// Projects (multi-repo workspaces; owner of the behaviour: lifecycle)

/// A multi-repo project (§6.2). Local only, not synced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    /// ≤ 100 chars, unique (case-insensitive).
    pub name: String,
    /// ≥ 2, ordered; `repoIds[0]` is the primary.
    pub repo_ids: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// `WorkspaceMember.state`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MemberState {
    #[default]
    Creating,
    Ready,
    Failed,
    /// A value from a newer daemon.
    #[serde(other)]
    Unknown,
}

/// One worktree of a project workspace (`Workspace.members[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMember {
    pub repo_id: String,
    /// Absolute worktree path, inside `Workspace.path`.
    pub path: String,
    /// Folder name inside `Workspace.path` (the repo name, `-2` on collision).
    pub dir: String,
    pub branch: String,
    pub base_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub state: MemberState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// Live (not persisted): the poller's PR summary for this member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrSummary>,
    /// Live (not persisted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<DiffStats>,
}

impl WorkspaceMember {
    /// The member without its live fields (`pr`, `stats`): what the
    /// `workspaces.members` column stores.
    pub fn persisted(&self) -> WorkspaceMember {
        WorkspaceMember {
            pr: None,
            stats: None,
            ..self.clone()
        }
    }
}

/// `WorkspaceIntro.members[]` (§6.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntroMember {
    pub repo_id: String,
    pub dir: String,
    pub branched_from: String,
    #[serde(default)]
    pub copied_files: u32,
}

// ---------------------------------------------------------------------------
// Harness kind (`Session.agent`)

/// Which agent harness runs a chat (`Session.agent`). Unknown spellings from
/// a newer peer are kept verbatim in [`AgentKind::Other`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum AgentKind {
    #[default]
    Claude,
    Codex,
    Other(String),
}

impl AgentKind {
    pub fn as_str(&self) -> &str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Other(s) => s,
        }
    }

    pub fn parse(s: &str) -> AgentKind {
        match s {
            "claude" => AgentKind::Claude,
            "codex" => AgentKind::Codex,
            other => AgentKind::Other(other.to_owned()),
        }
    }

    pub fn is_claude(&self) -> bool {
        matches!(self, AgentKind::Claude)
    }
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&str> for AgentKind {
    fn from(s: &str) -> Self {
        AgentKind::parse(s)
    }
}

impl From<String> for AgentKind {
    fn from(s: String) -> Self {
        AgentKind::parse(&s)
    }
}

impl PartialEq<str> for AgentKind {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for AgentKind {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl Serialize for AgentKind {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AgentKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        Ok(AgentKind::parse(&s))
    }
}

/// Sidecar `session.start.harness` (§6.6): the binary that runs a non-Claude
/// harness. Absent for Claude.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessSpec {
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

// ---------------------------------------------------------------------------
// Settings (M4 keys) and managed settings

/// `Settings.codexSandbox`: the Codex sandbox for non-plan permission modes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CodexSandbox {
    ReadOnly,
    #[default]
    WorkspaceWrite,
    FullAccess,
}

/// `Settings.teamNotifications`: which team notifications become local
/// `notify` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TeamNotificationPrefs {
    pub pokes: bool,
    pub mentions: bool,
    pub watched: bool,
    pub comments: bool,
}

impl Default for TeamNotificationPrefs {
    fn default() -> Self {
        TeamNotificationPrefs {
            pokes: true,
            mentions: true,
            watched: true,
            comments: true,
        }
    }
}

/// `Settings.managed` (read-only, computed by the daemon).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedState {
    pub org_id: String,
    pub org_name: String,
    /// `Settings` key names the org controls.
    #[serde(default)]
    pub keys: Vec<String>,
    /// The most permissive mode members may use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_permission_mode: Option<PermissionMode>,
}

/// What an org admin sets (`org.settings.managed`); every field optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permission_mode: Option<PermissionMode>,
    /// Order: plan < default < acceptEdits < auto < bypassPermissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_permission_mode: Option<PermissionMode>,
    /// Only `true` is meaningful (forces on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enterprise_privacy: Option<bool>,
    /// Only `false` is meaningful (forces off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_agents_edit_workspaces: Option<bool>,
    /// Only `false` is meaningful (forces off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_agents_use_previews: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

impl ManagedSettings {
    /// The `Settings` keys these managed settings control (§6.2 mapping).
    pub fn controlled_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        if self.default_permission_mode.is_some() || self.max_permission_mode.is_some() {
            keys.push("defaultPermissionMode".to_owned());
        }
        if self.enterprise_privacy == Some(true) {
            keys.push("enterprisePrivacy".to_owned());
        }
        if self.allow_agents_edit_workspaces == Some(false) {
            keys.push("allowAgentsEditWorkspaces".to_owned());
        }
        if self.allow_agents_use_previews == Some(false) {
            keys.push("allowAgentsUsePreviews".to_owned());
        }
        if self.default_model.is_some() {
            keys.push("defaultModel".to_owned());
        }
        keys
    }
}

/// The permission-mode order used by managed clamping (§6.2):
/// plan < default < acceptEdits < auto < bypassPermissions.
pub fn permission_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::Plan => 0,
        PermissionMode::Default => 1,
        PermissionMode::AcceptEdits => 2,
        PermissionMode::Auto => 3,
        PermissionMode::BypassPermissions => 4,
    }
}

/// The M4 `Settings` keys (protocols.md §6.2), flattened into
/// [`crate::Settings`] on the wire. Every key has a default, so M3 payloads
/// decode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsM4 {
    /// Feature `browserTools`.
    pub allow_agents_use_previews: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_executable_path: Option<String>,
    pub codex_sandbox: CodexSandbox,
    /// Share my presence with my active org.
    pub presence_sharing: bool,
    pub team_notifications: TeamNotificationPrefs,
    /// Read-only: computed by the daemon (`m4::cloud::apply_managed`);
    /// ignored by `settings.update` and never stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed: Option<ManagedState>,
}

impl Default for SettingsM4 {
    fn default() -> Self {
        SettingsM4 {
            allow_agents_use_previews: false,
            codex_executable_path: None,
            codex_sandbox: CodexSandbox::WorkspaceWrite,
            presence_sharing: true,
            team_notifications: TeamNotificationPrefs::default(),
            managed: None,
        }
    }
}

impl SettingsM4 {
    /// Applies the M4 part of a `settings.update` (`managed` is never
    /// patchable).
    pub fn apply(&mut self, p: &SettingsPatchM4) {
        if let Some(v) = p.allow_agents_use_previews {
            self.allow_agents_use_previews = v;
        }
        if let Some(v) = &p.codex_executable_path {
            self.codex_executable_path = v.clone();
        }
        if let Some(v) = p.codex_sandbox {
            self.codex_sandbox = v;
        }
        if let Some(v) = p.presence_sharing {
            self.presence_sharing = v;
        }
        if let Some(v) = p.team_notifications {
            self.team_notifications = v;
        }
    }
}

/// The writable M4 keys of `settings.update` (flattened into
/// [`crate::SettingsPatch`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatchM4 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_agents_use_previews: Option<bool>,
    /// `null` clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub codex_executable_path: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_sandbox: Option<CodexSandbox>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_sharing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_notifications: Option<TeamNotificationPrefs>,
}

impl SettingsPatchM4 {
    pub fn is_empty(&self) -> bool {
        *self == SettingsPatchM4::default()
    }
}

// ---------------------------------------------------------------------------
// Jobs and internal settings keys

/// `Job.kind` values added in M4.
pub mod job_kinds {
    pub const RESTACK: &str = "restack";
    pub const STACK_SUBMIT: &str = "stackSubmit";
    pub const ARTIFACT_PUBLISH: &str = "artifactPublish";
    pub const AGENT_CONFIG_SYNC: &str = "agentConfigSync";
    pub const ALL: &[&str] = &[RESTACK, STACK_SUBMIT, ARTIFACT_PUBLISH, AGENT_CONFIG_SYNC];
}

/// Internal settings keys (§6.7). Org caches are per org id.
pub mod internal_keys {
    /// `cache.org.<orgId>.settings`: `org.settings` result JSON.
    pub fn org_settings(org_id: &str) -> String {
        format!("cache.org.{org_id}.settings")
    }
    /// `cache.org.<orgId>.snippets`: `Snippet[]` JSON.
    pub fn org_snippets(org_id: &str) -> String {
        format!("cache.org.{org_id}.snippets")
    }
    /// `cache.org.<orgId>.mcp`: `OrgMcpServer[]` JSON.
    pub fn org_mcp(org_id: &str) -> String {
        format!("cache.org.{org_id}.mcp")
    }
    /// `cache.org.<orgId>.templates`: `ArtifactTemplate[]` JSON.
    pub fn org_templates(org_id: &str) -> String {
        format!("cache.org.{org_id}.templates")
    }
    /// JSON array of org MCP server ids the user disabled (agent).
    pub const MCP_ORG_DISABLED: &str = "mcp.orgDisabled";
}

/// M4 shared methods: none (each area lists its own).
pub const METHODS: &[&str] = &[];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_kind_round_trips_unknown_values() {
        for (s, k) in [
            ("claude", AgentKind::Claude),
            ("codex", AgentKind::Codex),
            ("cursor", AgentKind::Other("cursor".into())),
        ] {
            let v: AgentKind = serde_json::from_str(&format!("\"{s}\"")).unwrap();
            assert_eq!(v, k);
            assert_eq!(serde_json::to_string(&v).unwrap(), format!("\"{s}\""));
            assert_eq!(v, s);
        }
    }

    #[test]
    fn managed_keys_follow_the_mapping() {
        let m = ManagedSettings {
            max_permission_mode: Some(PermissionMode::AcceptEdits),
            enterprise_privacy: Some(true),
            allow_agents_use_previews: Some(true),
            ..Default::default()
        };
        assert_eq!(
            m.controlled_keys(),
            vec!["defaultPermissionMode", "enterprisePrivacy"]
        );
        assert!(permission_rank(PermissionMode::Plan) < permission_rank(PermissionMode::Default));
        assert!(
            permission_rank(PermissionMode::Auto)
                < permission_rank(PermissionMode::BypassPermissions)
        );
    }

    #[test]
    fn member_state_tolerates_unknown() {
        let s: MemberState = serde_json::from_str("\"moving\"").unwrap();
        assert_eq!(s, MemberState::Unknown);
    }
}
