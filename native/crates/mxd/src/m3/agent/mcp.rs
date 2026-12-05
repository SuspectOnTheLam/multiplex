//! Managed remote MCP servers (`mcp.*`, protocols.md §5.4.6): CRUD over
//! the `mcp_servers` table with secrets in the Keychain, OAuth, testing,
//! importing from other tools, and the servers handed to each session.
//!
//! Keychain items (service `build.multiplex.mcp`), by server id:
//! `<id>/bearer`, `<id>/headers` (JSON object), `<id>/clientSecret`,
//! `<id>/oauth` (tokens), `<id>/dcr` (a dynamically registered client).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use mx_proto::m3::agent::{
    McpAuth, McpConnectResult, McpImportCandidate, McpImportCandidatesResult, McpListResult,
    McpScope, McpServer, McpServerInput, McpServerStatus, McpSource, McpTestResult, McpTransport,
    McpUpdateParams,
};
use mx_proto::rpc::Empty;
use mx_proto::sidecar::{McpServerConfig, McpServerType};
use mx_proto::{ErrorReason, Repo};
use mx_store::Queries;
use serde::{Deserialize, Serialize};

use super::import::{self, Found};
use super::mcp_client::{self, ProbeError};
use super::oauth::{self, OauthError, Pending, Tokens};
use super::secrets::Secrets;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::m4::agent::org_mcp;

/// The built-in server's name; managed servers can't take it.
pub const RESERVED_NAME: &str = "multiplex";

fn secrets(d: &Daemon) -> Secrets {
    d.m3.agent.mcp_secrets()
}

fn key(id: &str, what: &str) -> String {
    format!("{id}/{what}")
}

/// A client registered with dynamic client registration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registered {
    client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    registration_endpoint: String,
}

// ---- validation -------------------------------------------------------------------

pub fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn check_name(name: &str) -> ApiResult<()> {
    if !valid_name(name) {
        return Err(ApiError::invalid_params(
            "name must be 1–40 letters, digits, - or _",
        ));
    }
    if name.eq_ignore_ascii_case(RESERVED_NAME) {
        return Err(ApiError::invalid_params(format!(
            "“{RESERVED_NAME}” is the name of Multiplex's own tools"
        )));
    }
    Ok(())
}

fn check_url(url: &str) -> ApiResult<()> {
    if !import::url_allowed(url) {
        return Err(ApiError::invalid_params(
            "url must be https (http is allowed only on this Mac: localhost or 127.0.0.1)",
        ));
    }
    Ok(())
}

fn check_headers(h: &BTreeMap<String, String>) -> ApiResult<()> {
    for (k, v) in h {
        let name_ok = !k.is_empty()
            && k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
        if !name_ok {
            return Err(ApiError::invalid_params(format!(
                "“{k}” isn't a valid header name"
            )));
        }
        if v.chars().any(|c| c == '\r' || c == '\n') {
            return Err(ApiError::invalid_params(format!(
                "the value of {k} contains a line break"
            )));
        }
    }
    Ok(())
}

async fn check_scope(d: &Arc<Daemon>, scope: McpScope, repo_id: &Option<String>) -> ApiResult<()> {
    match (scope, repo_id) {
        (McpScope::User, _) => Ok(()),
        (McpScope::Repo, None) => Err(ApiError::invalid_params(
            "repoId is required for a repository server",
        )),
        (McpScope::Repo, Some(id)) => {
            let id = id.clone();
            d.store.read_async(move |r| r.get_repo(&id)).await?;
            Ok(())
        }
        // M4 foundation: org servers come from the org, never from mcp.add.
        (McpScope::Org, _) => Err(ApiError::kinded(
            mx_proto::ErrorReason::InvalidState,
            "orgServer",
            "organization servers are managed by your organization",
        )),
    }
}

// ---- CRUD ---------------------------------------------------------------------------

pub async fn list(d: &Arc<Daemon>) -> ApiResult<McpListResult> {
    let mut servers = d
        .store
        .read_async(|r| mx_store::m3::mcp_servers::list(r))
        .await?;
    // M4 agent: the active org's servers follow the local ones.
    let org = org_mcp::servers(d, &servers, |id| load_tokens(d, id).is_some());
    servers.extend(org);
    Ok(McpListResult { servers })
}

