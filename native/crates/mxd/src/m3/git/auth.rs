//! GitHub authentication (protocols.md §5.4.4 `github.authStatus`,
//! `github.setToken`; feature `githubAuth`).
//!
//! With `Settings.githubAuth = "token"`, every gh call gets `GH_TOKEN` and
//! every HTTPS git call to github.com gets a credential helper that answers
//! with the token (through git's `GIT_CONFIG_*` environment, so no command
//! line changes). The token lives in the Keychain (service
//! `build.multiplex.github`), or in the test secrets file.

use std::sync::{Arc, Mutex};

use mx_proto::m3::git::{
    GhCliAuth, GithubAuthMode, GithubAuthStatus, GithubSetTokenParams, GithubTokenAuth,
};
use mx_proto::{SettingsPatch, SettingsPatchM3};

use crate::cloud::secrets::{FileSecrets, SECRETS_FILE_ENV, SecretStore};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult, blocking};

/// Keychain service of the GitHub token.
pub const KEYCHAIN_SERVICE: &str = "build.multiplex.github";
const ACCOUNT: &str = "token";
/// Its key in the test secrets file.
const FILE_KEY: &str = "github.token";
/// The variable the credential helper reads the token from.
pub const TOKEN_VAR: &str = "MULTIPLEX_GITHUB_TOKEN";

/// Where the token is stored.
fn store() -> (Box<dyn SecretStore>, &'static str) {
    match std::env::var_os(SECRETS_FILE_ENV) {
        Some(p) if !p.is_empty() => (
            Box::new(FileSecrets::new(std::path::PathBuf::from(p))),
            FILE_KEY,
        ),
        _ => (Box::new(GithubKeychain), ACCOUNT),
    }
}

struct GithubKeychain;

impl SecretStore for GithubKeychain {
    fn get(&self, key: &str) -> Option<String> {
        security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, key)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    }

    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        security_framework::passwords::set_generic_password(KEYCHAIN_SERVICE, key, value.as_bytes())
            .map_err(|e| format!("Keychain write failed: {e}"))
    }

    fn delete(&self, key: &str) {
        let _ = security_framework::passwords::delete_generic_password(KEYCHAIN_SERVICE, key);
    }
}

/// The token cache (`None` = not read yet).
#[derive(Default)]
pub struct TokenCache(Mutex<Option<Option<String>>>);

impl TokenCache {
    fn get(&self) -> Option<String> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            let (s, key) = store();
            *g = Some(s.get(key).filter(|t| !t.is_empty()));
        }
        g.clone().flatten()
    }

    fn set(&self, token: Option<String>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(token);
    }
}

/// The stored token, if any.
pub fn stored_token(d: &Daemon) -> Option<String> {
    d.m3.git.token.get()
}

/// The token the daemon should use now: set and `githubAuth = "token"`.
pub async fn active_token(d: &Daemon) -> Option<String> {
    let mode = d.settings().await.ok()?.m3.github_auth;
    if mode != GithubAuthMode::Token {
        return None;
    }
    stored_token(d)
}

/// Extra environment for gh and network git when token auth is on: empty
/// otherwise (called from `m2::gh_config` and `m2::net_env`).
pub async fn token_env(d: &Daemon) -> Vec<(String, String)> {
    match active_token(d).await {
        Some(t) => env_for_token(&t),
        None => Vec::new(),
    }
}

/// `GH_TOKEN` plus a github.com-scoped git credential helper reading
/// [`TOKEN_VAR`].
pub fn env_for_token(token: &str) -> Vec<(String, String)> {
    let key = "credential.https://github.com.helper";
    vec![
        ("GH_TOKEN".into(), token.to_owned()),
        (TOKEN_VAR.into(), token.to_owned()),
        ("GIT_CONFIG_COUNT".into(), "2".into()),
        // An empty helper first clears inherited helpers for github.com.
        ("GIT_CONFIG_KEY_0".into(), key.into()),
        ("GIT_CONFIG_VALUE_0".into(), String::new()),
        ("GIT_CONFIG_KEY_1".into(), key.into()),
        (
            "GIT_CONFIG_VALUE_1".into(),
            format!(
                "!f() {{ test \"$1\" = get || exit 0; echo username=x-access-token; echo \"password=${TOKEN_VAR}\"; }}; f"
            ),
        ),
    ]
}

/// Adds `url.https://github.com/.insteadOf` rewrites of GitHub's SSH URLs
/// to a token environment (from [`env_for_token`]), so one command talks
/// HTTPS to the same remote (`origin` and its tracking refs stay as they
/// are).
pub fn with_https_rewrite(env: &mut Vec<(String, String)>) {
    let n: usize = env
        .iter()
        .find(|(k, _)| k == "GIT_CONFIG_COUNT")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    env.retain(|(k, _)| k != "GIT_CONFIG_COUNT");
    let key = "url.https://github.com/.insteadOf";
    for (i, from) in ["git@github.com:", "ssh://git@github.com/"]
        .iter()
        .enumerate()
    {
        env.push((format!("GIT_CONFIG_KEY_{}", n + i), key.into()));
        env.push((format!("GIT_CONFIG_VALUE_{}", n + i), (*from).into()));
    }
    env.push(("GIT_CONFIG_COUNT".into(), (n + 2).to_string()));
}

