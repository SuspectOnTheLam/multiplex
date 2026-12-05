//! Environment variables (`env.get/set/resolve`, feature `env`; protocols
//! §5.4.1) and the layered environment of scripts, PTYs, actions and agent
//! sessions (§5.2 "Ports and env (M3)").
//!
//! - Non-secret values live in `env_vars`; secret values live in the Keychain
//!   (service `build.multiplex.env`, account `<user|repo:<id>>:<KEY>`) and are
//!   never returned, logged or published.
//! - Env files are dotenv: `KEY=VALUE`, `export KEY=…`, single or double
//!   quotes, `#` comments; nothing is expanded or executed.
//! - Layering: login shell → user files → user vars → repo files → repo vars
//!   → minus repo `unset` → `MULTIPLEX_*`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mx_proto::m3::lifecycle::{
    EnvConfig, EnvResolveParams, EnvResolveResult, EnvScope, EnvScopeParams, EnvSetParams,
    EnvSource, ResolvedEnvVar,
};
use mx_proto::{Repo, RepoSettingsPatch, Workspace};
use mx_store::Queries;

use crate::cloud::secrets::{FileSecrets, SECRETS_FILE_ENV, SecretStore};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// Keychain service of env secrets.
pub const KEYCHAIN_SERVICE: &str = "build.multiplex.env";
/// Largest env file read.
const MAX_ENV_FILE_BYTES: u64 = 1024 * 1024;
/// Ports reserved per workspace (`MULTIPLEX_PORT` … `+9`).
pub const PORT_COUNT: u16 = 10;

// ---- keys and secrets ---------------------------------------------------------------

/// Whether `key` is a valid variable name a user may set.
pub fn valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
        && !key.starts_with("MULTIPLEX_")
}

fn check_key(key: &str) -> ApiResult<()> {
    if valid_key(key) {
        Ok(())
    } else if key.starts_with("MULTIPLEX_") {
        Err(ApiError::invalid_params(format!(
            "{key}: variables starting with MULTIPLEX_ are set by Multiplex"
        )))
    } else {
        Err(ApiError::invalid_params(format!(
            "{key:?} is not a valid variable name (letters, digits and _, not starting with a digit)"
        )))
    }
}

/// The Keychain account of a secret.
pub fn secret_account(scope: EnvScope, repo_id: Option<&str>, key: &str) -> String {
    match scope {
        EnvScope::User => format!("user:{key}"),
        EnvScope::Repo => format!("repo:{}:{key}", repo_id.unwrap_or_default()),
    }
}

/// Generic passwords under [`KEYCHAIN_SERVICE`].
struct EnvKeychain;

impl SecretStore for EnvKeychain {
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

/// The test file store, with keys namespaced so they never collide with the
/// cloud's.
struct NamespacedFile(FileSecrets);

impl SecretStore for NamespacedFile {
    fn get(&self, key: &str) -> Option<String> {
        self.0.get(&format!("{KEYCHAIN_SERVICE}/{key}"))
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.0.set(&format!("{KEYCHAIN_SERVICE}/{key}"), value)
    }
    fn delete(&self, key: &str) {
        self.0.delete(&format!("{KEYCHAIN_SERVICE}/{key}"))
    }
}

/// The secret store: the Keychain, or the tests' file
/// (`MULTIPLEX_INTERNAL_SECRETS_FILE`).
pub fn secrets() -> Box<dyn SecretStore> {
    match std::env::var_os(SECRETS_FILE_ENV) {
        Some(p) if !p.is_empty() => Box::new(NamespacedFile(FileSecrets::new(PathBuf::from(p)))),
        _ => Box::new(EnvKeychain),
    }
}

// ---- dotenv -------------------------------------------------------------------------

/// Parses dotenv text. Invalid lines are skipped; later keys win.
pub fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(raw) = lines.next() {
        let line = raw.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(line);
        let Some((k, rest)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let first = key.chars().next();
        if !first.is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
            || !key.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        {
            continue;
        }
        let rest = rest.trim_start();
        let value = if let Some(body) = rest.strip_prefix('"') {
            // Double quotes: escapes, may span lines.
            let mut acc = body.to_owned();
            loop {
                if let Some(end) = closing_double_quote(&acc) {
                    break unescape_double(&acc[..end]);
                }
                match lines.next() {
                    Some(next) => {
                        acc.push('\n');
                        acc.push_str(next);
                    }
                    None => break unescape_double(&acc),
                }
            }
        } else if let Some(body) = rest.strip_prefix('\'') {
            // Single quotes: literal, may span lines.
            let mut acc = body.to_owned();
            loop {
                if let Some(end) = acc.find('\'') {
                    break acc[..end].to_owned();
                }
                match lines.next() {
                    Some(next) => {
                        acc.push('\n');
                        acc.push_str(next);
                    }
                    None => break acc,
                }
            }
        } else {
            // Unquoted: up to an inline ` #` comment, trimmed.
            let v = match rest.find(" #").or_else(|| rest.find("\t#")) {
                Some(i) => &rest[..i],
                None => rest,
            };
            v.trim().to_owned()
        };
        out.retain(|(k, _)| k != key);
        out.push((key.to_owned(), value));
    }
    out
}

fn closing_double_quote(s: &str) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        match c {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => return Some(i),
            _ => escaped = false,
        }
    }
    None
}

