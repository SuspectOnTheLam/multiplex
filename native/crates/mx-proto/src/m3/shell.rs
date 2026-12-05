//! M3 shell wire types (protocols.md §5.4.5): sections, organize,
//! diagnostics. Owner: shell.

use serde::{Deserialize, Serialize};

use crate::m3::shared::WorkspaceStatusLabel;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionCreateParams {
    /// 1–60 chars.
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionUpdateParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `workspace.organize` (§4.6 `OrganizeParams` without the id). Each field:
/// absent = unchanged, `null` = clear.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganizeParams {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub status: Option<Option<WorkspaceStatusLabel>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub section_id: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub sort_order: Option<Option<i64>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOrganizeParams {
    pub id: String,
    #[serde(flatten)]
    pub organize: OrganizeParams,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOrganizeManyParams {
    pub ids: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub status: Option<Option<WorkspaceStatusLabel>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::nullable"
    )]
    pub section_id: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redact: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsItem {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsSection {
    pub title: String,
    pub items: Vec<DiagnosticsItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsResult {
    pub generated_at: i64,
    pub sections: Vec<DiagnosticsSection>,
    pub text: String,
}

pub const METHODS: &[&str] = &[
    "section.create",
    "section.update",
    "section.reorder",
    "section.delete",
    "workspace.organize",
    "workspace.organizeMany",
    "workspace.reorder",
    "daemon.diagnostics",
];

pub mod methods {
    use super::*;
    use crate::entities::Workspace;
    use crate::local::IdParams;
    use crate::m3::shared::{IdsParams, Section};
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(
        SectionCreate,
        "section.create",
        SectionCreateParams,
        Section
    );
    rpc_method!(
        SectionUpdate,
        "section.update",
        SectionUpdateParams,
        Section
    );
    rpc_method!(SectionReorder, "section.reorder", IdsParams, Empty);
    rpc_method!(SectionDelete, "section.delete", IdParams, Empty);
    rpc_method!(
        WorkspaceOrganize,
        "workspace.organize",
        WorkspaceOrganizeParams,
        Workspace
    );
    rpc_method!(
        WorkspaceOrganizeMany,
        "workspace.organizeMany",
        WorkspaceOrganizeManyParams,
        Empty
    );
    rpc_method!(WorkspaceReorder, "workspace.reorder", IdsParams, Empty);
    rpc_method!(
        DaemonDiagnostics,
        "daemon.diagnostics",
        DiagnosticsParams,
        DiagnosticsResult
    );
}
