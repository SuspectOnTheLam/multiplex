//! `org.*` (protocols §6.4.7): org settings, MCP servers, snippets and
//! templates, proxied to the Worker (`/v1/orgs/:id/{settings,mcp-servers,
//! snippets,templates}`), and the per-org caches the rest of the daemon
//! reads (`cache.org.<orgId>.{settings,snippets,mcp,templates,name}`).
//!
//! Errors: `UNAUTHENTICATED` signed out; `NOT_FOUND` unknown org / item;
//! `INVALID_STATE` `kind: "insufficientRole"` (a member writing),
//! `kind: "personalOrg"` (writing a personal org), `kind: "offline"`
//! (cloud unreachable; reads answer from the cache with `stale: true`).

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use mx_proto::m3::chat::Snippet;
use mx_proto::m3::cloud::OrgIdParams;
use mx_proto::m4::cloud::{
    ArtifactTemplate, MAX_TEMPLATE_BYTES, OrgItemParams, OrgMcpServer, OrgMcpServersResult,
    OrgSaveMcpServerParams, OrgSaveSnippetParams, OrgSaveTemplateParams, OrgSettingsResult,
    OrgSnippetsResult, OrgTemplateResult, OrgTemplatesResult, OrgUpdateSettingsParams,
    uplink_kinds,
};
use mx_proto::m4::shared::internal_keys;
use mx_proto::rpc::Empty;
use mx_proto::{ErrorReason, Settings};
use mx_store::Queries;
use reqwest::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{Params, cached};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::m4::{params, to_value};

/// How often the active org's caches are refetched.
pub const REFRESH_EVERY: Duration = Duration::from_secs(10 * 60);
/// After a failed refresh, the next try.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// How often the loop looks for a sign-in or org switch.
const POLL: Duration = Duration::from_secs(2);

/// One kind of org content (and its uplink `data.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    Settings,
    Mcp,
    Snippets,
    Templates,
}

impl Content {
    pub const ALL: [Content; 4] = [
        Content::Settings,
        Content::Mcp,
        Content::Snippets,
        Content::Templates,
    ];

    pub fn from_kind(kind: &str) -> Option<Content> {
        Some(match kind {
            uplink_kinds::ORG_SETTINGS => Content::Settings,
            uplink_kinds::ORG_MCP => Content::Mcp,
            uplink_kinds::ORG_SNIPPETS => Content::Snippets,
            uplink_kinds::ORG_TEMPLATES => Content::Templates,
            _ => return None,
        })
    }

    fn key(self, org: &str) -> String {
        match self {
            Content::Settings => internal_keys::org_settings(org),
            Content::Mcp => internal_keys::org_mcp(org),
            Content::Snippets => internal_keys::org_snippets(org),
            Content::Templates => internal_keys::org_templates(org),
        }
    }

    fn route(self) -> &'static str {
        match self {
            Content::Settings => "settings",
            Content::Mcp => "mcp-servers",
            Content::Snippets => "snippets",
            Content::Templates => "templates",
        }
    }
}

/// `cache.org.<orgId>.name`: the org's display name (for "Managed by …").
pub fn name_key(org: &str) -> String {
    format!("cache.org.{org}.name")
}

