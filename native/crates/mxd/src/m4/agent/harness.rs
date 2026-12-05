//! Agent harnesses (protocols.md §6.4.5): which harnesses exist, where the
//! Codex CLI is, its version and models, and the sidecar `harness` of a
//! chat. Codex is experimental (`codexAgent`).
//!
//! The Codex executable: `Settings.codexExecutablePath` when set (no
//! fallback when it can't run), else `codex` on the login shell's `PATH`,
//! else a few usual install folders.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use mx_proto::entities::experimental;
use mx_proto::m4::agent::{CodexPersonality, Harness, HarnessModel};
use mx_proto::m4::shared::CodexSandbox;
use mx_proto::m4::{AgentKind, HarnessSpec};
use mx_proto::{ErrorReason, PermissionMode, Settings};
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// The internal settings key of the personality of new Codex chats (a
/// JSON string: `"none" | "friendly" | "pragmatic"`; absent: Codex's own
/// default). Written by `agent.setCodexPersonality` and by `/personality`
/// in a Codex chat (the sidecar's `SetCodexPersonality` tool call).
pub const CODEX_PERSONALITY_KEY: &str = "cache.agent.codexPersonality";

/// `data.kind` of a chat whose harness can't run.
pub const HARNESS_UNAVAILABLE: &str = "harnessUnavailable";
/// `data.kind` of a rewind, edit or fork-at-turn in a chat whose harness
/// can't drop later turns from its conversation (Codex).
pub const HARNESS_CANT_ROLLBACK: &str = "harnessCantRollback";
/// Models offered for Codex when neither its config nor its model cache
/// names any (ids Codex accepts with a ChatGPT sign-in or an API key).
const BUILTIN_CODEX_MODELS: &[(&str, &str)] = &[("gpt-5-codex", "gpt-5-codex"), ("gpt-5", "gpt-5")];
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// Folders tried after `PATH` (GUI apps often start with a short `PATH`).
const FALLBACK_DIRS: &[&str] = &[
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "~/.local/bin",
    "~/.npm-global/bin",
    "~/.bun/bin",
    "~/.volta/bin",
];

/// A `--version` answer and the executable's modification time.
type VersionEntry = (Option<SystemTime>, Result<String, String>);

/// The harness state the daemon keeps between calls.
#[derive(Default)]
pub struct HarnessCache {
    /// The login shell's `PATH` and `CODEX_HOME` once captured.
    pub(crate) shell_path: Mutex<Option<(String, Option<String>)>>,
    /// `--version` answers by executable (and its modification time).
    versions: Mutex<HashMap<PathBuf, VersionEntry>>,
}

impl HarnessCache {
    fn path_var(&self) -> (String, Option<String>) {
        self.shell_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| {
                (
                    std::env::var("PATH").unwrap_or_default(),
                    std::env::var("CODEX_HOME").ok(),
                )
            })
    }
}

/// The sandbox the sidecar uses for a permission mode (protocols §6.4.5):
/// plan is always read-only; every other mode uses `Settings.codexSandbox`.
/// Codex never asks for approvals.
pub fn sandbox_for(mode: PermissionMode, setting: CodexSandbox) -> &'static str {
    if mode == PermissionMode::Plan {
        return "read-only";
    }
    sandbox_flag(setting)
}

/// Codex's `--sandbox` value of the setting.
pub fn sandbox_flag(s: CodexSandbox) -> &'static str {
    match s {
        CodexSandbox::ReadOnly => "read-only",
        CodexSandbox::WorkspaceWrite => "workspace-write",
        CodexSandbox::FullAccess => "danger-full-access",
    }
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Where Codex was looked for, and what was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    Found(PathBuf),
    /// The path set in Settings can't be run.
    BadSetting(String),
    NotFound,
}

/// Finds the Codex executable (no process is started).
pub fn locate(setting: Option<&str>, path_var: &str) -> Located {
    if let Some(s) = setting.map(str::trim).filter(|s| !s.is_empty()) {
        let p = crate::paths::expand_home(s);
        return if is_executable(&p) {
            Located::Found(p)
        } else {
            Located::BadSetting(p.to_string_lossy().into_owned())
        };
    }
    let dirs = path_var
        .split(':')
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .chain(FALLBACK_DIRS.iter().map(|d| crate::paths::expand_home(d)));
    for dir in dirs {
        let p = dir.join("codex");
        if is_executable(&p) {
            return Located::Found(p);
        }
    }
    Located::NotFound
}

