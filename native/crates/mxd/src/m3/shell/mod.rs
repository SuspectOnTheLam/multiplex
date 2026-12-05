//! Shell area (m3-parity §7.7; owner: shell): sidebar sections, organize
//! (status, section, manual order), `workspace.update` (rename, pin) and
//! `daemon.diagnostics` (protocols §5.4.5).

pub mod diagnostics;
pub mod organize;
pub mod sections;

use std::sync::Arc;

use mx_proto::local::IdParams;
use mx_proto::m3::shared::IdsParams;
use mx_proto::m3::shell::{
    DiagnosticsParams, SectionCreateParams, SectionUpdateParams, WorkspaceOrganizeManyParams,
    WorkspaceOrganizeParams,
};
use serde_json::{Value, json};

pub use organize::{organize, organize_many, reorder, update_workspace};

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::ApiResult;
use crate::hub::Client;

/// Shell's daemon-wide state.
#[derive(Default)]
pub struct State {}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        "workspace.update" => match params(p) {
            Ok(p) => update_workspace(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "workspace.organize" => match params::<WorkspaceOrganizeParams>(p) {
            Ok(p) => organize(d, &p.id, p.organize).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "workspace.organizeMany" => match params::<WorkspaceOrganizeManyParams>(p) {
            Ok(p) => organize_many(d, p).await.map(|()| json!({})),
            Err(e) => Err(e),
        },
        "workspace.reorder" => match params::<IdsParams>(p) {
            Ok(p) => reorder(d, p.ids).await.map(|()| json!({})),
            Err(e) => Err(e),
        },
        "section.create" => match params::<SectionCreateParams>(p) {
            Ok(p) => sections::create(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "section.update" => match params::<SectionUpdateParams>(p) {
            Ok(p) => sections::update(d, p).await.and_then(to_value),
            Err(e) => Err(e),
        },
        "section.reorder" => match params::<IdsParams>(p) {
            Ok(p) => sections::reorder(d, p.ids).await.map(|()| json!({})),
            Err(e) => Err(e),
        },
        "section.delete" => match params::<IdParams>(p) {
            Ok(p) => sections::delete(d, p.id).await.map(|()| json!({})),
            Err(e) => Err(e),
        },
        "daemon.diagnostics" => match params::<DiagnosticsParams>(p) {
            Ok(p) => to_value(diagnostics::collect(d, p.redact.unwrap_or(false)).await),
            Err(e) => Err(e),
        },
        _ => return None,
    })
}

pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec!["sections", "organize", "diagnostics"]
}

pub fn start(_d: &Arc<Daemon>) {}

pub async fn shutdown(_d: &Arc<Daemon>) {}