/// `git@github.com:o/r.git` / `ssh://git@github.com/o/r` → the HTTPS URL;
/// `None` for anything else.
pub fn ssh_to_https(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("git@github.com:")
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))
        .or_else(|| url.strip_prefix("ssh://git@github.com:22/"))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    (!rest.is_empty()).then(|| format!("https://github.com/{rest}.git"))
}

fn gh_cli_status(user: Result<mx_git::gh::GhUser, mx_git::Error>) -> GhCliAuth {
    match user {
        Ok(u) => GhCliAuth {
            installed: true,
            logged_in: true,
            user: Some(u.login),
            scopes: Some(u.scopes),
        },
        Err(mx_git::Error::GhMissing) => GhCliAuth::default(),
        Err(_) => GhCliAuth {
            installed: true,
            logged_in: false,
            user: None,
            scopes: None,
        },
    }
}

/// The gh config without any token (to report gh's own sign-in).
async fn plain_gh(d: &Daemon) -> mx_git::GhConfig {
    let mut gh = crate::m2::gh_config(d).await;
    gh.env
        .retain(|(k, _)| k != "GH_TOKEN" && k != "GITHUB_TOKEN" && !k.starts_with("GIT_CONFIG"));
    gh.timeout = std::time::Duration::from_secs(20);
    gh
}

/// `github.authStatus`.
pub async fn status(d: &Arc<Daemon>) -> ApiResult<GithubAuthStatus> {
    let mode = d.settings().await?.m3.github_auth;
    let gh = plain_gh(d).await;
    let home = std::env::temp_dir();
    let (h, g) = (home.clone(), gh.clone());
    let cli =
        gh_cli_status(blocking(move || Ok::<_, ApiError>(mx_git::gh::gh_user(&h, &g))).await?);
    let token = match stored_token(d) {
        None => GithubTokenAuth::default(),
        Some(t) => {
            let mut g = gh.clone();
            g.env.push(("GH_TOKEN".into(), t));
            match blocking(move || Ok::<_, ApiError>(mx_git::gh::gh_user(&home, &g))).await? {
                Ok(u) => GithubTokenAuth {
                    set: true,
                    user: Some(u.login),
                    scopes: Some(u.scopes),
                },
                Err(_) => GithubTokenAuth {
                    set: true,
                    user: None,
                    scopes: None,
                },
            }
        }
    };
    Ok(GithubAuthStatus {
        mode,
        gh: cli,
        token: Some(token),
    })
}

/// `github.setToken`: validates a token with `gh api user` and stores it
/// (switching `githubAuth` to `"token"`), or removes it (`null`, back to
/// `"gh"`).
pub async fn set_token(d: &Arc<Daemon>, p: GithubSetTokenParams) -> ApiResult<GithubAuthStatus> {
    let token = p
        .token
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty());
    let mode = match &token {
        Some(t) => {
            if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(ApiError::invalid_params("the token has spaces in it"));
            }
            let mut gh = plain_gh(d).await;
            gh.env.push(("GH_TOKEN".into(), t.clone()));
            let home = std::env::temp_dir();
            blocking(move || mx_git::gh::gh_user(&home, &gh)).await?;
            let (s, key) = store();
            s.set(key, t).map_err(ApiError::internal)?;
            GithubAuthMode::Token
        }
        None => {
            let (s, key) = store();
            s.delete(key);
            GithubAuthMode::Gh
        }
    };
    d.m3.git.token.set(token);
    let patch = SettingsPatch {
        m3: SettingsPatchM3 {
            github_auth: Some(mode),
            ..Default::default()
        },
        ..Default::default()
    };
    d.store
        .write_async(move |w| w.update_settings(&patch))
        .await?;
    d.state_changed();
    // gh may work now: let the PR poller try again.
    d.m2.gh_unusable
        .store(false, std::sync::atomic::Ordering::SeqCst);
    status(d).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_urls() {
        assert_eq!(
            ssh_to_https("git@github.com:o/r.git").as_deref(),
            Some("https://github.com/o/r.git")
        );
        assert_eq!(
            ssh_to_https("ssh://git@github.com/o/r").as_deref(),
            Some("https://github.com/o/r.git")
        );
        assert_eq!(ssh_to_https("https://github.com/o/r.git"), None);
        assert_eq!(ssh_to_https("git@gitlab.com:o/r.git"), None);
    }

    #[test]
    fn https_rewrite() {
        let mut env = env_for_token("t");
        with_https_rewrite(&mut env);
        let get = |k: &str| env.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        assert_eq!(get("GIT_CONFIG_COUNT").as_deref(), Some("4"));
        assert_eq!(
            get("GIT_CONFIG_VALUE_2").as_deref(),
            Some("git@github.com:")
        );
        assert_eq!(
            get("GIT_CONFIG_KEY_3").as_deref(),
            Some("url.https://github.com/.insteadOf")
        );
    }

    #[test]
    fn token_environment() {
        let env = env_for_token("tok");
        let get = |k: &str| env.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        assert_eq!(get("GH_TOKEN").as_deref(), Some("tok"));
        assert_eq!(get("GIT_CONFIG_COUNT").as_deref(), Some("2"));
        assert!(get("GIT_CONFIG_VALUE_1").unwrap().contains(TOKEN_VAR));
        // The token itself never appears in the helper command.
        assert!(!get("GIT_CONFIG_VALUE_1").unwrap().contains("tok\""));
    }
}