/// A path segment, percent-encoded.
pub(crate) fn seg(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

fn org_path(org: &str, what: &str) -> String {
    format!("/v1/orgs/{}/{what}", seg(org))
}

/// -32602 with a `data.kind`.
pub(crate) fn invalid_kind(kind: &str, message: impl Into<String>) -> ApiError {
    let mut e = ApiError::invalid_params(message);
    e.0.data = Some(json!({ "kind": kind }));
    e
}

/// Whether the cloud could not be reached.
pub(crate) fn is_offline(e: &ApiError) -> bool {
    e.kind() == Some("offline")
}

/// Maps a cloud error of an `org.*` call to the §6.4.7 kinds.
fn org_error(e: ApiError) -> ApiError {
    match e.kind() {
        Some("offline") => ApiError::kinded(
            ErrorReason::InvalidState,
            "offline",
            "the Multiplex cloud can't be reached; try again when you're online",
        ),
        Some("forbidden" | "insufficientRole") => ApiError::kinded(
            ErrorReason::InvalidState,
            "insufficientRole",
            "only an owner or admin of the organization can change this",
        ),
        Some("personalOrg") => personal_org(),
        Some(k @ ("duplicateName" | "duplicateKeyword")) => invalid_kind(k, e.message().to_owned()),
        _ => e,
    }
}

fn personal_org() -> ApiError {
    ApiError::kinded(
        ErrorReason::InvalidState,
        "personalOrg",
        "a personal organization has no organization settings",
    )
}

fn settings_now(d: &Daemon) -> Option<Settings> {
    d.store.read(|r| r.get_settings()).ok()
}

/// Whether `org` is the signed-in user's personal org.
fn is_personal(d: &Daemon, org: &str) -> bool {
    settings_now(d)
        .and_then(|s| s.account)
        .is_some_and(|a| a.user_id == org)
}

async fn put_cache<T: Serialize>(d: &Daemon, key: String, value: &T) -> ApiResult<()> {
    let json = serde_json::to_string(value)?;
    d.store
        .write_async(move |w| w.put_internal(&key, &json))
        .await?;
    Ok(())
}

fn decode<T: DeserializeOwned>(v: Value, what: &str) -> ApiResult<T> {
    serde_json::from_value(v)
        .map_err(|e| ApiError::internal(format!("the cloud sent an unexpected {what}: {e}")))
}

// ---- fetching and caching -------------------------------------------------------------

async fn fetch(d: &Daemon, org: &str, what: Content) -> ApiResult<Value> {
    d.cloud
        .api(Method::GET, &org_path(org, what.route()), None)
        .await
}

/// Fetches `what` of `org` and caches it (the cache holds the bare list for
/// MCP servers, snippets and templates, the whole result for settings).
async fn fetch_and_cache(d: &Arc<Daemon>, org: &str, what: Content) -> ApiResult<Value> {
    let v = fetch(d, org, what).await?;
    let before = super::managed(d);
    let out = match what {
        Content::Settings => {
            let s: OrgSettingsResult = decode(v, "org settings")?;
            put_cache(d, what.key(org), &s).await?;
            to_value(s)?
        }
        Content::Mcp => {
            let s: OrgMcpServersResult = decode(v, "MCP server list")?;
            put_cache(d, what.key(org), &s.servers).await?;
            to_value(s)?
        }
        Content::Snippets => {
            let s: OrgSnippetsResult = decode(v, "snippet list")?;
            put_cache(d, what.key(org), &s.snippets).await?;
            to_value(s)?
        }
        Content::Templates => {
            let s: OrgTemplatesResult = decode(v, "template list")?;
            put_cache(d, what.key(org), &s.templates).await?;
            to_value(s)?
        }
    };
    if what == Content::Settings && super::managed(d) != before {
        super::publish_settings(d);
    }
    Ok(out)
}

/// The cached answer of a read, marked `stale: true`.
fn stale(d: &Daemon, org: &str, what: Content) -> Option<Value> {
    let key = what.key(org);
    let mut v = match what {
        Content::Settings => to_value(cached::<OrgSettingsResult>(d, &key)?).ok()?,
        Content::Mcp => json!({ "servers": cached::<Vec<OrgMcpServer>>(d, &key)? }),
        Content::Snippets => json!({ "snippets": cached::<Vec<Snippet>>(d, &key)? }),
        Content::Templates => json!({ "templates": cached::<Vec<ArtifactTemplate>>(d, &key)? }),
    };
    v["stale"] = json!(true);
    Some(v)
}

/// A read: from the cloud (and cached), or from the cache while offline.
async fn read(d: &Arc<Daemon>, org: &str, what: Content) -> ApiResult<Value> {
    if is_personal(d, org) {
        return Ok(match what {
            Content::Settings => to_value(OrgSettingsResult::default())?,
            Content::Mcp => json!({"servers": []}),
            Content::Snippets => json!({"snippets": []}),
            Content::Templates => json!({"templates": []}),
        });
    }
    match fetch_and_cache(d, org, what).await {
        Ok(v) => Ok(v),
        Err(e) if is_offline(&e) => stale(d, org, what).ok_or_else(|| org_error(e)),
        Err(e) => {
            if e.is(ErrorReason::NotFound) {
                forget(d, org).await;
            }
            Err(org_error(e))
        }
    }
}

/// Refetches `what` of `org` (uplink events, the refresh loop, after writes).
pub async fn refresh(d: &Arc<Daemon>, org: &str, what: &[Content]) -> ApiResult<()> {
    if is_personal(d, org) {
        return Ok(());
    }
    if what.contains(&Content::Settings) {
        remember_name(d, org).await;
    }
    for w in what {
        if let Err(e) = fetch_and_cache(d, org, *w).await {
            if e.is(ErrorReason::NotFound) {
                // No longer a member (or the org is gone): drop its caches.
                forget(d, org).await;
                return Err(e);
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Caches the org's name from `/v1/me`.
async fn remember_name(d: &Arc<Daemon>, org: &str) {
    let Some(me) = d.cloud.me_cached(Duration::from_secs(60)).await else {
        return;
    };
    if let Some(o) = me.orgs.iter().find(|o| o.id == org) {
        let _ = put_cache(d, name_key(org), &o.name).await;
    }
}

/// Drops every cache of `org`.
pub async fn forget(d: &Arc<Daemon>, org: &str) {
    let before = super::managed(d);
    let keys: Vec<String> = Content::ALL
        .iter()
        .map(|c| c.key(org))
        .chain([name_key(org)])
        .collect();
    let _ = d
        .store
        .write_async(move |w| {
            for k in &keys {
                w.delete_internal(k)?;
            }
            Ok::<_, mx_store::StoreError>(())
        })
        .await;
    if super::managed(d) != before {
        super::publish_settings(d);
    }
}

/// Keeps the active team org's caches fresh: on sign-in, on an org switch
/// (both wake the loop at once), every [`REFRESH_EVERY`]; drops them on
/// sign-out. Uplink `org.*` events refetch on their own task
/// ([`super::on_uplink_event`]).
pub async fn refresh_loop(weak: Weak<Daemon>) {
    let mut last: Option<(bool, Option<String>)> = None;
    let mut next_full = Instant::now();
    loop {
        let wake = {
            let Some(d) = weak.upgrade() else { return };
            let signed_in = d.cloud.is_signed_in();
            let org = settings_now(&d).as_ref().and_then(super::active_team_org);
            let key = (signed_in, org.clone());
            if let Some((was_signed_in, was_org)) = &last
                && *was_signed_in
                && !signed_in
                && let Some(o) = was_org
            {
                forget(&d, o).await;
            }
            let changed = last.as_ref() != Some(&key);
            if signed_in
                && let Some(o) = &org
                && (changed || Instant::now() >= next_full)
            {
                next_full = match refresh(&d, o, &Content::ALL).await {
                    Ok(()) => Instant::now() + REFRESH_EVERY,
                    Err(e) => {
                        tracing::debug!(org = %o, "org refresh: {}", e.message());
                        Instant::now() + RETRY_AFTER
                    }
                };
            }
            last = Some(key);
            // Woken at once by a sign-in, sign-out or settings change (an
            // org switch); the poll interval covers the rest.
            let d2 = d.clone();
            async move { d2.cloud.account_or_settings_changed().await }
        };
        tokio::select! {
            _ = tokio::time::sleep(POLL) => {}
            _ = wake => {}
        }
    }
}

/// One template's HTML (`GET /v1/orgs/:id/templates/:tid`).
pub async fn template_html(d: &Arc<Daemon>, org: &str, id: &str) -> ApiResult<String> {
    let v = d
        .cloud
        .api(
            Method::GET,
            &format!("{}/{}", org_path(org, "templates"), seg(id)),
            None,
        )
        .await
        .map_err(org_error)?;
    v.get("html")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ApiError::internal("the cloud sent a template without HTML"))
}

// ---- methods --------------------------------------------------------------------------

pub async fn dispatch(d: &Arc<Daemon>, method: &str, p: &Params) -> Option<ApiResult<Value>> {
    Some(match method {
        "org.settings" => read_method(d, p, Content::Settings).await,
        "org.mcpServers" => read_method(d, p, Content::Mcp).await,
        "org.snippets" => read_method(d, p, Content::Snippets).await,
        "org.templates" => read_method(d, p, Content::Templates).await,
        "org.template" => template(d, p).await,
        "org.updateSettings" => update_settings(d, p).await,
        "org.saveMcpServer" => save_mcp(d, p).await,
        "org.saveSnippet" => save_snippet(d, p).await,
        "org.saveTemplate" => save_template(d, p).await,
        "org.deleteMcpServer" => delete_item(d, p, Content::Mcp).await,
        "org.deleteSnippet" => delete_item(d, p, Content::Snippets).await,
        "org.deleteTemplate" => delete_item(d, p, Content::Templates).await,
        _ => return None,
    })
}

/// `org.template {orgId, id}`: one template with its HTML (from the cloud;
/// the HTML is not cached).
async fn template(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: OrgItemParams = params(p)?;
    if !d.cloud.is_signed_in() {
        return Err(ApiError::unauthenticated("not signed in to Multiplex"));
    }
    if p.org_id.is_empty() || p.id.is_empty() {
        return Err(ApiError::invalid_params("orgId and id are required"));
    }
    if is_personal(d, &p.org_id) {
        return Err(ApiError::not_found(format!("template {} not found", p.id)));
    }
    let v = d
        .cloud
        .api(
            Method::GET,
            &format!("{}/{}", org_path(&p.org_id, "templates"), seg(&p.id)),
            None,
        )
        .await
        .map_err(org_error)?;
    let t: OrgTemplateResult = decode(v, "template")?;
    to_value(t)
}

async fn read_method(d: &Arc<Daemon>, p: &Params, what: Content) -> ApiResult<Value> {
    let p: OrgIdParams = params(p)?;
    read(d, &p.org_id, what).await
}

/// Common checks of a write: signed in, not a personal org.
fn writable(d: &Daemon, org: &str) -> ApiResult<()> {
    if !d.cloud.is_signed_in() {
        return Err(ApiError::unauthenticated("not signed in to Multiplex"));
    }
    if org.is_empty() {
        return Err(ApiError::invalid_params("orgId is required"));
    }
    if is_personal(d, org) {
        return Err(personal_org());
    }
    Ok(())
}

/// After a write: refresh the cache the rest of the daemon reads (best
/// effort; the uplink event refreshes other devices).
async fn after_write(d: &Arc<Daemon>, org: &str, what: Content) {
    if let Err(e) = refresh(d, org, &[what]).await {
        tracing::debug!(org, "org cache refresh after a write: {}", e.message());
    }
}

async fn update_settings(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: OrgUpdateSettingsParams = params(p)?;
    writable(d, &p.org_id)?;
    let mut body = serde_json::Map::new();
    if let Some(m) = &p.managed {
        body.insert("managed".into(), to_value(m)?);
    }
    if let Some(pr) = &p.prompts {
        body.insert("prompts".into(), to_value(pr)?);
    }
    let v = d
        .cloud
        .api(
            Method::PATCH,
            &org_path(&p.org_id, "settings"),
            Some(Value::Object(body)),
        )
        .await
        .map_err(org_error)?;
    let s: OrgSettingsResult = decode(v, "org settings")?;
    let before = super::managed(d);
    put_cache(d, Content::Settings.key(&p.org_id), &s).await?;
    if super::managed(d) != before {
        super::publish_settings(d);
    }
    to_value(s)
}

/// An MCP server URL must be https (no credentials in it).
pub fn valid_mcp_url(url: &str) -> bool {
    url::Url::parse(url.trim()).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

async fn save_mcp(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: OrgSaveMcpServerParams = params(p)?;
    writable(d, &p.org_id)?;
    let name = p.name.trim().to_owned();
    if !crate::m3::agent::mcp::valid_name(&name) {
        return Err(ApiError::invalid_params(
            "name must be 1–40 letters, digits, - or _",
        ));
    }
    if !valid_mcp_url(&p.url) {
        return Err(invalid_kind(
            "url",
            "the server URL must start with https://",
        ));
    }
    let body = json!({"name": name, "url": p.url.trim(), "transport": p.transport, "auth": p.auth});
    let (method, path) = match &p.id {
        Some(id) => (
            Method::PATCH,
            format!("{}/{}", org_path(&p.org_id, "mcp-servers"), seg(id)),
        ),
        None => (Method::POST, org_path(&p.org_id, "mcp-servers")),
    };
    let v = d
        .cloud
        .api(method, &path, Some(body))
        .await
        .map_err(org_error)?;
    let s: OrgMcpServer = decode(v, "MCP server")?;
    after_write(d, &p.org_id, Content::Mcp).await;
    to_value(s)
}

async fn save_snippet(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    use crate::m3::chat::snippets::{MAX_BODY_CHARS, MAX_NAME_CHARS, valid_keyword};
    let p: OrgSaveSnippetParams = params(p)?;
    writable(d, &p.org_id)?;
    let name = p.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::invalid_params(format!(
            "name must be 1–{MAX_NAME_CHARS} characters"
        )));
    }
    if p.body.trim().is_empty() || p.body.chars().count() > MAX_BODY_CHARS {
        return Err(ApiError::invalid_params(format!(
            "body must be 1–{MAX_BODY_CHARS} characters"
        )));
    }
    let keyword = p
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());
    if keyword.is_some_and(|k| !valid_keyword(k)) {
        return Err(ApiError::invalid_params(
            "keyword must be 1–32 lowercase letters, digits or dashes",
        ));
    }
    let body = json!({"name": name, "keyword": keyword, "body": p.body});
    let (method, path) = match &p.id {
        Some(id) => (
            Method::PATCH,
            format!("{}/{}", org_path(&p.org_id, "snippets"), seg(id)),
        ),
        None => (Method::POST, org_path(&p.org_id, "snippets")),
    };
    let v = d
        .cloud
        .api(method, &path, Some(body))
        .await
        .map_err(org_error)?;
    let s: Snippet = decode(v, "snippet")?;
    after_write(d, &p.org_id, Content::Snippets).await;
    to_value(s)
}

async fn save_template(d: &Arc<Daemon>, p: &Params) -> ApiResult<Value> {
    let p: OrgSaveTemplateParams = params(p)?;
    writable(d, &p.org_id)?;
    let name = p.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::invalid_params("name must be 1–100 characters"));
    }
    // Editing an existing template may leave the HTML out (it stays).
    let keep_html = p.id.is_some() && p.html.is_empty();
    if !keep_html && p.html.trim().is_empty() {
        return Err(ApiError::invalid_params("the template HTML is empty"));
    }
    if p.html.len() > MAX_TEMPLATE_BYTES {
        return Err(invalid_kind(
            "tooLarge",
            format!("templates are at most {} KiB", MAX_TEMPLATE_BYTES / 1024),
        ));
    }
    let description = p
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut body = json!({"name": name, "description": description});
    if !keep_html {
        body["html"] = json!(p.html);
    }
    let (method, path) = match &p.id {
        Some(id) => (
            Method::PATCH,
            format!("{}/{}", org_path(&p.org_id, "templates"), seg(id)),
        ),
        None => (Method::POST, org_path(&p.org_id, "templates")),
    };
    let v = d
        .cloud
        .api(method, &path, Some(body))
        .await
        .map_err(org_error)?;
    let t: ArtifactTemplate = decode(v, "template")?;
    after_write(d, &p.org_id, Content::Templates).await;
    to_value(t)
}