async fn get(d: &Arc<Daemon>, id: &str) -> ApiResult<McpServer> {
    if org_mcp::is_org_id(id) {
        return org_mcp::find(d, id, load_tokens(d, id).is_some());
    }
    let id = id.to_owned();
    Ok(d.store
        .read_async(move |r| mx_store::m3::mcp_servers::get(r, &id))
        .await?)
}

async fn save(d: &Arc<Daemon>, s: McpServer) -> ApiResult<McpServer> {
    Ok(d.store
        .write_async(move |w| mx_store::m3::mcp_servers::upsert(w, &s))
        .await?)
}

fn store_secret(d: &Daemon, id: &str, what: &str, value: Option<&str>) -> ApiResult<()> {
    let s = secrets(d);
    match value.filter(|v| !v.is_empty()) {
        Some(v) => s.set(&key(id, what), v).map_err(ApiError::internal),
        None => {
            s.delete(&key(id, what));
            Ok(())
        }
    }
}

fn forget_secrets(d: &Daemon, id: &str) {
    let s = secrets(d);
    for what in ["bearer", "headers", "clientSecret", "oauth", "dcr"] {
        s.delete(&key(id, what));
    }
}

pub async fn add(d: &Arc<Daemon>, input: McpServerInput) -> ApiResult<McpServer> {
    add_with_source(d, input, McpSource::Manual).await
}

/// The checks of a new server that need no store (-32602 on a bad one).
fn check_input(input: &McpServerInput) -> ApiResult<()> {
    check_name(input.name.trim())?;
    check_url(input.url.trim())?;
    let headers = input.headers.clone().unwrap_or_default();
    match input.auth {
        McpAuth::Bearer
            if input
                .bearer_token
                .as_deref()
                .is_none_or(|t| t.trim().is_empty()) =>
        {
            return Err(ApiError::invalid_params("bearerToken is required"));
        }
        McpAuth::Headers if headers.is_empty() => {
            return Err(ApiError::invalid_params("add at least one header"));
        }
        _ => {}
    }
    check_headers(&headers)
}

async fn add_with_source(
    d: &Arc<Daemon>,
    input: McpServerInput,
    source: McpSource,
) -> ApiResult<McpServer> {
    check_input(&input)?;
    let name = input.name.trim().to_owned();
    let url = input.url.trim().to_owned();
    let scope = input.scope.unwrap_or_default();
    check_scope(d, scope, &input.repo_id).await?;
    let headers = input.headers.clone().unwrap_or_default();
    let id = crate::new_id();
    let s = McpServer {
        id: id.clone(),
        name,
        url,
        transport: input.transport.unwrap_or_default(),
        auth: input.auth,
        header_names: if input.auth == McpAuth::Headers {
            headers.keys().cloned().collect()
        } else {
            Vec::new()
        },
        client_id: input
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned),
        scope,
        repo_id: (scope == McpScope::Repo)
            .then(|| input.repo_id.clone())
            .flatten(),
        enabled: input.enabled.unwrap_or(true),
        source,
        status: if input.auth == McpAuth::Oauth {
            McpServerStatus::NeedsAuth
        } else {
            McpServerStatus::Unknown
        },
        error: None,
        tool_count: None,
        updated_at: crate::now_ms(),
        // M4 foundation: local servers are never org servers.
        org_id: None,
        shadowed: None,
    };
    let saved = save(d, s).await?;
    let secrets_ok = (|| {
        if input.auth == McpAuth::Bearer {
            store_secret(
                d,
                &id,
                "bearer",
                input.bearer_token.as_deref().map(str::trim),
            )?;
        }
        if input.auth == McpAuth::Headers {
            store_secret(d, &id, "headers", Some(&serde_json::to_string(&headers)?))?;
        }
        store_secret(d, &id, "clientSecret", input.client_secret.as_deref())
    })();
    if let Err(e) = secrets_ok {
        // Don't leave a server whose credentials were not saved.
        let rid = id.clone();
        let _ = d
            .store
            .write_async(move |w| mx_store::m3::mcp_servers::delete(w, &rid))
            .await;
        forget_secrets(d, &id);
        return Err(e);
    }
    Ok(saved)
}

