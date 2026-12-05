//! Model providers (protocols.md §5.4.6): which credentials agent sessions
//! use, the env they map to, and testing them without spending tokens.
//!
//! The whole configuration (the active kind and each configured input) is
//! one Keychain item, `config`, under `build.multiplex.provider`. It is read
//! once and cached in [`super::State`].

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use mx_proto::local::AgentStatus;
use mx_proto::m3::agent::{
    BedrockAuth, ProviderConfig, ProviderEntry, ProviderInput, ProviderKind, ProviderTestResult,
};
use serde::{Deserialize, Serialize};

use super::secrets::Secrets;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

const CONFIG_KEY: &str = "config";
/// Test override of `https://api.anthropic.com`.
pub const API_URL_ENV: &str = "MULTIPLEX_INTERNAL_ANTHROPIC_API_URL";
/// Test override of `https://bedrock.<region>.amazonaws.com`.
pub const BEDROCK_URL_ENV: &str = "MULTIPLEX_INTERNAL_BEDROCK_URL";
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Env keys that, found in the login environment, mean the user already
/// configured a provider outside Multiplex.
const IMPORTABLE_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

/// Env keys that make Claude Code pick a provider or credential. When the
/// user chose a provider in Multiplex, the session env sets every one of
/// them the chosen provider doesn't use to `""` (the sidecar then removes
/// them), so a key in the login shell can't shadow the choice.
pub const COMPETING_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_FOUNDRY_BASE_URL",
];

/// What the Keychain item holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stored {
    pub active: ProviderKind,
    /// By kind name (`apiKey`, `bedrock`…).
    #[serde(default)]
    pub inputs: BTreeMap<String, ProviderInput>,
    /// The user picked `active` in Multiplex (including "Use Claude login
    /// instead"). Without a choice, sessions keep whatever the login
    /// environment sets.
    #[serde(default)]
    pub chosen: bool,
}

impl Stored {
    pub fn active_input(&self) -> Option<&ProviderInput> {
        self.inputs.get(kind_name(self.active))
    }

    /// Whether the user chose a provider in Multiplex. Configurations saved
    /// before `chosen` existed count as chosen unless they're the default.
    pub fn is_chosen(&self) -> bool {
        self.chosen || self.active != ProviderKind::Subscription
    }
}

pub const ALL_KINDS: [ProviderKind; 7] = [
    ProviderKind::Subscription,
    ProviderKind::OauthToken,
    ProviderKind::ApiKey,
    ProviderKind::Bedrock,
    ProviderKind::Vertex,
    ProviderKind::Foundry,
    ProviderKind::Gateway,
];

pub fn kind_name(k: ProviderKind) -> &'static str {
    match k {
        ProviderKind::Subscription => "subscription",
        ProviderKind::OauthToken => "oauthToken",
        ProviderKind::ApiKey => "apiKey",
        ProviderKind::Bedrock => "bedrock",
        ProviderKind::Vertex => "vertex",
        ProviderKind::Foundry => "foundry",
        ProviderKind::Gateway => "gateway",
    }
}

pub fn label(k: ProviderKind) -> &'static str {
    match k {
        ProviderKind::Subscription => "Claude subscription",
        ProviderKind::OauthToken => "Claude setup token",
        ProviderKind::ApiKey => "Anthropic API key",
        ProviderKind::Bedrock => "Amazon Bedrock",
        ProviderKind::Vertex => "Google Vertex AI",
        ProviderKind::Foundry => "Microsoft Foundry",
        ProviderKind::Gateway => "LLM gateway",
    }
}

pub fn kind_of(input: &ProviderInput) -> ProviderKind {
    match input {
        ProviderInput::Subscription => ProviderKind::Subscription,
        ProviderInput::OauthToken { .. } => ProviderKind::OauthToken,
        ProviderInput::ApiKey { .. } => ProviderKind::ApiKey,
        ProviderInput::Bedrock { .. } => ProviderKind::Bedrock,
        ProviderInput::Vertex { .. } => ProviderKind::Vertex,
        ProviderInput::Foundry { .. } => ProviderKind::Foundry,
        ProviderInput::Gateway { .. } => ProviderKind::Gateway,
    }
}