fn unescape_double(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Reads an env file (absolute, `~/…`, or relative to `base`). Missing or
/// unreadable files contribute nothing.
pub fn read_env_file(base: Option<&Path>, file: &str) -> Vec<(String, String)> {
    let path = resolve_env_file(base, file);
    let Some(path) = path else {
        return Vec::new();
    };
    match std::fs::metadata(&path) {
        Ok(m) if m.is_file() && m.len() <= MAX_ENV_FILE_BYTES => {}
        _ => return Vec::new(),
    }
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_dotenv(&text),
        Err(e) => {
            tracing::debug!("env file {} not read: {e}", path.display());
            Vec::new()
        }
    }
}

fn resolve_env_file(base: Option<&Path>, file: &str) -> Option<PathBuf> {
    let file = file.trim();
    if file.is_empty() {
        return None;
    }
    let p = crate::paths::expand_home(file);
    if p.is_absolute() {
        Some(p)
    } else {
        base.map(|b| b.join(p))
    }
}

// ---- layering (pure) ------------------------------------------------------------------

/// Everything that goes into a layered environment.
#[derive(Debug, Clone, Default)]
pub struct Layers {
    pub login: BTreeMap<String, String>,
    pub user_files: Vec<(String, String)>,
    pub user_vars: Vec<(String, String, bool)>,
    pub repo_files: Vec<(String, String)>,
    pub repo_vars: Vec<(String, String, bool)>,
    pub repo_unset: Vec<String>,
    /// M4 (project workspaces): the other members' repo files and vars
    /// `(key, value, secret, from a file)`, applied only where the key is
    /// not set yet (protocols §6.4.1).
    pub members: Vec<(String, String, bool, bool)>,
    pub multiplex: BTreeMap<String, String>,
}

/// A resolved variable: value, where it came from, whether it is a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub value: String,
    pub source: EnvSource,
    pub secret: bool,
}

/// Applies the layers in order (later wins).
pub fn apply_layers(l: &Layers) -> BTreeMap<String, Resolved> {
    let mut out: BTreeMap<String, Resolved> = BTreeMap::new();
    let mut put = |k: &str, v: &str, source: EnvSource, secret: bool| {
        out.insert(
            k.to_owned(),
            Resolved {
                value: v.to_owned(),
                source,
                secret,
            },
        );
    };
    for (k, v) in &l.login {
        put(k, v, EnvSource::Login, false);
    }
    for (k, v) in &l.user_files {
        put(k, v, EnvSource::UserFile, false);
    }
    for (k, v, s) in &l.user_vars {
        put(k, v, EnvSource::User, *s);
    }
    for (k, v) in &l.repo_files {
        put(k, v, EnvSource::RepoFile, false);
    }
    for (k, v, s) in &l.repo_vars {
        put(k, v, EnvSource::Repo, *s);
    }
    drop(put);
    for k in &l.repo_unset {
        out.remove(k);
    }
    for (k, v, secret, file) in &l.members {
        if !out.contains_key(k) {
            out.insert(
                k.clone(),
                Resolved {
                    value: v.clone(),
                    source: if *file {
                        EnvSource::RepoFile
                    } else {
                        EnvSource::Repo
                    },
                    secret: *secret,
                },
            );
        }
    }
    for (k, v) in &l.multiplex {
        out.insert(
            k.clone(),
            Resolved {
                value: v.clone(),
                source: EnvSource::Multiplex,
                secret: false,
            },
        );
    }
    out
}