pub async fn update(d: &Arc<Daemon>, p: McpUpdateParams) -> ApiResult<McpServer> {
    if org_mcp::is_org_id(&p.id) {
        return update_org(d, p).await;
    }
    let mut s = get(d, &p.id).await?;
    let old_url = s.url.clone();
    let old_auth = s.auth;
    if let Some(n) = &p.name {
        check_name(n.trim())?;
        s.name = n.trim().to_owned();
    }
    if let Some(u) = &p.url {
        check_url(u)?;
        s.url = u.trim().to_owned();
    }
    if let Some(t) = p.transport {
        s.transport = t;
    }
    if let Some(a) = p.auth {
        s.auth = a;
    }
    if let Some(c) = &p.client_id {
        s.client_id = Some(c.trim().to_owned()).filter(|c| !c.is_empty());
    }
    if p.scope.is_some() || p.repo_id.is_some() {
        let scope = p.scope.unwrap_or(s.scope);
        let repo_id = p.repo_id.clone().or(s.repo_id.clone());
        check_scope(d, scope, &repo_id).await?;
        s.scope = scope;
        s.repo_id = (scope == McpScope::Repo).then_some(repo_id).flatten();
    }
    if let Some(e) = p.enabled {
        s.enabled = e;
    }
    let sec = secrets(d);
    // Credentials for the (possibly new) auth kind.
    match s.auth {
        McpAuth::Bearer => {
            if let Some(t) = p.bearer_token.as_deref().map(str::trim) {
                if t.is_empty() {
                    return Err(ApiError::invalid_params("bearerToken can't be empty"));
                }
                store_secret(d, &s.id, "bearer", Some(t))?;
            } else if sec.get(&key(&s.id, "bearer")).is_none() {
                return Err(ApiError::invalid_params("bearerToken is required"));
            }
        }
        McpAuth::Headers => {
            if let Some(h) = &p.headers {
                if h.is_empty() {
                    return Err(ApiError::invalid_params("add at least one header"));
                }
                check_headers(h)?;
                store_secret(d, &s.id, "headers", Some(&serde_json::to_string(h)?))?;
                s.header_names = h.keys().cloned().collect();
            } else if s.header_names.is_empty() {
                return Err(ApiError::invalid_params("add at least one header"));
            }
        }
        McpAuth::None | McpAuth::Oauth => {}
    }
    if s.auth != McpAuth::Bearer {
        sec.delete(&key(&s.id, "bearer"));
    }
    if s.auth != McpAuth::Headers {
        sec.delete(&key(&s.id, "headers"));
        s.header_names.clear();
    }
    if let Some(cs) = &p.client_secret {
        store_secret(d, &s.id, "clientSecret", Some(cs.trim()))?;
    }
    // A sign-in belongs to one URL and client.
    let signed_in_elsewhere = s.url != old_url
        || s.auth != McpAuth::Oauth
        || p.client_id.is_some()
        || p.client_secret.is_some();
    if old_auth == McpAuth::Oauth && signed_in_elsewhere {
        sec.delete(&key(&s.id, "oauth"));
        sec.delete(&key(&s.id, "dcr"));
    }
    let credentials_changed = s.url != old_url
        || s.auth != old_auth
        // A new client id or secret drops the sign-in (above).
        || (old_auth == McpAuth::Oauth && signed_in_elsewhere)
        || p.bearer_token.is_some()
        || p.headers.is_some()
        || p.transport.is_some();
    if credentials_changed {
        s.status = if s.auth == McpAuth::Oauth && sec.get(&key(&s.id, "oauth")).is_none() {
            McpServerStatus::NeedsAuth
        } else {
            McpServerStatus::Unknown
        };
        s.error = None;
        s.tool_count = None;
    }
    s.updated_at = crate::now_ms();
    save(d, s).await
}

/// M4 agent: an org server takes only `enabled` (a per-user override).
async fn update_org(d: &Arc<Daemon>, p: McpUpdateParams) -> ApiResult<McpServer> {
    get(d, &p.id).await?;
    let others = [
        ("name", p.name.is_some()),
        ("url", p.url.is_some()),
        ("transport", p.transport.is_some()),
        ("auth", p.auth.is_some()),
        ("bearerToken", p.bearer_token.is_some()),
        ("headers", p.headers.is_some()),
        ("clientId", p.client_id.is_some()),
        ("clientSecret", p.client_secret.is_some()),
        ("scope", p.scope.is_some()),
        ("repoId", p.repo_id.is_some()),
    ];
    if let Some((field, _)) = others.iter().find(|(_, set)| *set) {
        return Err(org_mcp::refused(field));
    }
    if let Some(e) = p.enabled {
        org_mcp::set_enabled(d, &p.id, e).await?;
    }
    get(d, &p.id).await
}