fn locate_for(d: &Daemon, settings: &Settings) -> Located {
    let (path, _) = d.m4.agent.harness.path_var();
    locate(settings.m4.codex_executable_path.as_deref(), &path)
}

/// Why Codex can't run, in the user's words.
fn unavailable_reason(l: &Located, flag_on: bool) -> Option<String> {
    let found = match l {
        Located::Found(_) => None,
        Located::BadSetting(p) => Some(format!(
            "The Codex executable set in Settings › Agents can't be run ({p})."
        )),
        Located::NotFound => Some(
            "Codex isn't installed, or isn't on your shell's PATH. Install the Codex CLI or set its path in Settings › Agents.".to_owned(),
        ),
    };
    found.or_else(|| {
        (!flag_on)
            .then(|| "Codex is experimental. Turn it on in Settings › Experimental.".to_owned())
    })
}

fn unavailable(message: String) -> ApiError {
    ApiError::kinded(ErrorReason::InvalidState, HARNESS_UNAVAILABLE, message)
}

/// The cached `--version` failure of an executable that hasn't changed
/// since (so `harness_for` agrees with `agent.harnesses`).
fn cached_version_failure(d: &Daemon, exe: &Path) -> Option<String> {
    let mtime = std::fs::metadata(exe).and_then(|m| m.modified()).ok();
    let map =
        d.m4.agent
            .harness
            .versions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    match map.get(exe) {
        Some((t, Err(e))) if *t == mtime => Some(e.clone()),
        _ => None,
    }
}

/// Whether a harness can rewind its conversation to an earlier turn
/// (`resumeSessionAt`). Codex can only continue or fork a whole thread.
pub fn supports_rollback(agent: &AgentKind) -> bool {
    agent.is_claude()
}

/// Refuses a rewind, an edit of an earlier message or a fork at a turn in
/// a chat whose harness would silently keep the later turns.
pub fn check_rollback(agent: &AgentKind) -> ApiResult<()> {
    if supports_rollback(agent) {
        return Ok(());
    }
    Err(ApiError::kinded(
        ErrorReason::InvalidState,
        HARNESS_CANT_ROLLBACK,
        "Codex chats can't go back to an earlier message: Codex would keep the later turns in its memory. Start a new chat, or fork it to a new workspace with a summary.",
    ))
}

/// The model a chat's harness runs with (`None` = the harness's default).
/// Claude: the chat's model, else `Settings.defaultModel`. Codex: the
/// chat's model only when it is one of Codex's models; never a Claude
/// default (a Claude id would fail every Codex turn).
pub fn model_for(
    d: &Daemon,
    agent: &AgentKind,
    model: Option<String>,
    settings: &Settings,
) -> Option<String> {
    let model = model.filter(|m| !m.trim().is_empty());
    match agent {
        AgentKind::Claude => model
            .or_else(|| Some(settings.default_model.clone()))
            .filter(|m| m != mx_store::settings::DEFAULT_MODEL && !m.is_empty()),
        _ => codex_model(model, &codex_models(&current_codex_home(d))),
    }
}

/// A Codex chat's model when it is one Codex offers (`default` = none).
pub fn codex_model(model: Option<String>, offered: &[HarnessModel]) -> Option<String> {
    let m = model?;
    (m != "default" && offered.iter().any(|o| o.id == m)).then_some(m)
}

/// The sidecar harness of a chat (m4-plan §4.5): `None` for Claude.
pub fn harness_for(d: &Daemon, agent: &AgentKind) -> ApiResult<Option<HarnessSpec>> {
    match agent {
        AgentKind::Claude => Ok(None),
        AgentKind::Codex => {
            let settings = d.store.read(|r| r.get_settings())?;
            let flag = settings.m3.experiment(experimental::CODEX_AGENT);
            let located = locate_for(d, &settings);
            if let Some(why) = unavailable_reason(&located, flag) {
                return Err(unavailable(why));
            }
            let Located::Found(path) = located else {
                unreachable!("unavailable_reason covers every other case")
            };
            if let Some(e) = cached_version_failure(d, &path) {
                return Err(unavailable(e));
            }
            let personality = d.store.read(|r| r.get_internal(CODEX_PERSONALITY_KEY))?;
            Ok(Some(HarnessSpec {
                path: path.to_string_lossy().into_owned(),
                args: codex_args(
                    settings.m4.codex_sandbox,
                    personality.as_deref().and_then(parse_personality),
                ),
            }))
        }
        AgentKind::Other(name) => Err(unavailable(format!(
            "This version of Multiplex can't run the {name} agent."
        ))),
    }
}