// ---- reading the scopes ------------------------------------------------------------

/// A scope's stored config, with the repo's `envFiles` setting merged into
/// its files (the setting and `env.set {files}` are kept in step).
fn stored(r: &impl Queries, scope: EnvScope, repo: Option<&Repo>) -> mx_store::Result<EnvConfig> {
    let mut cfg = mx_store::m3::env_vars::get(r, scope, repo.map(|r| r.id.as_str()))?;
    if let Some(repo) = repo {
        for f in &repo.settings.env_files {
            if !cfg.files.contains(f) {
                cfg.files.push(f.clone());
            }
        }
    }
    Ok(cfg)
}

/// Variables with their values (secrets read from the store).
fn with_values(
    cfg: &EnvConfig,
    scope: EnvScope,
    repo_id: Option<&str>,
    secrets: &dyn SecretStore,
) -> Vec<(String, String, bool)> {
    cfg.vars
        .iter()
        .filter_map(|v| {
            if v.secret {
                secrets
                    .get(&secret_account(scope, repo_id, &v.key))
                    .map(|val| (v.key.clone(), val, true))
            } else {
                Some((v.key.clone(), v.value.clone().unwrap_or_default(), false))
            }
        })
        .collect()
}

/// The `MULTIPLEX_*` variables of a workspace.
pub fn multiplex_vars(
    ws: &Workspace,
    repo: &Repo,
    session_id: Option<&str>,
    user_id: Option<&str>,
) -> BTreeMap<String, String> {
    let mut m = crate::scriptenv::workspace_vars(ws, &repo.path);
    m.insert("MULTIPLEX_WORKSPACE_ID".to_owned(), ws.id.clone());
    if ws.short_id > 0 {
        m.insert(
            "MULTIPLEX_WORKSPACE_SHORT_ID".to_owned(),
            format!("W-{}", ws.short_id),
        );
    }
    m.insert("MULTIPLEX_PORT_COUNT".to_owned(), PORT_COUNT.to_string());
    if let Some(u) = user_id.filter(|u| !u.is_empty()) {
        m.insert("MULTIPLEX_USER_ID".to_owned(), u.to_owned());
    }
    if let Some(s) = session_id {
        m.insert("MULTIPLEX_SESSION_ID".to_owned(), s.to_owned());
    }
    // M4: project workspaces.
    m.extend(crate::m4::lifecycle::project_ws::project_vars(ws));
    m
}

/// One repository's layer (its env files, relative to `worktree` with the
/// main checkout as fallback, then its vars, minus its `unset` keys) as
/// `(key, value, secret, from a file)`. Used for the non-primary members of
/// a project workspace.
pub async fn repo_layer(
    d: &Daemon,
    repo: &Repo,
    worktree: &Path,
) -> ApiResult<Vec<(String, String, bool, bool)>> {
    let repo2 = repo.clone();
    let cfg = d
        .store
        .read_async(move |r| stored(r, EnvScope::Repo, Some(&repo2)))
        .await?;
    let (repo_id, worktree, main) = (
        repo.id.clone(),
        worktree.to_path_buf(),
        PathBuf::from(&repo.path),
    );
    crate::error::blocking(move || {
        let secrets = secrets();
        let mut out: Vec<(String, String, bool, bool)> = Vec::new();
        for f in &cfg.files {
            let mut vars = read_env_file(Some(&worktree), f);
            if vars.is_empty() {
                vars = read_env_file(Some(&main), f);
            }
            out.extend(vars.into_iter().map(|(k, v)| (k, v, false, true)));
        }
        for (k, v, secret) in with_values(&cfg, EnvScope::Repo, Some(&repo_id), secrets.as_ref()) {
            out.retain(|(x, ..)| *x != k);
            out.push((k, v, secret, false));
        }
        out.retain(|(k, ..)| !cfg.unset.contains(k));
        Ok::<_, ApiError>(out)
    })
    .await
}