pub async fn remove(d: &Arc<Daemon>, id: &str) -> ApiResult<Empty> {
    if org_mcp::is_org_id(id) {
        return Err(org_mcp::refused("remove"));
    }
    let rid = id.to_owned();
    d.store
        .write_async(move |w| mx_store::m3::mcp_servers::delete(w, &rid))
        .await?;
    forget_secrets(d, id);
    d.m3.agent
        .oauth
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, p| p.server_id != id);
    d.m3.agent
        .oauth_refresh
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(id);
    Ok(Empty {})
}

async fn set_status(
    d: &Arc<Daemon>,
    id: &str,
    status: McpServerStatus,
    error: Option<String>,
    tool_count: Option<u32>,
) -> ApiResult<McpServer> {
    if org_mcp::is_org_id(id) {
        org_mcp::set_status(d, id, status, error, tool_count);
        return get(d, id).await;
    }
    let mut s = get(d, id).await?;
    s.status = status;
    s.error = error;
    if tool_count.is_some() || status != McpServerStatus::Connected {
        s.tool_count = tool_count;
    }
    s.updated_at = crate::now_ms();
    save(d, s).await
}

// ---- credentials --------------------------------------------------------------------

/// Why a server can't be used right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoAuth {
    /// Sign in (again).
    NeedsAuth(String),
}

fn load_tokens(d: &Daemon, id: &str) -> Option<Tokens> {
    secrets(d)
        .get(&key(id, "oauth"))
        .and_then(|s| serde_json::from_str(&s).ok())
}

fn save_tokens(d: &Daemon, id: &str, t: &Tokens) -> ApiResult<()> {
    store_secret(d, id, "oauth", Some(&serde_json::to_string(t)?))
}

/// A valid access token, refreshed when it expires within the margin.
///
/// Refreshes of one server run one at a time; another server's slow token
/// endpoint never holds this one up. While a refresh is in flight, callers
/// use the current token if it's still valid rather than wait for it.
async fn access_token(d: &Arc<Daemon>, s: &McpServer, horizon_ms: i64) -> Result<String, NoAuth> {
    let not_signed_in = || NoAuth::NeedsAuth("Not signed in yet.".to_owned());
    let t = load_tokens(d, &s.id).ok_or_else(not_signed_in)?;
    let now = crate::now_ms();
    if !t.needs_refresh(now + horizon_ms) {
        return Ok(t.access_token);
    }
    let lock = d.m3.agent.refresh_lock(&s.id);
    let _g = match lock.try_lock() {
        Ok(g) => g,
        Err(_) if t.expires_at.is_some_and(|at| at > now) => return Ok(t.access_token),
        Err(_) => lock.lock().await,
    };
    // Someone else may have refreshed while we waited.
    let t = load_tokens(d, &s.id).ok_or_else(not_signed_in)?;
    let now = crate::now_ms();
    if !t.needs_refresh(now + horizon_ms) {
        return Ok(t.access_token);
    }
    match oauth::refresh(&oauth::http(), &t, now).await {
        Ok(next) => {
            if let Err(e) = save_tokens(d, &s.id, &next) {
                tracing::warn!(server = %s.name, "could not save refreshed MCP tokens: {}", e.message());
            }
            tracing::info!(server = %s.name, "refreshed MCP OAuth tokens");
            Ok(next.access_token)
        }
        Err(e) => {
            tracing::info!(server = %s.name, "MCP OAuth refresh failed: {}", e.message());
            if t.expires_at.is_some_and(|at| at > now) {
                // Still valid for a little while; try again later.
                Ok(t.access_token)
            } else {
                Err(NoAuth::NeedsAuth(e.message()))
            }
        }
    }
}