/// The agent-session env of a provider (protocols.md §5.4.6).
pub fn env_for(input: &ProviderInput) -> BTreeMap<String, String> {
    let mut e = BTreeMap::new();
    let mut put = |k: &str, v: &str| {
        e.insert(k.to_owned(), v.to_owned());
    };
    match input {
        ProviderInput::Subscription => {}
        ProviderInput::OauthToken { token } => put("CLAUDE_CODE_OAUTH_TOKEN", token),
        ProviderInput::ApiKey { api_key } => put("ANTHROPIC_API_KEY", api_key),
        ProviderInput::Bedrock { region, auth } => {
            put("CLAUDE_CODE_USE_BEDROCK", "1");
            put("AWS_REGION", region);
            match auth {
                BedrockAuth::Keys {
                    access_key_id,
                    secret_access_key,
                    session_token,
                } => {
                    put("AWS_ACCESS_KEY_ID", access_key_id);
                    put("AWS_SECRET_ACCESS_KEY", secret_access_key);
                    if let Some(t) = session_token.as_deref().filter(|t| !t.is_empty()) {
                        put("AWS_SESSION_TOKEN", t);
                    }
                }
                BedrockAuth::ApiKey { api_key } => put("AWS_BEARER_TOKEN_BEDROCK", api_key),
                BedrockAuth::Profile { profile } => put("AWS_PROFILE", profile),
            }
        }
        ProviderInput::Vertex {
            project_id,
            region,
            credentials_file,
        } => {
            put("CLAUDE_CODE_USE_VERTEX", "1");
            put("CLOUD_ML_REGION", region);
            put("ANTHROPIC_VERTEX_PROJECT_ID", project_id);
            if let Some(f) = credentials_file.as_deref().filter(|f| !f.is_empty()) {
                put(
                    "GOOGLE_APPLICATION_CREDENTIALS",
                    &crate::paths::expand_home(f).to_string_lossy(),
                );
            }
        }
        ProviderInput::Foundry { resource, api_key } => {
            put("CLAUDE_CODE_USE_FOUNDRY", "1");
            put("ANTHROPIC_FOUNDRY_RESOURCE", resource);
            put("ANTHROPIC_FOUNDRY_API_KEY", api_key);
        }
        ProviderInput::Gateway {
            base_url,
            auth_token,
        } => {
            put("ANTHROPIC_BASE_URL", base_url.trim_end_matches('/'));
            put("ANTHROPIC_AUTH_TOKEN", auth_token);
        }
    }
    e
}

/// The full session overlay of a chosen provider: its own env, plus every
/// other [`COMPETING_ENV`] key set to `""` (= unset).
pub fn override_env(input: &ProviderInput) -> BTreeMap<String, String> {
    let mut e: BTreeMap<String, String> = COMPETING_ENV
        .iter()
        .map(|k| ((*k).to_owned(), String::new()))
        .collect();
    e.extend(env_for(input));
    e
}