/// Builds the layers of a workspace's environment.
pub async fn layers(
    d: &Daemon,
    ws: &Workspace,
    repo: &Repo,
    session_id: Option<&str>,
) -> ApiResult<Layers> {
    let login = d.shell_env().await.child_env();
    let repo2 = repo.clone();
    let (user, repo_cfg, settings) = d
        .store
        .read_async(move |r| {
            Ok((
                stored(r, EnvScope::User, None)?,
                stored(r, EnvScope::Repo, Some(&repo2))?,
                r.get_settings()?,
            ))
        })
        .await?;
    let repo_id = repo.id.clone();
    // In a project workspace the repo's own worktree (the folder is not one).
    let worktree = crate::m4::lifecycle::member_path_of(ws, Some(&repo.id))
        .unwrap_or_else(|_| PathBuf::from(&ws.path));
    let main = PathBuf::from(&repo.path);
    let (user2, repo_cfg2) = (user.clone(), repo_cfg.clone());
    let (user_files, user_vars, repo_files, repo_vars) = crate::error::blocking(move || {
        let secrets = secrets();
        let home = crate::paths::home_dir();
        let user_files: Vec<_> = user2
            .files
            .iter()
            .flat_map(|f| read_env_file(Some(&home), f))
            .collect();
        // Repo files are relative to the worktree, falling back to the main
        // checkout for files that are not copied.
        let repo_files: Vec<_> = repo_cfg2
            .files
            .iter()
            .flat_map(|f| {
                let in_ws = read_env_file(Some(&worktree), f);
                if in_ws.is_empty() {
                    read_env_file(Some(&main), f)
                } else {
                    in_ws
                }
            })
            .collect();
        let user_vars = with_values(&user2, EnvScope::User, None, secrets.as_ref());
        let repo_vars = with_values(&repo_cfg2, EnvScope::Repo, Some(&repo_id), secrets.as_ref());
        Ok::<_, ApiError>((user_files, user_vars, repo_files, repo_vars))
    })
    .await?;
    let user_id = settings.account.as_ref().map(|a| a.user_id.as_str());
    let members = if ws.project_id.is_some() {
        crate::m4::lifecycle::project_ws::other_member_env(d, ws).await?
    } else {
        Vec::new()
    };
    Ok(Layers {
        login,
        user_files,
        user_vars,
        repo_files,
        repo_vars,
        repo_unset: repo_cfg.unset.clone(),
        members,
        multiplex: multiplex_vars(ws, repo, session_id, user_id),
    })
}

/// The flat layered environment (`scriptenv::layered_env`).
pub async fn layered(
    d: &Daemon,
    ws: &Workspace,
    repo: &Repo,
    session_id: Option<&str>,
) -> ApiResult<BTreeMap<String, String>> {
    let l = layers(d, ws, repo, session_id).await?;
    Ok(apply_layers(&l)
        .into_iter()
        .map(|(k, r)| (k, r.value))
        .collect())
}

// ---- methods ---------------------------------------------------------------------------

fn repo_scope_id(scope: EnvScope, repo_id: &Option<String>) -> ApiResult<Option<String>> {
    match scope {
        EnvScope::User => Ok(None),
        EnvScope::Repo => repo_id
            .clone()
            .filter(|r| !r.is_empty())
            .map(Some)
            .ok_or_else(|| ApiError::invalid_params("repoId is required for scope repo")),
    }
}

/// `env.get`.
pub async fn get(d: &Arc<Daemon>, p: EnvScopeParams) -> ApiResult<EnvConfig> {
    let rid = repo_scope_id(p.scope, &p.repo_id)?;
    let scope = p.scope;
    Ok(d.store
        .read_async(move |r| {
            let repo = rid.as_deref().map(|id| r.get_repo(id)).transpose()?;
            stored(r, scope, repo.as_ref())
        })
        .await?)
}