/// The request headers that authenticate a server.
pub async fn auth_headers(
    d: &Arc<Daemon>,
    s: &McpServer,
) -> Result<BTreeMap<String, String>, NoAuth> {
    let mut h = BTreeMap::new();
    match s.auth {
        McpAuth::None => {}
        McpAuth::Bearer => {
            let t = secrets(d)
                .get(&key(&s.id, "bearer"))
                .ok_or_else(|| NoAuth::NeedsAuth("The bearer token is missing.".to_owned()))?;
            h.insert("Authorization".to_owned(), format!("Bearer {t}"));
        }
        McpAuth::Headers => {
            let stored: BTreeMap<String, String> = secrets(d)
                .get(&key(&s.id, "headers"))
                .and_then(|v| serde_json::from_str(&v).ok())
                .ok_or_else(|| NoAuth::NeedsAuth("The header values are missing.".to_owned()))?;
            h.extend(stored);
        }
        McpAuth::Oauth => {
            let t = access_token(d, s, 0).await?;
            h.insert("Authorization".to_owned(), format!("Bearer {t}"));
        }
    }
    Ok(h)
}

// ---- test ---------------------------------------------------------------------------

pub async fn test(d: &Arc<Daemon>, id: &str) -> ApiResult<McpTestResult> {
    let s = get(d, id).await?;
    let headers = match auth_headers(d, &s).await {
        Ok(h) => h,
        Err(NoAuth::NeedsAuth(m)) => {
            set_status(d, id, McpServerStatus::NeedsAuth, Some(m.clone()), None).await?;
            return Ok(McpTestResult {
                ok: false,
                tool_count: None,
                error: Some(m),
            });
        }
    };
    let r = mcp_client::probe(&s.url, s.transport, &headers).await;
    Ok(match r {
        Ok(n) => {
            set_status(d, id, McpServerStatus::Connected, None, Some(n)).await?;
            McpTestResult {
                ok: true,
                tool_count: Some(n),
                error: None,
            }
        }
        Err(e) => {
            let status = match (&e, s.auth) {
                (ProbeError::Unauthorized { .. }, McpAuth::Oauth | McpAuth::None) => {
                    McpServerStatus::NeedsAuth
                }
                _ => McpServerStatus::Error,
            };
            let msg = match (&e, s.auth) {
                (ProbeError::Unauthorized { .. }, McpAuth::None) => {
                    "The server needs authentication. Edit it and choose OAuth, a bearer token or headers.".to_owned()
                }
                (ProbeError::Unauthorized { .. }, McpAuth::Bearer | McpAuth::Headers) => {
                    "The server rejected the credentials.".to_owned()
                }
                _ => e.message(),
            };
            set_status(d, id, status, Some(msg.clone()), None).await?;
            McpTestResult {
                ok: false,
                tool_count: None,
                error: Some(msg),
            }
        }
    })
}

// ---- OAuth --------------------------------------------------------------------------

fn oauth_error(e: OauthError) -> ApiError {
    match e {
        OauthError::ClientIdRequired => {
            ApiError::kinded(ErrorReason::InvalidState, "clientIdRequired", e.message())
        }
        OauthError::Failed(m) => ApiError::kinded(ErrorReason::InvalidState, "oauthFailed", m),
    }
}

/// `mcp.connect`: starts an OAuth sign-in and returns the URL to open.
pub async fn connect(d: &Arc<Daemon>, id: &str) -> ApiResult<McpConnectResult> {
    let s = get(d, id).await?;
    if s.auth != McpAuth::Oauth {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "notOauth",
            "This server doesn't use OAuth.",
        ));
    }
    let client = oauth::http();
    // A 401 from the server may name its metadata document.
    let hint = match mcp_client::probe(&s.url, s.transport, &BTreeMap::new()).await {
        Err(ProbeError::Unauthorized { resource_metadata }) => resource_metadata,
        _ => None,
    };
    let endpoints = oauth::discover(&client, &s.url, hint.as_deref())
        .await
        .map_err(oauth_error)?;
    let sec = secrets(d);
    let (client_id, client_secret) = match &s.client_id {
        Some(cid) => (cid.clone(), sec.get(&key(&s.id, "clientSecret"))),
        None => {
            let known: Option<Registered> = sec
                .get(&key(&s.id, "dcr"))
                .and_then(|v| serde_json::from_str(&v).ok())
                .filter(|r: &Registered| {
                    endpoints.registration_endpoint.as_deref()
                        == Some(r.registration_endpoint.as_str())
                });
            match known {
                Some(r) => (r.client_id, r.client_secret),
                None => {
                    let reg = endpoints
                        .registration_endpoint
                        .clone()
                        .ok_or_else(|| oauth_error(OauthError::ClientIdRequired))?;
                    let (cid, secret) =
                        oauth::register(&client, &reg).await.map_err(oauth_error)?;
                    let r = Registered {
                        client_id: cid.clone(),
                        client_secret: secret.clone(),
                        registration_endpoint: reg,
                    };
                    store_secret(d, &s.id, "dcr", Some(&serde_json::to_string(&r)?))?;
                    (cid, secret)
                }
            }
        }
    };
    let (verifier, challenge) = oauth::pkce();
    let state = oauth::random_state();
    let url =
        oauth::authorize_url(&endpoints, &client_id, &challenge, &state).map_err(oauth_error)?;
    {
        let mut flows = d.m3.agent.oauth.lock().unwrap_or_else(|e| e.into_inner());
        flows.retain(|_, p| p.started.elapsed() < oauth::FLOW_TTL && p.server_id != s.id);
        flows.insert(
            state,
            Pending {
                server_id: s.id.clone(),
                verifier,
                token_endpoint: endpoints.token_endpoint,
                client_id,
                client_secret,
                resource: endpoints.resource,
                started: Instant::now(),
            },
        );
    }
    Ok(McpConnectResult { auth_url: url })
}

