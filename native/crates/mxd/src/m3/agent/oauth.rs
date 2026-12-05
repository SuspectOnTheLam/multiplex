//! OAuth 2.1 with PKCE for managed MCP servers (m3-parity §7.6): discovery
//! (`/.well-known/oauth-protected-resource`, then the authorization server's
//! metadata), dynamic client registration when there is no client id, the
//! `multiplex://mcp-oauth/callback` redirect, the code exchange and refresh.
//!
//! Tokens are a JSON blob in the Keychain under `<server id>/oauth`. They
//! never reach the store, logs, prompts or env.

use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Where the authorization server sends the browser back.
pub const REDIRECT_URI: &str = "multiplex://mcp-oauth/callback";
/// A started flow is forgotten after this long.
pub const FLOW_TTL: Duration = Duration::from_secs(15 * 60);
/// Tokens are refreshed this long before they expire.
pub const REFRESH_MARGIN_MS: i64 = 60_000;
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);

/// What discovery found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub scopes: Vec<String>,
    /// The `resource` parameter (RFC 8707): the protected resource's id.
    pub resource: String,
}

/// The stored tokens of a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Unix ms; `None` = no expiry given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    pub token_endpoint: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    pub resource: String,
}

impl Tokens {
    /// Whether the access token expires within the refresh margin.
    pub fn needs_refresh(&self, now_ms: i64) -> bool {
        self.expires_at
            .is_some_and(|at| at - REFRESH_MARGIN_MS <= now_ms)
    }
}

/// A flow waiting for its callback.
#[derive(Debug, Clone)]
pub struct Pending {
    pub server_id: String,
    pub verifier: String,
    pub token_endpoint: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub resource: String,
    pub started: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OauthError {
    /// No client id and the server can't register one.
    ClientIdRequired,
    Failed(String),
}

impl OauthError {
    pub fn message(&self) -> String {
        match self {
            OauthError::ClientIdRequired => "This server doesn't support automatic registration. Add its client ID under Advanced, then connect again.".to_owned(),
            OauthError::Failed(m) => m.clone(),
        }
    }
}

type Result<T> = std::result::Result<T, OauthError>;

fn fail(m: impl Into<String>) -> OauthError {
    OauthError::Failed(m.into())
}

pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .unwrap_or_default()
}

/// A random PKCE verifier (43 characters) and its S256 challenge.
pub fn pkce() -> (String, String) {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    (verifier.clone(), challenge(&verifier))
}

pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A random `state` value.
pub fn random_state() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// `{origin}{prefix}{path}` with a trailing `/` of `path` dropped.
fn well_known(u: &url::Url, prefix: &str, with_path: bool) -> String {
    let origin = u.origin().ascii_serialization();
    let path = u.path().trim_end_matches('/');
    if with_path && !path.is_empty() {
        format!("{origin}{prefix}{path}")
    } else {
        format!("{origin}{prefix}")
    }
}

async fn get_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let r = client
        .get(url)
        .header("accept", "application/json")
        .header("mcp-protocol-version", "2025-06-18")
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.json::<Value>().await.ok().filter(Value::is_object)
}