/// The sidecar `harness.args` of a Codex chat: the sandbox for non-plan
/// modes, then the personality of new chats when one is chosen.
pub fn codex_args(sandbox: CodexSandbox, personality: Option<CodexPersonality>) -> Vec<String> {
    let mut args = vec!["--sandbox".to_owned(), sandbox_flag(sandbox).to_owned()];
    if let Some(p) = personality {
        args.push("--personality".to_owned());
        args.push(p.as_str().to_owned());
    }
    args
}

/// The stored personality (a JSON string); anything unreadable is none.
fn parse_personality(raw: &str) -> Option<CodexPersonality> {
    serde_json::from_str::<String>(raw)
        .ok()
        .and_then(|s| CodexPersonality::parse(&s))
}

/// The personality of new Codex chats.
pub fn personality(d: &Daemon) -> Option<CodexPersonality> {
    d.store
        .read(|r| r.get_internal(CODEX_PERSONALITY_KEY))
        .ok()
        .flatten()
        .as_deref()
        .and_then(parse_personality)
}

/// `agent.setCodexPersonality` (and `/personality` in a Codex chat):
/// the personality of new Codex chats; `None` goes back to Codex's own.
pub async fn set_personality(d: &Daemon, p: Option<CodexPersonality>) -> ApiResult<()> {
    d.store
        .write_async(move |w| match p {
            Some(p) => w.put_internal(
                CODEX_PERSONALITY_KEY,
                &serde_json::Value::from(p.as_str()).to_string(),
            ),
            None => w.delete_internal(CODEX_PERSONALITY_KEY),
        })
        .await?;
    Ok(())
}

/// The harness of a new chat (`session.create` / `workspace.create
/// {agent}`): Claude when unset; Codex only when it can run now.
pub fn check_new(d: &Daemon, agent: Option<&AgentKind>) -> ApiResult<AgentKind> {
    let agent = agent.cloned().unwrap_or_default();
    harness_for(d, &agent)?;
    Ok(agent)
}

