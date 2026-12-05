//! M4 lifecycle wire types (protocols.md §6.4.1): multi-repo projects.
//! Owner: lifecycle. `Project`, `WorkspaceMember` and `IntroMember` live in
//! [`crate::m4::shared`]; `workspace.create {projectId}` and the `stack`
//! source are fields of the M3 params.

use serde::{Deserialize, Serialize};

use crate::m3::shared::Prompts;
pub use crate::m4::shared::{IntroMember, MemberState, Project, WorkspaceMember};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectListResult {
    pub projects: Vec<Project>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCreateParams {
    pub name: String,
    /// ≥ 2 (`-32602` `kind: "tooFewRepos"`).
    pub repo_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUpdateParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Affects new workspaces only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_ids: Option<Vec<String>>,
}

/// One member's script in `project.effectiveSettings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectScript {
    pub repo_id: String,
    pub dir: String,
    pub script: String,
}

/// An environment key and the repo it comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectEnvKey {
    pub key: String,
    pub repo_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectEffectiveSettings {
    #[serde(default)]
    pub setup_scripts: Vec<ProjectScript>,
    #[serde(default)]
    pub archive_scripts: Vec<ProjectScript>,
    #[serde(default)]
    pub env_keys: Vec<ProjectEnvKey>,
    #[serde(default)]
    pub prompts: Prompts,
    #[serde(default)]
    pub archive_on_merge: bool,
    /// Human-readable conflicts (e.g. differing run modes).
    #[serde(default)]
    pub conflicts: Vec<String>,
}

/// Env var names set for project workspaces (§6.4.1).
pub mod env {
    pub const PROJECT_ID: &str = "MULTIPLEX_PROJECT_ID";
    /// Comma-separated member dirs, e.g. `api,web`.
    pub const MEMBER_DIRS: &str = "MULTIPLEX_MEMBER_DIRS";
}

pub const METHODS: &[&str] = &[
    "project.list",
    "project.create",
    "project.update",
    "project.delete",
    "project.effectiveSettings",
];

pub mod methods {
    use super::*;
    use crate::local::IdParams;
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(ProjectList, "project.list", Empty, ProjectListResult);
    rpc_method!(
        ProjectCreate,
        "project.create",
        ProjectCreateParams,
        Project
    );
    rpc_method!(
        ProjectUpdate,
        "project.update",
        ProjectUpdateParams,
        Project
    );
    rpc_method!(ProjectDelete, "project.delete", IdParams, Empty);
    rpc_method!(
        ProjectEffectiveSettingsMethod,
        "project.effectiveSettings",
        IdParams,
        ProjectEffectiveSettings
    );
}