/// The last four characters of a secret, for "…abcd" hints.
fn hint(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() < 12 {
        return "…".to_owned();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("…{tail}")
}

/// Non-secret details shown in Settings.
pub fn details(input: &ProviderInput) -> BTreeMap<String, String> {
    let mut d = BTreeMap::new();
    let mut put = |k: &str, v: String| {
        d.insert(k.to_owned(), v);
    };
    match input {
        ProviderInput::Subscription => {}
        ProviderInput::OauthToken { token } => put("hint", hint(token)),
        ProviderInput::ApiKey { api_key } => put("hint", hint(api_key)),
        ProviderInput::Bedrock { region, auth } => {
            put("region", region.clone());
            match auth {
                BedrockAuth::Keys { access_key_id, .. } => {
                    put("auth", "keys".into());
                    put("accessKeyId", access_key_id.clone());
                }
                BedrockAuth::ApiKey { api_key } => {
                    put("auth", "apiKey".into());
                    put("hint", hint(api_key));
                }
                BedrockAuth::Profile { profile } => {
                    put("auth", "profile".into());
                    put("profile", profile.clone());
                }
            }
        }
        ProviderInput::Vertex {
            project_id,
            region,
            credentials_file,
        } => {
            put("projectId", project_id.clone());
            put("region", region.clone());
            if let Some(f) = credentials_file {
                put("credentialsFile", f.clone());
            }
        }
        ProviderInput::Foundry { resource, api_key } => {
            put("resource", resource.clone());
            put("hint", hint(api_key));
        }
        ProviderInput::Gateway {
            base_url,
            auth_token,
        } => {
            put("baseUrl", base_url.clone());
            put("hint", hint(auth_token));
        }
    }
    d
}

/// `agent.providers` from the stored configuration.
pub fn config(stored: &Stored, env_imported: Vec<String>) -> ProviderConfig {
    ProviderConfig {
        active: stored.active,
        providers: ALL_KINDS
            .iter()
            .map(|&k| {
                let input = stored.inputs.get(kind_name(k));
                ProviderEntry {
                    kind: k,
                    configured: k == ProviderKind::Subscription || input.is_some(),
                    label: label(k).to_owned(),
                    details: input.map(details).filter(|d| !d.is_empty()),
                }
            })
            .collect(),
        env_imported: (!env_imported.is_empty()).then_some(env_imported),
    }
}

/// Checks the shape of an input (-32602 on a bad one).
pub fn validate(input: &ProviderInput) -> ApiResult<()> {
    fn need(v: &str, what: &str) -> ApiResult<()> {
        if v.trim().is_empty() {
            return Err(ApiError::invalid_params(format!("{what} is required")));
        }
        if v.chars().any(|c| c.is_control()) {
            return Err(ApiError::invalid_params(format!(
                "{what} contains control characters"
            )));
        }
        Ok(())
    }
    match input {
        ProviderInput::Subscription => Ok(()),
        ProviderInput::OauthToken { token } => need(token, "token"),
        ProviderInput::ApiKey { api_key } => need(api_key, "apiKey"),
        ProviderInput::Bedrock { region, auth } => {
            need(region, "region")?;
            match auth {
                BedrockAuth::Keys {
                    access_key_id,
                    secret_access_key,
                    ..
                } => {
                    need(access_key_id, "accessKeyId")?;
                    need(secret_access_key, "secretAccessKey")
                }
                BedrockAuth::ApiKey { api_key } => need(api_key, "apiKey"),
                BedrockAuth::Profile { profile } => need(profile, "profile"),
            }
        }
        ProviderInput::Vertex {
            project_id, region, ..
        } => {
            need(project_id, "projectId")?;
            need(region, "region")
        }
        ProviderInput::Foundry { resource, api_key } => {
            need(resource, "resource")?;
            need(api_key, "apiKey")
        }
        ProviderInput::Gateway {
            base_url,
            auth_token,
        } => {
            need(auth_token, "authToken")?;
            match url::Url::parse(base_url.trim()) {
                Ok(u) if u.scheme() == "https" || u.scheme() == "http" => Ok(()),
                _ => Err(ApiError::invalid_params("baseUrl must be an http(s) URL")),
            }
        }
    }
}

pub fn load(secrets: &Secrets) -> Stored {
    secrets
        .get(CONFIG_KEY)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(secrets: &Secrets, stored: &Stored) -> ApiResult<()> {
    let raw = serde_json::to_string(stored)?;
    secrets.set(CONFIG_KEY, &raw).map_err(ApiError::internal)
}

/// The cached configuration.
pub fn current(d: &Daemon) -> Stored {
    let st = &d.m3.agent;
    let mut cache = st.providers.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = cache.as_ref() {
        return s.clone();
    }
    let s = load(&st.provider_secrets());
    *cache = Some(s.clone());
    s
}

fn store_config(d: &Daemon, stored: Stored) -> ApiResult<()> {
    save(&d.m3.agent.provider_secrets(), &stored)?;
    *d.m3
        .agent
        .providers
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(stored);
    Ok(())
}

/// The active provider's env (after the layered env, §5.7).
pub fn active_env(d: &Daemon) -> BTreeMap<String, String> {
    session_env(&current(d))
}

/// The session overlay of a stored configuration: nothing until the user
/// chose a provider, then [`override_env`] of it.
pub fn session_env(stored: &Stored) -> BTreeMap<String, String> {
    if !stored.is_chosen() {
        return BTreeMap::new();
    }
    match stored.active_input() {
        Some(input) => override_env(input),
        None if stored.active == ProviderKind::Subscription => {
            override_env(&ProviderInput::Subscription)
        }
        // The active kind lost its input: don't guess, keep the login env.
        None => BTreeMap::new(),
    }
}

/// The provider keys found in the login environment.
pub async fn env_imported(d: &Arc<Daemon>) -> Vec<String> {
    let env = d.shell_env().await;
    IMPORTABLE_ENV
        .iter()
        .filter(|k| env.get(k).is_some_and(|v| !v.trim().is_empty()))
        .map(|k| (*k).to_owned())
        .collect()
}

/// `agent.providers`. `envImported` lists the login-env keys agents use,
/// so it's empty once the user chose a provider here (the choice
/// overrides them).
pub async fn providers(d: &Arc<Daemon>) -> ProviderConfig {
    let stored = current(d);
    let imported = if stored.is_chosen() {
        Vec::new()
    } else {
        env_imported(d).await
    };
    config(&stored, imported)
}

/// Overlays the active provider on the sidecar's `agent.status`: the probe
/// runs with the sidecar's own environment, so it cannot see credentials
/// Multiplex hands to sessions.
pub fn overlay_status(mut status: AgentStatus, stored: &Stored) -> AgentStatus {
    let Some(input) = stored.active_input() else {
        return status;
    };
    let (method, provider) = match input {
        ProviderInput::Subscription => return status,
        ProviderInput::OauthToken { .. } => ("oauthToken", "firstParty"),
        ProviderInput::ApiKey { .. } => ("apiKey", "firstParty"),
        ProviderInput::Bedrock { .. } => ("external", "bedrock"),
        ProviderInput::Vertex { .. } => ("external", "vertex"),
        ProviderInput::Foundry { .. } => ("external", "foundry"),
        ProviderInput::Gateway { .. } => ("external", "gateway"),
    };
    status.auth.logged_in = true;
    status.auth.method = Some(method.to_owned());
    status.auth.provider = Some(provider.to_owned());
    if method != "oauthToken" {
        status.auth.email = None;
        status.auth.organization = None;
        status.auth.subscription_type = None;
    }
    status
}

// ---- testing -----------------------------------------------------------------------

fn http() -> ApiResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(TEST_TIMEOUT)
        .build()
        .map_err(|e| ApiError::internal(e.to_string()))
}

fn api_base() -> String {
    std::env::var(API_URL_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://api.anthropic.com".to_owned())
}

fn bedrock_base(region: &str) -> String {
    std::env::var(BEDROCK_URL_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("https://bedrock.{region}.amazonaws.com"))
}

fn ok(model: Option<String>) -> ProviderTestResult {
    ProviderTestResult {
        ok: true,
        error: None,
        model,
    }
}

fn fail(error: impl Into<String>) -> ProviderTestResult {
    ProviderTestResult {
        ok: false,
        error: Some(error.into()),
        model: None,
    }
}

/// The first model id of an Anthropic-style `GET /v1/models` answer.
fn first_model(v: &serde_json::Value) -> Option<String> {
    v.get("data")?
        .as_array()?
        .first()?
        .get("id")?
        .as_str()
        .map(str::to_owned)
}

/// `GET <base>/v1/models`: lists models, which costs no tokens.
async fn list_models(
    req: reqwest::RequestBuilder,
    rejected: &str,
    lenient: bool,
) -> ProviderTestResult {
    match req.header("anthropic-version", "2023-06-01").send().await {
        Err(e) => fail(format!("Couldn't reach the server: {}", short_err(&e))),
        Ok(r) if r.status().is_success() => {
            let v: serde_json::Value = r.json().await.unwrap_or_default();
            ok(first_model(&v))
        }
        Ok(r) if r.status().as_u16() == 401 || r.status().as_u16() == 403 => fail(rejected),
        Ok(r) if lenient && r.status().as_u16() == 404 => ok(None),
        Ok(r) => fail(format!("The server answered {}", r.status())),
    }
}

fn short_err(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".to_owned()
    } else if e.is_connect() {
        "connection failed".to_owned()
    } else {
        e.to_string()
    }
}

fn aws_profile_exists(home: &Path, profile: &str) -> bool {
    let wanted = [format!("[profile {profile}]"), format!("[{profile}]")];
    ["config", "credentials"].iter().any(|f| {
        std::fs::read_to_string(home.join(".aws").join(f))
            .map(|s| s.lines().any(|l| wanted.iter().any(|w| l.trim() == w)))
            .unwrap_or(false)
    })
}

/// Tests credentials without spending tokens (`agent.testProvider`).
pub async fn test(input: &ProviderInput) -> ApiResult<ProviderTestResult> {
    validate(input)?;
    let client = http()?;
    Ok(match input {
        ProviderInput::Subscription => ok(None),
        ProviderInput::OauthToken { token } => {
            if !token.trim().starts_with("sk-ant-oat") {
                return Ok(fail(
                    "That isn't a Claude setup token (they start with sk-ant-oat).",
                ));
            }
            list_models(
                client
                    .get(format!("{}/v1/models", api_base()))
                    .bearer_auth(token.trim())
                    .header("anthropic-beta", "oauth-2025-04-20"),
                "Claude rejected this token. Create a new one with “claude setup-token”.",
                false,
            )
            .await
        }
        ProviderInput::ApiKey { api_key } => {
            list_models(
                client
                    .get(format!("{}/v1/models", api_base()))
                    .header("x-api-key", api_key.trim()),
                "Anthropic rejected this API key.",
                false,
            )
            .await
        }
        ProviderInput::Gateway {
            base_url,
            auth_token,
        } => {
            list_models(
                client
                    .get(format!(
                        "{}/v1/models",
                        base_url.trim().trim_end_matches('/')
                    ))
                    .bearer_auth(auth_token.trim()),
                "The gateway rejected this token.",
                true,
            )
            .await
        }
        ProviderInput::Bedrock { region, auth } => match auth {
            BedrockAuth::ApiKey { api_key } => {
                let url = format!(
                    "{}/foundation-models?byProvider=anthropic",
                    bedrock_base(region.trim())
                );
                match client.get(url).bearer_auth(api_key.trim()).send().await {
                    Err(e) => fail(format!("Couldn't reach Bedrock: {}", short_err(&e))),
                    Ok(r) if r.status().is_success() => {
                        let v: serde_json::Value = r.json().await.unwrap_or_default();
                        ok(v.get("modelSummaries")
                            .and_then(|m| m.as_array())
                            .and_then(|m| m.first())
                            .and_then(|m| m.get("modelId"))
                            .and_then(|m| m.as_str())
                            .map(str::to_owned))
                    }
                    Ok(r) if matches!(r.status().as_u16(), 401 | 403) => {
                        fail("Bedrock rejected this API key.")
                    }
                    Ok(r) => fail(format!("Bedrock answered {}", r.status())),
                }
            }
            BedrockAuth::Keys { access_key_id, .. } => {
                let id = access_key_id.trim();
                if id.len() < 16 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
                    fail("That doesn't look like an AWS access key ID.")
                } else {
                    ok(None)
                }
            }
            BedrockAuth::Profile { profile } => {
                if aws_profile_exists(&crate::paths::home_dir(), profile.trim()) {
                    ok(None)
                } else {
                    fail(format!(
                        "There's no AWS profile named “{}” in ~/.aws/config or ~/.aws/credentials.",
                        profile.trim()
                    ))
                }
            }
        },
        ProviderInput::Vertex {
            credentials_file, ..
        } => {
            let file = credentials_file
                .as_deref()
                .filter(|f| !f.trim().is_empty())
                .map(|f| crate::paths::expand_home(f.trim()))
                .unwrap_or_else(|| {
                    crate::paths::home_dir()
                        .join(".config/gcloud/application_default_credentials.json")
                });
            match std::fs::read(&file)
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            {
                Some(v) if v.get("type").is_some() => ok(None),
                Some(_) => fail(format!(
                    "{} isn't a Google credentials file.",
                    file.display()
                )),
                None if credentials_file.is_some() => {
                    fail(format!("Couldn't read {}.", file.display()))
                }
                None => fail(
                    "No Google credentials found. Run “gcloud auth application-default login” or choose a credentials file.",
                ),
            }
        }
        ProviderInput::Foundry { resource, .. } => {
            if resource
                .trim()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                ok(None)
            } else {
                fail("The resource name may only contain letters, digits and dashes.")
            }
        }
    })
}