/// `mcp.oauthComplete`: the browser came back to `multiplex://mcp-oauth/callback`.
pub async fn oauth_complete(d: &Arc<Daemon>, callback: &str) -> ApiResult<McpServer> {
    let state = url::Url::parse(callback)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "state")
                .map(|(_, v)| v.into_owned())
        })
        .unwrap_or_default();
    let pending = {
        let mut flows = d.m3.agent.oauth.lock().unwrap_or_else(|e| e.into_inner());
        flows.retain(|_, p| p.started.elapsed() < oauth::FLOW_TTL);
        flows.remove(&state)
    };
    let Some(p) = pending else {
        return Err(ApiError::kinded(
            ErrorReason::InvalidState,
            "unknownState",
            "This sign-in link expired or was already used. Connect again.",
        ));
    };
    let code = match oauth::parse_callback(callback) {
        Ok((code, _)) => code,
        Err(e) => {
            set_status(
                d,
                &p.server_id,
                McpServerStatus::NeedsAuth,
                Some(e.message()),
                None,
            )
            .await?;
            return Err(oauth_error(e));
        }
    };
    let tokens = match oauth::exchange(&oauth::http(), &p, &code, crate::now_ms()).await {
        Ok(t) => t,
        Err(e) => {
            set_status(
                d,
                &p.server_id,
                McpServerStatus::NeedsAuth,
                Some(e.message()),
                None,
            )
            .await?;
            return Err(oauth_error(e));
        }
    };
    save_tokens(d, &p.server_id, &tokens)?;
    set_status(d, &p.server_id, McpServerStatus::Connected, None, None).await?;
    // Count the tools now that we can; the answer doesn't wait on failures.
    let _ = test(d, &p.server_id).await;
    get(d, &p.server_id).await
}

/// Refreshes OAuth tokens that expire within `horizon_ms` (background).
pub async fn refresh_due(d: &Arc<Daemon>, horizon_ms: i64) {
    let Ok(all) = list(d).await else { return };
    for s in all.servers.iter().filter(|s| s.auth == McpAuth::Oauth) {
        let Some(t) = load_tokens(d, &s.id) else {
            continue;
        };
        if !t.needs_refresh(crate::now_ms() + horizon_ms) || t.refresh_token.is_none() {
            continue;
        }
        if let Err(NoAuth::NeedsAuth(m)) = access_token(d, s, horizon_ms).await {
            let _ = set_status(d, &s.id, McpServerStatus::NeedsAuth, Some(m), None).await;
        }
    }
}

// ---- import -------------------------------------------------------------------------

async fn repo_paths(d: &Arc<Daemon>) -> Vec<PathBuf> {
    d.store
        .read_async(|r| r.list_repos())
        .await
        .map(|rs: Vec<Repo>| rs.into_iter().map(|r| PathBuf::from(r.path)).collect())
        .unwrap_or_default()
}

async fn scan(d: &Arc<Daemon>) -> Vec<Found> {
    let home = crate::paths::home_dir();
    let repos = repo_paths(d).await;
    tokio::task::spawn_blocking(move || import::scan(&home, &repos))
        .await
        .unwrap_or_default()
}