/// `env.set`.
pub async fn set(d: &Arc<Daemon>, p: EnvSetParams) -> ApiResult<EnvConfig> {
    let rid = repo_scope_id(p.scope, &p.repo_id)?;
    let scope = p.scope;
    if let Some(id) = &rid {
        let id = id.clone();
        d.store.read_async(move |r| r.get_repo(&id)).await?;
    }
    let vars = p.vars.unwrap_or_default();
    for v in &vars {
        check_key(v.key.trim())?;
    }
    let unset = p
        .unset
        .map(|u| {
            u.into_iter()
                .map(|k| k.trim().to_owned())
                .filter(|k| !k.is_empty())
                .collect::<Vec<_>>()
        })
        .map(|u| -> ApiResult<Vec<String>> {
            for k in &u {
                check_key(k)?;
            }
            let mut u = u;
            u.sort();
            u.dedup();
            Ok(u)
        })
        .transpose()?;
    let files = p.files.map(|f| {
        f.into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    });

    // Secrets first (outside the transaction): the Keychain is the source of
    // truth for their values.
    let current = {
        let rid = rid.clone();
        d.store
            .read_async(move |r| mx_store::m3::env_vars::get(r, scope, rid.as_deref()))
            .await?
    };
    let secret_ops: Vec<(String, Option<String>, bool)> = vars
        .iter()
        .map(|v| {
            let key = v.key.trim().to_owned();
            let was_secret = current.vars.iter().any(|c| c.key == key && c.secret);
            let secret = v.secret.unwrap_or(was_secret);
            let value = v.value.clone();
            (key, value.flatten(), secret)
        })
        .collect();
    {
        let rid = rid.clone();
        let vars = vars.clone();
        let current = current.clone();
        crate::error::blocking(move || {
            let store = secrets();
            for v in &vars {
                let key = v.key.trim();
                let account = secret_account(scope, rid.as_deref(), key);
                let was_secret = current.vars.iter().any(|c| c.key == key && c.secret);
                let secret = v.secret.unwrap_or(was_secret);
                match (&v.value, secret) {
                    // Deleted: drop any stored secret.
                    (Some(None), _) => store.delete(&account),
                    (Some(Some(val)), true) => {
                        store.set(&account, val).map_err(ApiError::internal)?
                    }
                    // A plain value (or a secret turned plain): no Keychain item.
                    (Some(Some(_)), false) => store.delete(&account),
                    // A plain variable turned secret without a new value:
                    // its stored value moves into the Keychain.
                    (None, true) if !was_secret => {
                        let plain = current
                            .vars
                            .iter()
                            .find(|c| c.key == key)
                            .and_then(|c| c.value.clone());
                        if let Some(val) = plain {
                            store.set(&account, &val).map_err(ApiError::internal)?;
                        }
                    }
                    // Absent value: keep a secret's stored value.
                    (None, true) => {}
                    (None, false) if was_secret => store.delete(&account),
                    (None, false) => {}
                }
            }
            Ok::<_, ApiError>(())
        })
        .await?;
    }
    let cfg = {
        let rid = rid.clone();
        let files2 = files.clone();
        d.store
            .write_async(move |w| {
                for (key, value, secret) in &secret_ops {
                    let deleting = vars
                        .iter()
                        .any(|v| v.key.trim() == key && matches!(v.value, Some(None)));
                    if deleting {
                        mx_store::m3::env_vars::delete_var(w, scope, rid.as_deref(), key)?;
                        continue;
                    }
                    let keep = current.vars.iter().find(|c| &c.key == key);
                    let value = match (value, keep) {
                        (Some(v), _) => Some(v.clone()),
                        (None, Some(c)) => c.value.clone(),
                        (None, None) => Some(String::new()),
                    };
                    mx_store::m3::env_vars::set_var(
                        w,
                        scope,
                        rid.as_deref(),
                        key,
                        value.as_deref(),
                        *secret,
                    )?;
                }
                mx_store::m3::env_vars::set_meta(
                    w,
                    scope,
                    rid.as_deref(),
                    files2.as_deref(),
                    unset.as_deref(),
                )?;
                if let (Some(id), Some(files)) = (rid.as_deref(), files2) {
                    // Keep RepoSettings.envFiles in step.
                    w.update_repo(
                        id,
                        mx_store::RepoUpdate {
                            settings: Some(RepoSettingsPatch {
                                env_files: Some(files),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )?;
                }
                let repo = rid.as_deref().map(|id| w.get_repo(id)).transpose()?;
                stored(&*w, scope, repo.as_ref())
            })
            .await?
    };
    if rid.is_some() {
        d.state_changed();
    }
    Ok(cfg)
}

/// `env.resolve`: every variable a workspace's scripts get, with its source.
/// Secret values are never returned.
pub async fn resolve(d: &Arc<Daemon>, p: EnvResolveParams) -> ApiResult<EnvResolveResult> {
    let wid = p.workspace_id.clone();
    let (ws, repo) = d
        .store
        .read_async(move |r| {
            let ws = r.get_workspace(&wid)?;
            let repo = r.get_repo(&ws.repo_id)?;
            Ok((ws, repo))
        })
        .await?;
    let l = layers(d, &ws, &repo, None).await?;
    Ok(EnvResolveResult {
        vars: apply_layers(&l)
            .into_iter()
            .map(|(key, r)| ResolvedEnvVar {
                key,
                source: r.source,
                secret: r.secret,
                value: (!r.secret).then_some(r.value),
            })
            .collect(),
    })
}

/// Drops a repo's stored env (vars, meta and Keychain secrets).
pub async fn forget_repo(d: &Arc<Daemon>, repo_id: &str) -> ApiResult<()> {
    let rid = repo_id.to_owned();
    let cfg = {
        let rid = rid.clone();
        d.store
            .read_async(move |r| mx_store::m3::env_vars::get(r, EnvScope::Repo, Some(&rid)))
            .await?
    };
    let rid2 = rid.clone();
    crate::error::blocking(move || {
        let store = secrets();
        for v in cfg.vars.iter().filter(|v| v.secret) {
            store.delete(&secret_account(EnvScope::Repo, Some(&rid2), &v.key));
        }
        Ok::<_, ApiError>(())
    })
    .await?;
    d.store
        .write_async(move |w| mx_store::m3::env_vars::delete_repo(w, &rid))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert!(valid_key("API_KEY"));
        assert!(valid_key("_x1"));
        assert!(!valid_key("1ABC"));
        assert!(!valid_key("A-B"));
        assert!(!valid_key(""));
        assert!(!valid_key("MULTIPLEX_PORT"));
    }

    #[test]
    fn dotenv() {
        let text = "# comment\n\
            export A=1\n\
            B = two words # trailing\n\
            C=\"quoted # not a comment\\n next\"\n\
            D='single $(whoami)'\n\
            E=$(rm -rf /)\n\
            bad-key=1\n\
            F=\"multi\n\
            line\"\n\
            A=override\n\
            G=\n";
        let v = parse_dotenv(text);
        let m: BTreeMap<_, _> = v.into_iter().collect();
        assert_eq!(m["A"], "override");
        assert_eq!(m["B"], "two words");
        assert_eq!(m["C"], "quoted # not a comment\n next");
        assert_eq!(m["D"], "single $(whoami)");
        assert_eq!(m["E"], "$(rm -rf /)", "never executed");
        assert_eq!(m["F"], "multi\nline");
        assert_eq!(m["G"], "");
        assert!(!m.contains_key("bad-key"));
    }

    #[test]
    fn layering_order() {
        let l = Layers {
            login: BTreeMap::from([
                ("PATH".into(), "/bin".into()),
                ("SHARED".into(), "login".into()),
                ("GONE".into(), "login".into()),
            ]),
            user_files: vec![("SHARED".into(), "userFile".into())],
            user_vars: vec![
                ("SHARED".into(), "user".into(), false),
                ("TOKEN".into(), "s3cret".into(), true),
            ],
            repo_files: vec![("SHARED".into(), "repoFile".into())],
            repo_vars: vec![("SHARED".into(), "repo".into(), false)],
            repo_unset: vec!["GONE".into()],
            members: vec![
                ("SHARED".into(), "member".into(), false, false),
                ("WEB_ONLY".into(), "web".into(), false, true),
            ],
            multiplex: BTreeMap::from([("MULTIPLEX_PORT".into(), "55000".into())]),
        };
        let r = apply_layers(&l);
        assert_eq!(r["SHARED"].value, "repo");
        assert_eq!(r["SHARED"].source, EnvSource::Repo);
        assert_eq!(r["PATH"].source, EnvSource::Login);
        assert!(r["TOKEN"].secret);
        assert!(!r.contains_key("GONE"));
        assert_eq!(r["MULTIPLEX_PORT"].source, EnvSource::Multiplex);
        // M4: another member only adds keys not set yet.
        assert_eq!(r["WEB_ONLY"].value, "web");
        assert_eq!(r["WEB_ONLY"].source, EnvSource::RepoFile);

        // Without repo vars, the repo file wins over the user var.
        let l2 = Layers {
            repo_vars: vec![],
            ..l.clone()
        };
        assert_eq!(apply_layers(&l2)["SHARED"].source, EnvSource::RepoFile);
    }
}