fn str_field(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn strings(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Finds the authorization and token endpoints of an MCP server.
/// `hint` is the `resource_metadata` URL from a 401, when there was one.
pub async fn discover(
    client: &reqwest::Client,
    mcp_url: &str,
    hint: Option<&str>,
) -> Result<Endpoints> {
    let mcp = url::Url::parse(mcp_url).map_err(|e| fail(format!("Bad server URL: {e}")))?;
    // 1. Protected resource metadata (RFC 9728).
    let mut prm_urls: Vec<String> = hint.map(str::to_owned).into_iter().collect();
    prm_urls.push(well_known(
        &mcp,
        "/.well-known/oauth-protected-resource",
        true,
    ));
    prm_urls.push(well_known(
        &mcp,
        "/.well-known/oauth-protected-resource",
        false,
    ));
    prm_urls.dedup();
    let mut prm = None;
    for u in &prm_urls {
        if let Some(v) = get_json(client, u).await {
            prm = Some(v);
            break;
        }
    }
    let (issuer, resource, mut scopes) = match &prm {
        Some(v) => (
            strings(v, "authorization_servers")
                .into_iter()
                .next()
                .unwrap_or_else(|| mcp.origin().ascii_serialization()),
            str_field(v, "resource").unwrap_or_else(|| mcp_url.to_owned()),
            strings(v, "scopes_supported"),
        ),
        // Servers from before RFC 9728 support: the MCP origin is the
        // authorization server.
        None => (
            mcp.origin().ascii_serialization(),
            mcp_url.to_owned(),
            Vec::new(),
        ),
    };
    // 2. Authorization server metadata (RFC 8414, then OpenID).
    let iss = url::Url::parse(&issuer).map_err(|e| fail(format!("Bad issuer URL: {e}")))?;
    let mut as_urls = vec![
        well_known(&iss, "/.well-known/oauth-authorization-server", true),
        well_known(&iss, "/.well-known/openid-configuration", true),
    ];
    if !iss.path().trim_end_matches('/').is_empty() {
        as_urls.push(format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        ));
    }
    as_urls.dedup();
    let mut meta = None;
    for u in &as_urls {
        if let Some(v) = get_json(client, u).await {
            meta = Some(v);
            break;
        }
    }
    let base = iss.origin().ascii_serialization();
    let endpoints = match meta {
        Some(m) => {
            if scopes.is_empty() {
                scopes = strings(&m, "scopes_supported");
            }
            Endpoints {
                authorization_endpoint: str_field(&m, "authorization_endpoint").ok_or_else(
                    || fail("The server's OAuth metadata has no authorization endpoint."),
                )?,
                token_endpoint: str_field(&m, "token_endpoint")
                    .ok_or_else(|| fail("The server's OAuth metadata has no token endpoint."))?,
                registration_endpoint: str_field(&m, "registration_endpoint"),
                scopes,
                resource,
            }
        }
        None if prm.is_none() => Endpoints {
            authorization_endpoint: format!("{base}/authorize"),
            token_endpoint: format!("{base}/token"),
            registration_endpoint: Some(format!("{base}/register")),
            scopes,
            resource,
        },
        None => return Err(fail("Couldn't find the server's OAuth metadata.")),
    };
    Ok(endpoints)
}

/// Dynamic client registration (RFC 7591): `(client_id, client_secret)`.
pub async fn register(
    client: &reqwest::Client,
    registration_endpoint: &str,
) -> Result<(String, Option<String>)> {
    let body = serde_json::json!({
        "client_name": "Multiplex",
        "redirect_uris": [REDIRECT_URI],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let r = client
        .post(registration_endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| fail(format!("Couldn't register with the server: {e}")))?;
    if !r.status().is_success() {
        return Err(OauthError::ClientIdRequired);
    }
    let v: Value = r
        .json()
        .await
        .map_err(|_| fail("The server's registration answer wasn't JSON."))?;
    let id = str_field(&v, "client_id").ok_or(OauthError::ClientIdRequired)?;
    Ok((id, str_field(&v, "client_secret")))
}

/// The URL that starts the browser sign-in.
pub fn authorize_url(
    e: &Endpoints,
    client_id: &str,
    challenge: &str,
    state: &str,
) -> Result<String> {
    let mut u = url::Url::parse(&e.authorization_endpoint)
        .map_err(|err| fail(format!("Bad authorization endpoint: {err}")))?;
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", REDIRECT_URI)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("resource", &e.resource);
        if !e.scopes.is_empty() {
            q.append_pair("scope", &e.scopes.join(" "));
        }
    }
    Ok(u.to_string())
}

/// `code` and `state` of a callback URL (or the error it carries).
pub fn parse_callback(callback: &str) -> Result<(String, String)> {
    let u = url::Url::parse(callback).map_err(|_| fail("That isn't a callback URL."))?;
    let get = |k: &str| {
        u.query_pairs()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.into_owned())
    };
    let state = get("state").ok_or_else(|| fail("The callback has no state."))?;
    if let Some(err) = get("error") {
        let desc = get("error_description").unwrap_or_default();
        return Err(fail(if desc.is_empty() {
            format!("The server refused the sign-in ({err}).")
        } else {
            format!("The server refused the sign-in: {desc}")
        }));
    }
    let code = get("code").ok_or_else(|| fail("The callback has no code."))?;
    Ok((code, state))
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

async fn token_request(
    client: &reqwest::Client,
    endpoint: &str,
    pairs: &[(&str, &str)],
) -> Result<Value> {
    let r = client
        .post(endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(form(pairs))
        .send()
        .await
        .map_err(|e| fail(format!("Couldn't reach the token endpoint: {e}")))?;
    let status = r.status();
    let v: Value = r.json().await.unwrap_or_default();
    if !status.is_success() {
        let what = str_field(&v, "error_description")
            .or_else(|| str_field(&v, "error"))
            .unwrap_or_else(|| status.to_string());
        return Err(fail(format!("The server didn't issue a token: {what}")));
    }
    Ok(v)
}

fn tokens_from(v: &Value, now_ms: i64, base: &Pending) -> Result<Tokens> {
    Ok(Tokens {
        access_token: str_field(v, "access_token")
            .ok_or_else(|| fail("The token answer has no access token."))?,
        refresh_token: str_field(v, "refresh_token"),
        expires_at: v
            .get("expires_in")
            .and_then(Value::as_i64)
            .map(|s| now_ms + s * 1000),
        token_endpoint: base.token_endpoint.clone(),
        client_id: base.client_id.clone(),
        client_secret: base.client_secret.clone(),
        resource: base.resource.clone(),
    })
}

/// Exchanges the authorization code.
pub async fn exchange(
    client: &reqwest::Client,
    p: &Pending,
    code: &str,
    now_ms: i64,
) -> Result<Tokens> {
    let mut pairs = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", REDIRECT_URI),
        ("client_id", p.client_id.as_str()),
        ("code_verifier", p.verifier.as_str()),
        ("resource", p.resource.as_str()),
    ];
    if let Some(s) = &p.client_secret {
        pairs.push(("client_secret", s));
    }
    let v = token_request(client, &p.token_endpoint, &pairs).await?;
    tokens_from(&v, now_ms, p)
}

/// Refreshes tokens; the refresh token is kept when the server sends none.
pub async fn refresh(client: &reqwest::Client, t: &Tokens, now_ms: i64) -> Result<Tokens> {
    let rt = t
        .refresh_token
        .as_deref()
        .ok_or_else(|| fail("The sign-in expired and can't be refreshed."))?;
    let mut pairs = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", rt),
        ("client_id", t.client_id.as_str()),
        ("resource", t.resource.as_str()),
    ];
    if let Some(s) = &t.client_secret {
        pairs.push(("client_secret", s));
    }
    let v = token_request(client, &t.token_endpoint, &pairs).await?;
    let base = Pending {
        server_id: String::new(),
        verifier: String::new(),
        token_endpoint: t.token_endpoint.clone(),
        client_id: t.client_id.clone(),
        client_secret: t.client_secret.clone(),
        resource: t.resource.clone(),
        started: Instant::now(),
    };
    let mut next = tokens_from(&v, now_ms, &base)?;
    if next.refresh_token.is_none() {
        next.refresh_token = t.refresh_token.clone();
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_example() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (v, c) = pkce();
        assert_eq!(v.len(), 43);
        assert_eq!(c, challenge(&v));
    }

    #[test]
    fn callback_parsing() {
        let (code, state) =
            parse_callback("multiplex://mcp-oauth/callback?code=abc&state=xyz").unwrap();
        assert_eq!((code.as_str(), state.as_str()), ("abc", "xyz"));
        let e = parse_callback(
            "multiplex://mcp-oauth/callback?error=access_denied&error_description=No+thanks&state=s",
        )
        .unwrap_err();
        assert!(e.message().contains("No thanks"), "{e:?}");
        assert!(parse_callback("multiplex://mcp-oauth/callback?code=a").is_err());
    }

    #[test]
    fn authorize_url_has_pkce_and_resource() {
        let e = Endpoints {
            authorization_endpoint: "https://as.example/authorize?x=1".into(),
            token_endpoint: "https://as.example/token".into(),
            registration_endpoint: None,
            scopes: vec!["read".into(), "write".into()],
            resource: "https://mcp.example/mcp".into(),
        };
        let u = authorize_url(&e, "cid", "chal", "st").unwrap();
        let parsed = url::Url::parse(&u).unwrap();
        let q: std::collections::BTreeMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q["x"], "1");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["code_challenge"], "chal");
        assert_eq!(q["redirect_uri"], REDIRECT_URI);
        assert_eq!(q["resource"], "https://mcp.example/mcp");
        assert_eq!(q["scope"], "read write");
        assert_eq!(q["state"], "st");
    }

    #[test]
    fn refresh_margin() {
        let t = Tokens {
            access_token: "a".into(),
            refresh_token: None,
            expires_at: Some(100_000),
            token_endpoint: String::new(),
            client_id: String::new(),
            client_secret: None,
            resource: String::new(),
        };
        assert!(!t.needs_refresh(39_999));
        assert!(t.needs_refresh(40_000));
    }
}