pub async fn import_candidates(d: &Arc<Daemon>) -> ApiResult<McpImportCandidatesResult> {
    Ok(McpImportCandidatesResult {
        candidates: scan(d).await.into_iter().map(|f| f.candidate).collect(),
    })
}

/// The auth of an imported server from its configured headers.
fn imported_auth(headers: &BTreeMap<String, String>) -> (McpAuth, Option<String>) {
    if headers.is_empty() {
        return (McpAuth::None, None);
    }
    if headers.len() == 1
        && let Some((k, v)) = headers.iter().next()
        && k.eq_ignore_ascii_case("authorization")
        && let Some(t) = v.strip_prefix("Bearer ")
    {
        return (McpAuth::Bearer, Some(t.trim().to_owned()));
    }
    (McpAuth::Headers, None)
}

pub async fn import(d: &Arc<Daemon>, keys: &[String]) -> ApiResult<McpListResult> {
    let found = scan(d).await;
    let mut chosen: Vec<Found> = Vec::new();
    for k in keys {
        let f = found
            .iter()
            .find(|f| &f.candidate.key == k)
            .ok_or_else(|| ApiError::invalid_params(format!("no import candidate {k}")))?;
        let c: &McpImportCandidate = &f.candidate;
        if !c.supported {
            return Err(ApiError::invalid_params(format!(
                "{}: {}",
                c.name,
                c.reason.as_deref().unwrap_or(import::STDIO_REASON)
            )));
        }
        if c.already_loaded {
            return Err(ApiError::invalid_params(format!(
                "{}: Claude Code already loads this server",
                c.name
            )));
        }
        chosen.push(f.clone());
    }
    let existing = list(d).await?.servers;
    let mut names: BTreeSet<String> = existing.iter().map(|s| s.name.to_lowercase()).collect();
    let urls: BTreeSet<String> = existing.iter().map(|s| s.url.clone()).collect();
    let env = d.shell_env().await.clone();
    let lookup = |k: &str| env.get(k).map(str::to_owned);
    // Build and check every server first, so a bad one adds nothing.
    let mut planned: Vec<(McpServerInput, Option<String>)> = Vec::new();
    for f in chosen {
        let c = f.candidate;
        let Some(url) = c.url.clone() else { continue };
        if urls.contains(&url) {
            continue;
        }
        let base = import::sanitize_name(&c.name);
        let mut name = base.clone();
        let mut n = 2;
        while names.contains(&name.to_lowercase()) || name.eq_ignore_ascii_case(RESERVED_NAME) {
            let suffix = format!("-{n}");
            name = format!(
                "{}{suffix}",
                base.chars().take(40 - suffix.len()).collect::<String>()
            );
            n += 1;
        }
        names.insert(name.to_lowercase());
        let (headers, missing) = imported_headers(&f.headers, &lookup);
        let (auth, bearer) = imported_auth(&headers);
        let input = McpServerInput {
            name,
            url,
            transport: Some(match c.transport {
                mx_proto::m3::agent::McpImportTransport::Sse => McpTransport::Sse,
                _ => McpTransport::Http,
            }),
            auth,
            bearer_token: bearer,
            headers: (auth == McpAuth::Headers).then_some(headers),
            // Without its credentials it would only fail in every chat.
            enabled: (!missing.is_empty()).then_some(false),
            ..Default::default()
        };
        check_input(&input)
            .map_err(|e| ApiError::invalid_params(format!("{}: {}", c.name, e.message())))?;
        let note = (!missing.is_empty()).then(|| {
            format!(
                "The {} {} came out empty: a variable it uses isn't set in your shell. \
                 Edit the server to add the credentials, then turn it on.",
                missing.join(", "),
                if missing.len() == 1 {
                    "header"
                } else {
                    "headers"
                }
            )
        });
        planned.push((input, note));
    }
    let mut added = Vec::new();
    for (input, note) in planned {
        let s = add_with_source(d, input, McpSource::Imported).await?;
        let s = match note {
            Some(n) => set_status(d, &s.id, McpServerStatus::NeedsAuth, Some(n), None).await?,
            None => s,
        };
        added.push(s);
    }
    Ok(McpListResult { servers: added })
}