/// `codex --version` → `0.164.0` (cached per executable and mtime).
async fn version(d: &Daemon, exe: &Path) -> Result<String, String> {
    let mtime = std::fs::metadata(exe).and_then(|m| m.modified()).ok();
    if let Some((t, v)) =
        d.m4.agent
            .harness
            .versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(exe)
        && *t == mtime
    {
        return v.clone();
    }
    let mut cmd = tokio::process::Command::new(exe);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let r = match tokio::time::timeout(VERSION_TIMEOUT, cmd.output()).await {
        Err(_) => Err("`codex --version` didn't answer.".to_owned()),
        Ok(Err(e)) => Err(format!("Codex couldn't start: {e}")),
        Ok(Ok(out)) if !out.status.success() => Err(format!(
            "`codex --version` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Ok(Ok(out)) => Ok(parse_version(&String::from_utf8_lossy(&out.stdout))),
    };
    d.m4.agent
        .harness
        .versions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(exe.to_owned(), (mtime, r.clone()));
    r
}

/// `codex-cli 0.164.0` → `0.164.0` (else the first line as is).
pub fn parse_version(out: &str) -> String {
    let line = out.lines().next().unwrap_or("").trim();
    line.rsplit(' ')
        .next()
        .filter(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or(line)
        .to_owned()
}

/// Codex's home folder (`$CODEX_HOME`, else `~/.codex`).
pub fn codex_home(codex_home_var: Option<&str>, home: &Path) -> PathBuf {
    codex_home_var
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::paths::expand_home)
        .unwrap_or_else(|| home.join(".codex"))
}

/// The models offered for Codex chats: Codex's default, the model set in
/// its config, and the listed models of its model cache (a short built-in
/// list when neither names any).
pub fn codex_models(codex_home: &Path) -> Vec<HarnessModel> {
    let configured = std::fs::read_to_string(codex_home.join("config.toml"))
        .ok()
        .and_then(|raw| top_level_string(&raw, "model"));
    let mut out = vec![HarnessModel {
        id: "default".to_owned(),
        label: match &configured {
            Some(m) => format!("Default ({m})"),
            None => "Default".to_owned(),
        },
    }];
    let mut push = |id: String, label: String| {
        if !out.iter().any(|m| m.id == id) {
            out.push(HarnessModel { id, label });
        }
    };
    if let Some(m) = &configured {
        push(m.clone(), m.clone());
    }
    let cache = std::fs::read_to_string(codex_home.join("models_cache.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let listed = cache
        .as_ref()
        .and_then(|c| c.get("models"))
        .and_then(|m| m.as_array());
    if listed.is_none() && configured.is_none() {
        for (id, label) in BUILTIN_CODEX_MODELS {
            push((*id).to_owned(), (*label).to_owned());
        }
    }
    if let Some(models) = listed {
        for m in models {
            let Some(slug) = m.get("slug").and_then(|s| s.as_str()) else {
                continue;
            };
            if m.get("visibility").and_then(|v| v.as_str()) == Some("hide") {
                continue;
            }
            let label = m
                .get("display_name")
                .and_then(|s| s.as_str())
                .unwrap_or(slug);
            push(slug.to_owned(), label.to_owned());
        }
    }
    out
}

/// A top-level `key = "value"` of a TOML file (before any table header).
fn top_level_string(raw: &str, key: &str) -> Option<String> {
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            return None;
        }
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        let v = v.split('#').next().unwrap_or("").trim();
        let v = v.trim_matches('"').trim_matches('\'');
        return (!v.is_empty()).then(|| v.to_owned());
    }
    None
}

/// `agent.harnesses`: never fails; unavailable harnesses carry `reason`.
pub async fn list(d: &std::sync::Arc<Daemon>) -> ApiResult<Vec<Harness>> {
    refresh_shell_path(d).await;
    let settings = match d.settings().await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("agent.harnesses without settings: {}", e.message());
            d.store.default_settings().clone()
        }
    };
    let flag = settings.m3.experiment(experimental::CODEX_AGENT);
    let claude_version =
        d.m2.agent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .and_then(|(s, _)| s.claude_version);
    let claude = Harness {
        id: AgentKind::Claude,
        name: "Claude Code".to_owned(),
        available: true,
        version: claude_version,
        path: None,
        experimental: false,
        models: Vec::new(),
        reason: None,
        supports_rollback: true,
        personality: None,
    };
    let located = locate_for(d, &settings);
    let (path, mut reason, mut ver) = match &located {
        Located::Found(p) => (Some(p.clone()), None, None),
        _ => (None, unavailable_reason(&located, flag), None),
    };
    if let Some(p) = &path {
        match version(d, p).await {
            Ok(v) => ver = Some(v),
            Err(e) => reason = Some(e),
        }
        if reason.is_none() {
            reason = unavailable_reason(&located, flag);
        }
    }
    let (_, codex_home_var) = d.m4.agent.harness.path_var();
    let home = codex_home(codex_home_var.as_deref(), &crate::paths::home_dir());
    let models = tokio::task::spawn_blocking(move || codex_models(&home))
        .await
        .unwrap_or_default();
    let codex = Harness {
        id: AgentKind::Codex,
        name: "Codex".to_owned(),
        available: reason.is_none(),
        version: ver,
        path: path.map(|p| p.to_string_lossy().into_owned()),
        experimental: true,
        models,
        reason,
        supports_rollback: supports_rollback(&AgentKind::Codex),
        personality: personality(d),
    };
    Ok(vec![claude, codex])
}

/// Remembers the login shell's `PATH` and `CODEX_HOME` for the sync
/// lookups of [`harness_for`].
pub async fn refresh_shell_path(d: &Daemon) {
    let env = d.shell_env().await;
    let path = env.get("PATH").unwrap_or_default().to_owned();
    let codex_home = env.get("CODEX_HOME").map(str::to_owned);
    *d.m4
        .agent
        .harness
        .shell_path
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((path, codex_home));
}