/// `agent.setProvider`: tests (unless it's the subscription), stores it as
/// the active provider, and restarts idle sessions' agents so their next
/// turn uses it.
pub async fn set(d: &Arc<Daemon>, input: ProviderInput) -> ApiResult<AgentStatus> {
    let r = test(&input).await?;
    if !r.ok {
        return Err(ApiError::kinded(
            mx_proto::ErrorReason::AgentUnavailable,
            "providerTest",
            r.error
                .unwrap_or_else(|| "The credentials didn't work.".to_owned()),
        ));
    }
    activate(d, input).await
}

/// Stores `input` as the active provider without testing it.
pub async fn activate(d: &Arc<Daemon>, input: ProviderInput) -> ApiResult<AgentStatus> {
    let mut stored = current(d);
    let kind = kind_of(&input);
    stored.active = kind;
    stored.chosen = true;
    if kind != ProviderKind::Subscription {
        stored.inputs.insert(kind_name(kind).to_owned(), input);
    }
    store_config(d, stored)?;
    super::restart_idle_agents(d).await;
    Ok(crate::m2::agent::status(d, true).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_mapping() {
        let e = env_for(&ProviderInput::ApiKey {
            api_key: "sk-ant-api".into(),
        });
        assert_eq!(
            e.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("sk-ant-api")
        );
        assert_eq!(e.len(), 1);

        let e = env_for(&ProviderInput::OauthToken {
            token: "sk-ant-oat01-x".into(),
        });
        assert_eq!(e["CLAUDE_CODE_OAUTH_TOKEN"], "sk-ant-oat01-x");

        let e = env_for(&ProviderInput::Bedrock {
            region: "us-east-1".into(),
            auth: BedrockAuth::Keys {
                access_key_id: "AKIA".into(),
                secret_access_key: "s".into(),
                session_token: Some("t".into()),
            },
        });
        assert_eq!(e["CLAUDE_CODE_USE_BEDROCK"], "1");
        assert_eq!(e["AWS_REGION"], "us-east-1");
        assert_eq!(e["AWS_ACCESS_KEY_ID"], "AKIA");
        assert_eq!(e["AWS_SECRET_ACCESS_KEY"], "s");
        assert_eq!(e["AWS_SESSION_TOKEN"], "t");

        let e = env_for(&ProviderInput::Bedrock {
            region: "eu-west-1".into(),
            auth: BedrockAuth::ApiKey {
                api_key: "b".into(),
            },
        });
        assert_eq!(e["AWS_BEARER_TOKEN_BEDROCK"], "b");
        assert!(!e.contains_key("AWS_ACCESS_KEY_ID"));

        let e = env_for(&ProviderInput::Bedrock {
            region: "eu-west-1".into(),
            auth: BedrockAuth::Profile {
                profile: "work".into(),
            },
        });
        assert_eq!(e["AWS_PROFILE"], "work");

        let e = env_for(&ProviderInput::Vertex {
            project_id: "p".into(),
            region: "us-east5".into(),
            credentials_file: Some("/k.json".into()),
        });
        assert_eq!(e["CLAUDE_CODE_USE_VERTEX"], "1");
        assert_eq!(e["CLOUD_ML_REGION"], "us-east5");
        assert_eq!(e["ANTHROPIC_VERTEX_PROJECT_ID"], "p");
        assert_eq!(e["GOOGLE_APPLICATION_CREDENTIALS"], "/k.json");

        let e = env_for(&ProviderInput::Foundry {
            resource: "r".into(),
            api_key: "k".into(),
        });
        assert_eq!(e["CLAUDE_CODE_USE_FOUNDRY"], "1");
        assert_eq!(e["ANTHROPIC_FOUNDRY_RESOURCE"], "r");
        assert_eq!(e["ANTHROPIC_FOUNDRY_API_KEY"], "k");

        let e = env_for(&ProviderInput::Gateway {
            base_url: "https://gw.example/".into(),
            auth_token: "tok".into(),
        });
        assert_eq!(e["ANTHROPIC_BASE_URL"], "https://gw.example");
        assert_eq!(e["ANTHROPIC_AUTH_TOKEN"], "tok");

        assert!(env_for(&ProviderInput::Subscription).is_empty());
    }

    #[test]
    fn chosen_provider_overrides_login_env() {
        // The login shell has an API key and a Bedrock switch; the user
        // signed in with Claude (setup token) in Multiplex.
        let mut layered: BTreeMap<String, String> = [
            ("ANTHROPIC_API_KEY", "sk-ant-shell"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("PATH", "/usr/bin"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let mut stored = Stored {
            active: ProviderKind::OauthToken,
            chosen: true,
            ..Default::default()
        };
        stored.inputs.insert(
            "oauthToken".into(),
            ProviderInput::OauthToken {
                token: "sk-ant-oat01-x".into(),
            },
        );
        layered.extend(session_env(&stored));
        assert_eq!(layered["CLAUDE_CODE_OAUTH_TOKEN"], "sk-ant-oat01-x");
        assert_eq!(layered["ANTHROPIC_API_KEY"], "");
        assert_eq!(layered["CLAUDE_CODE_USE_BEDROCK"], "");
        assert_eq!(layered["PATH"], "/usr/bin");

        // "Use Claude login instead": every provider key is cleared.
        let sub = Stored {
            active: ProviderKind::Subscription,
            chosen: true,
            ..Default::default()
        };
        let e = session_env(&sub);
        assert!(
            COMPETING_ENV
                .iter()
                .all(|k| e.get(*k).map(String::as_str) == Some(""))
        );

        // Nothing chosen: the login env stays as it is.
        assert!(session_env(&Stored::default()).is_empty());
        // A pre-`chosen` config with a non-default provider counts as chosen.
        let mut old = Stored {
            active: ProviderKind::ApiKey,
            ..Default::default()
        };
        old.inputs.insert(
            "apiKey".into(),
            ProviderInput::ApiKey {
                api_key: "sk-ant-api".into(),
            },
        );
        let e = session_env(&old);
        assert_eq!(e["ANTHROPIC_API_KEY"], "sk-ant-api");
        assert_eq!(e["CLAUDE_CODE_OAUTH_TOKEN"], "");

        // A gateway keeps its own base URL and token.
        let e = override_env(&ProviderInput::Gateway {
            base_url: "https://gw.example".into(),
            auth_token: "tok".into(),
        });
        assert_eq!(e["ANTHROPIC_BASE_URL"], "https://gw.example");
        assert_eq!(e["ANTHROPIC_API_KEY"], "");
    }

    #[test]
    fn config_hides_secrets() {
        let mut s = Stored {
            active: ProviderKind::ApiKey,
            ..Default::default()
        };
        s.inputs.insert(
            "apiKey".into(),
            ProviderInput::ApiKey {
                api_key: "sk-ant-api03-secretsecret-abcd".into(),
            },
        );
        let c = config(&s, vec!["ANTHROPIC_API_KEY".into()]);
        let raw = serde_json::to_string(&c).unwrap();
        assert!(!raw.contains("secretsecret"), "{raw}");
        assert!(raw.contains("…abcd"), "{raw}");
        let api = c
            .providers
            .iter()
            .find(|p| p.kind == ProviderKind::ApiKey)
            .unwrap();
        assert!(api.configured);
        assert!(
            !c.providers
                .iter()
                .find(|p| p.kind == ProviderKind::Bedrock)
                .unwrap()
                .configured
        );
        assert_eq!(c.env_imported, Some(vec!["ANTHROPIC_API_KEY".into()]));
    }

    #[test]
    fn validation() {
        assert!(
            validate(&ProviderInput::ApiKey {
                api_key: " ".into()
            })
            .is_err()
        );
        assert!(
            validate(&ProviderInput::Gateway {
                base_url: "ftp://x".into(),
                auth_token: "t".into()
            })
            .is_err()
        );
        assert!(
            validate(&ProviderInput::Gateway {
                base_url: "https://x".into(),
                auth_token: "t".into()
            })
            .is_ok()
        );
    }

    #[test]
    fn aws_profiles() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".aws")).unwrap();
        std::fs::write(
            home.path().join(".aws/config"),
            "[default]\nregion=us-east-1\n[profile work]\n",
        )
        .unwrap();
        assert!(aws_profile_exists(home.path(), "work"));
        assert!(aws_profile_exists(home.path(), "default"));
        assert!(!aws_profile_exists(home.path(), "other"));
    }

    #[test]
    fn status_overlay() {
        let status = AgentStatus {
            available: true,
            ..Default::default()
        };
        let mut s = Stored::default();
        assert!(!overlay_status(status.clone(), &s).auth.logged_in);
        s.active = ProviderKind::Bedrock;
        s.inputs.insert(
            "bedrock".into(),
            ProviderInput::Bedrock {
                region: "us-east-1".into(),
                auth: BedrockAuth::Profile {
                    profile: "p".into(),
                },
            },
        );
        let o = overlay_status(status, &s);
        assert!(o.auth.logged_in);
        assert_eq!(o.auth.provider.as_deref(), Some("bedrock"));
    }
}