/// An imported server's headers with `${VAR}`s expanded. Headers that use
/// an unset (or empty) variable, or come out empty, are dropped and named in
/// the second value.
fn imported_headers(
    raw: &BTreeMap<String, String>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut headers = BTreeMap::new();
    let mut missing = Vec::new();
    for (k, v) in raw {
        let unset = std::cell::Cell::new(false);
        let tracked = |name: &str| {
            let v = lookup(name);
            if v.as_deref().is_none_or(|v| v.trim().is_empty()) {
                unset.set(true);
            }
            v
        };
        let value = import::expand_vars(v, &tracked);
        let t = value.trim();
        let empty = unset.get()
            || t.is_empty()
            || (k.eq_ignore_ascii_case("authorization") && t.eq_ignore_ascii_case("bearer"));
        if empty {
            missing.push(k.clone());
        } else {
            headers.insert(k.clone(), value);
        }
    }
    (headers, missing)
}

// ---- sessions -----------------------------------------------------------------------

/// The managed servers of a session in `repo_id` (§5.8 `mcpServers`):
/// enabled, in scope, and with usable credentials. Servers that need a
/// sign-in are left out (Settings shows them).
pub async fn session_servers(d: &Arc<Daemon>, repo_id: &str) -> BTreeMap<String, McpServerConfig> {
    let mut out = BTreeMap::new();
    let Ok(all) = list(d).await else { return out };
    for s in all.servers {
        // M4 agent: org servers apply everywhere unless a local server of
        // the same name shadows them.
        let in_scope = matches!(s.scope, McpScope::User | McpScope::Org)
            || s.repo_id.as_deref() == Some(repo_id);
        if !s.enabled || !in_scope || s.shadowed == Some(true) {
            continue;
        }
        match auth_headers(d, &s).await {
            Ok(h) => {
                out.insert(
                    s.name.clone(),
                    McpServerConfig {
                        kind: match s.transport {
                            McpTransport::Http => McpServerType::Http,
                            McpTransport::Sse => McpServerType::Sse,
                        },
                        url: s.url.clone(),
                        headers: (!h.is_empty()).then_some(h),
                    },
                );
            }
            Err(NoAuth::NeedsAuth(m)) => {
                tracing::info!(server = %s.name, "MCP server left out of the session: {m}");
                if s.status != McpServerStatus::NeedsAuth {
                    let _ = set_status(d, &s.id, McpServerStatus::NeedsAuth, Some(m), None).await;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_name("linear"));
        assert!(valid_name("a_b-C9"));
        assert!(!valid_name(""));
        assert!(!valid_name("has space"));
        assert!(!valid_name(&"x".repeat(41)));
        assert!(check_name("Multiplex").is_err());
    }

    #[test]
    fn headers() {
        let mut h = BTreeMap::new();
        h.insert("X-Api-Key".to_owned(), "v".to_owned());
        assert!(check_headers(&h).is_ok());
        h.insert("Bad Name".to_owned(), "v".to_owned());
        assert!(check_headers(&h).is_err());
        let mut h = BTreeMap::new();
        h.insert("X".to_owned(), "a\r\nb".to_owned());
        assert!(check_headers(&h).is_err());
    }

    #[test]
    fn imported_auth_kinds() {
        assert_eq!(imported_auth(&BTreeMap::new()), (McpAuth::None, None));
        let mut h = BTreeMap::new();
        h.insert("Authorization".to_owned(), "Bearer abc".to_owned());
        assert_eq!(imported_auth(&h), (McpAuth::Bearer, Some("abc".into())));
        h.insert("X-Other".to_owned(), "1".to_owned());
        assert_eq!(imported_auth(&h).0, McpAuth::Headers);
    }

    #[test]
    fn imported_headers_drop_unset_variables() {
        let mut raw = BTreeMap::new();
        raw.insert("Authorization".to_owned(), "Bearer ${TOKEN}".to_owned());
        raw.insert("X-Team".to_owned(), "${TEAM}".to_owned());
        let none = |_: &str| None;
        let (h, missing) = imported_headers(&raw, &none);
        assert!(h.is_empty());
        assert_eq!(
            missing,
            vec!["Authorization".to_owned(), "X-Team".to_owned()]
        );
        let set = |k: &str| (k == "TOKEN").then(|| "abc".to_owned());
        let (h, missing) = imported_headers(&raw, &set);
        assert_eq!(h["Authorization"], "Bearer abc");
        assert_eq!(missing, vec!["X-Team".to_owned()]);
    }
}