/// The Codex home folder in use.
pub fn current_codex_home(d: &Daemon) -> PathBuf {
    let (_, var) = d.m4.agent.harness.path_var();
    codex_home(var.as_deref(), &crate::paths::home_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_args_carry_sandbox_and_personality() {
        assert_eq!(
            codex_args(CodexSandbox::WorkspaceWrite, None),
            ["--sandbox", "workspace-write"]
        );
        assert_eq!(
            codex_args(CodexSandbox::ReadOnly, Some(CodexPersonality::Plain)),
            ["--sandbox", "read-only", "--personality", "none"]
        );
        assert_eq!(
            parse_personality("\"friendly\""),
            Some(CodexPersonality::Friendly)
        );
        assert_eq!(parse_personality("\"grumpy\""), None);
        assert_eq!(parse_personality("friendly"), None);
    }

    #[test]
    fn mode_to_sandbox_table() {
        use CodexSandbox::*;
        use PermissionMode::*;
        let modes = [Default, AcceptEdits, Plan, Auto, BypassPermissions];
        let table: Vec<(PermissionMode, &str)> = modes
            .iter()
            .map(|m| (*m, sandbox_for(*m, WorkspaceWrite)))
            .collect();
        assert_eq!(
            table,
            vec![
                (Default, "workspace-write"),
                (AcceptEdits, "workspace-write"),
                (Plan, "read-only"),
                (Auto, "workspace-write"),
                (BypassPermissions, "workspace-write"),
            ]
        );
        assert_eq!(sandbox_for(Default, FullAccess), "danger-full-access");
        assert_eq!(sandbox_for(Plan, FullAccess), "read-only");
        assert_eq!(sandbox_for(AcceptEdits, ReadOnly), "read-only");
    }

    #[test]
    fn codex_never_gets_a_claude_model() {
        let offered = vec![
            HarnessModel {
                id: "default".into(),
                label: "Default".into(),
            },
            HarnessModel {
                id: "gpt-x".into(),
                label: "gpt-x".into(),
            },
        ];
        assert_eq!(codex_model(Some("opus".into()), &offered), None);
        assert_eq!(codex_model(Some("default".into()), &offered), None);
        assert_eq!(codex_model(None, &offered), None);
        assert_eq!(
            codex_model(Some("gpt-x".into()), &offered).as_deref(),
            Some("gpt-x")
        );
        assert!(check_rollback(&AgentKind::Claude).is_ok());
        assert_eq!(
            check_rollback(&AgentKind::Codex).unwrap_err().kind(),
            Some(HARNESS_CANT_ROLLBACK)
        );
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("codex-cli 0.164.0\n"), "0.164.0");
        assert_eq!(parse_version("0.2.1"), "0.2.1");
        assert_eq!(parse_version("weird output"), "weird output");
    }

    #[test]
    fn locate_prefers_the_setting_and_never_falls_back_from_it() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("codex");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path_var = dir.path().to_string_lossy().into_owned();
        assert_eq!(locate(None, &path_var), Located::Found(bin.clone()));
        assert_eq!(
            locate(Some(bin.to_str().unwrap()), ""),
            Located::Found(bin.clone())
        );
        let missing = dir.path().join("nope");
        assert_eq!(
            locate(Some(missing.to_str().unwrap()), &path_var),
            Located::BadSetting(missing.to_string_lossy().into_owned())
        );
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            locate(Some(bin.to_str().unwrap()), &path_var),
            Located::BadSetting(_)
        ));
    }

    #[test]
    fn models_from_config_and_cache() {
        let dir = tempfile::tempdir().unwrap();
        let ids: Vec<String> = codex_models(dir.path()).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec!["default", "gpt-5-codex", "gpt-5"]);
        std::fs::write(
            dir.path().join("config.toml"),
            "# mine\nmodel = \"gpt-x\" # note\n[profiles.a]\nmodel = \"other\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("models_cache.json"),
            r#"{"models":[{"slug":"hidden","display_name":"H","visibility":"hide"},{"slug":"gpt-y","display_name":"GPT-Y","visibility":"list"},{"slug":"gpt-x","display_name":"GPT-X"}]}"#,
        )
        .unwrap();
        let ids: Vec<(String, String)> = codex_models(dir.path())
            .into_iter()
            .map(|m| (m.id, m.label))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("default".into(), "Default (gpt-x)".into()),
                ("gpt-x".into(), "gpt-x".into()),
                ("gpt-y".into(), "GPT-Y".into()),
            ]
        );
    }
}
