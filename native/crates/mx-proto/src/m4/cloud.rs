//! M4 cloud wire types (protocols.md §6.4.7): org admin, managed settings,
//! org MCP servers, snippets, prompts and templates, and HTML artifact
//! publishing. Owner: cloud. `ManagedSettings`/`ManagedState` live in
//! [`crate::m4::shared`]; the `Snippet.source` field is on the M3 type.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::m3::chat::Snippet;
pub use crate::m3::cloud::OrgIdParams;
use crate::m3::shared::Prompts;
pub use crate::m4::shared::{ManagedSettings, ManagedState};

// ---------------------------------------------------------------------------
// Org settings

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgSettingsResult {
    #[serde(default)]
    pub managed: ManagedSettings,
    #[serde(default)]
    pub prompts: Prompts,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
    /// Answered from the cache while offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgUpdateSettingsParams {
    pub org_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<ManagedSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<Prompts>,
}

/// `{orgId, id}`: org.deleteMcpServer, org.deleteSnippet, org.deleteTemplate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgItemParams {
    pub org_id: String,
    pub id: String,
}

// ---------------------------------------------------------------------------
// Org MCP servers

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgMcpTransport {
    #[default]
    Http,
    Sse,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgMcpAuth {
    #[default]
    None,
    Oauth,
}

/// An org-wide MCP server (no shared secrets: OAuth is per user).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgMcpServer {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub url: String,
    pub transport: OrgMcpTransport,
    pub auth: OrgMcpAuth,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgMcpServersResult {
    pub servers: Vec<OrgMcpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgSaveMcpServerParams {
    pub org_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    /// https only.
    pub url: String,
    pub transport: OrgMcpTransport,
    pub auth: OrgMcpAuth,
}

// ---------------------------------------------------------------------------
// Org snippets

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgSnippetsResult {
    pub snippets: Vec<Snippet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgSaveSnippetParams {
    pub org_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    pub body: String,
}

// ---------------------------------------------------------------------------
// Org artifact templates

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactTemplate {
    pub id: String,
    pub org_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgTemplatesResult {
    pub templates: Vec<ArtifactTemplate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
}

/// `org.template`: one template with its HTML (admins prefill the editor).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgTemplateResult {
    #[serde(flatten)]
    pub template: ArtifactTemplate,
    pub html: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgSaveTemplateParams {
    pub org_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// ≤ 512 KiB (`-32602` `kind: "tooLarge"`).
    pub html: String,
}

// ---------------------------------------------------------------------------
// Published artifacts

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArtifactVisibility {
    #[default]
    Private,
    Org,
    Public,
}

impl ArtifactVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            ArtifactVisibility::Private => "private",
            ArtifactVisibility::Org => "org",
            ArtifactVisibility::Public => "public",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishedArtifact {
    pub id: String,
    pub org_id: String,
    pub owner_id: String,
    pub owner_login: String,
    pub title: String,
    pub visibility: ArtifactVisibility,
    pub version: u32,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub comments: u32,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactPublishParams {
    pub workspace_id: String,
    /// Inside the workspace's `.multiplex/` folder; `.html`/`.htm`/`.md`.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub visibility: ArtifactVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArtifactScope {
    #[default]
    Mine,
    Org,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactPublishedParams {
    pub scope: ArtifactScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactPublishedResult {
    pub artifacts: Vec<PublishedArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactVersion {
    pub version: u32,
    pub size: u64,
    pub created_at: i64,
    pub created_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactVersionsResult {
    pub versions: Vec<ArtifactVersion>,
}

/// `{id, version?}`: artifact.content, artifact.comments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactVersionParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactContentResult {
    pub html: String,
    pub version: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactSetVisibilityParams {
    pub id: String,
    pub visibility: ArtifactVisibility,
}

/// Where a comment points (free-form object on the wire).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactCommentAnchor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactComment {
    pub id: String,
    pub artifact_id: String,
    pub version: u32,
    pub user_id: String,
    pub login: String,
    pub body: String,
    /// Free-form (`ArtifactCommentAnchor` when written by Multiplex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Value>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactCommentsResult {
    pub comments: Vec<ArtifactComment>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactCommentParams {
    pub id: String,
    pub version: u32,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<ArtifactCommentAnchor>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactResolveCommentParams {
    pub id: String,
    pub comment_id: String,
    pub resolved: bool,
}

/// Limits (§6.4.7).
pub const MAX_ARTIFACT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ARTIFACT_VERSIONS: u32 = 50;
pub const MAX_TEMPLATE_BYTES: usize = 512 * 1024;

/// `data.kind` values of org events on the uplink `team` topic.
pub mod uplink_kinds {
    pub const ORG_SETTINGS: &str = "org.settings";
    pub const ORG_MCP: &str = "org.mcp";
    pub const ORG_SNIPPETS: &str = "org.snippets";
    pub const ORG_TEMPLATES: &str = "org.templates";
    /// Prefix the uplink router sends to `m4::cloud::on_uplink_event`.
    pub const PREFIX: &str = "org.";
}

pub const METHODS: &[&str] = &[
    "org.settings",
    "org.updateSettings",
    "org.mcpServers",
    "org.saveMcpServer",
    "org.deleteMcpServer",
    "org.snippets",
    "org.saveSnippet",
    "org.deleteSnippet",
    "org.templates",
    "org.template",
    "org.saveTemplate",
    "org.deleteTemplate",
    "artifact.publish",
    "artifact.published",
    "artifact.versions",
    "artifact.content",
    "artifact.setVisibility",
    "artifact.unpublish",
    "artifact.comments",
    "artifact.comment",
    "artifact.resolveComment",
];

pub mod methods {
    use super::*;
    use crate::local::IdParams;
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(OrgSettings, "org.settings", OrgIdParams, OrgSettingsResult);
    rpc_method!(
        OrgUpdateSettings,
        "org.updateSettings",
        OrgUpdateSettingsParams,
        OrgSettingsResult
    );
    rpc_method!(
        OrgMcpServers,
        "org.mcpServers",
        OrgIdParams,
        OrgMcpServersResult
    );
    rpc_method!(
        OrgSaveMcpServer,
        "org.saveMcpServer",
        OrgSaveMcpServerParams,
        OrgMcpServer
    );
    rpc_method!(
        OrgDeleteMcpServer,
        "org.deleteMcpServer",
        OrgItemParams,
        Empty
    );
    rpc_method!(OrgSnippets, "org.snippets", OrgIdParams, OrgSnippetsResult);
    rpc_method!(
        OrgSaveSnippet,
        "org.saveSnippet",
        OrgSaveSnippetParams,
        Snippet
    );
    rpc_method!(OrgDeleteSnippet, "org.deleteSnippet", OrgItemParams, Empty);
    rpc_method!(
        OrgTemplates,
        "org.templates",
        OrgIdParams,
        OrgTemplatesResult
    );
    rpc_method!(
        OrgTemplate,
        "org.template",
        OrgItemParams,
        OrgTemplateResult
    );
    rpc_method!(
        OrgSaveTemplate,
        "org.saveTemplate",
        OrgSaveTemplateParams,
        ArtifactTemplate
    );
    rpc_method!(
        OrgDeleteTemplate,
        "org.deleteTemplate",
        OrgItemParams,
        Empty
    );
    rpc_method!(
        ArtifactPublish,
        "artifact.publish",
        ArtifactPublishParams,
        PublishedArtifact
    );
    rpc_method!(
        ArtifactPublished,
        "artifact.published",
        ArtifactPublishedParams,
        ArtifactPublishedResult
    );
    rpc_method!(
        ArtifactVersions,
        "artifact.versions",
        IdParams,
        ArtifactVersionsResult
    );
    rpc_method!(
        ArtifactContent,
        "artifact.content",
        ArtifactVersionParams,
        ArtifactContentResult
    );
    rpc_method!(
        ArtifactSetVisibility,
        "artifact.setVisibility",
        ArtifactSetVisibilityParams,
        PublishedArtifact
    );
    rpc_method!(ArtifactUnpublish, "artifact.unpublish", IdParams, Empty);
    rpc_method!(
        ArtifactComments,
        "artifact.comments",
        ArtifactVersionParams,
        ArtifactCommentsResult
    );
    rpc_method!(
        ArtifactCommentMethod,
        "artifact.comment",
        ArtifactCommentParams,
        ArtifactComment
    );
    rpc_method!(
        ArtifactResolveComment,
        "artifact.resolveComment",
        ArtifactResolveCommentParams,
        ArtifactComment
    );
}