async fn delete_item(d: &Arc<Daemon>, p: &Params, what: Content) -> ApiResult<Value> {
    let p: OrgItemParams = params(p)?;
    writable(d, &p.org_id)?;
    d.cloud
        .api(
            Method::DELETE,
            &format!("{}/{}", org_path(&p.org_id, what.route()), seg(&p.id)),
            None,
        )
        .await
        .map_err(org_error)?;
    after_write(d, &p.org_id, what).await;
    to_value(Empty {})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_urls() {
        assert_eq!(Content::from_kind("org.mcp"), Some(Content::Mcp));
        assert_eq!(Content::from_kind("org.other"), None);
        assert_eq!(Content::Settings.key("o1"), "cache.org.o1.settings");
        assert_eq!(name_key("o1"), "cache.org.o1.name");
        assert!(valid_mcp_url("https://mcp.linear.app/sse"));
        assert!(!valid_mcp_url("http://mcp.linear.app/sse"));
        assert!(!valid_mcp_url("https://u:p@x.example"));
        assert!(!valid_mcp_url("nope"));
        assert_eq!(org_path("a b", "settings"), "/v1/orgs/a%20b/settings");
    }

    #[test]
    fn error_kinds() {
        let off = ApiError::kinded(ErrorReason::Internal, "offline", "x");
        assert_eq!(org_error(off).kind(), Some("offline"));
        let forbidden = ApiError::kinded(ErrorReason::InvalidState, "forbidden", "x");
        assert_eq!(org_error(forbidden).kind(), Some("insufficientRole"));
        let dup = ApiError::kinded(ErrorReason::InvalidState, "duplicateName", "x");
        let e = org_error(dup);
        assert_eq!(e.kind(), Some("duplicateName"));
        assert_eq!(e.0.code, -32602);
    }
}
