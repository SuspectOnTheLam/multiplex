//! Agent area (m3-parity §7.6; owner: agent): the built-in `multiplex` MCP
//! tools (`tool.call` from the sidecar), managed MCP servers, providers and
//! the in-app Claude sign-in, output styles, the bundled plugin and the
//! Claude executable path.
//!
//! - [`session_extras`] and [`provider_env`] feed every `session.start`.
//! - [`tool_call`] runs a built-in tool for a session ([`tools`]).
//! - `mcp.*` ([`mcp`], [`oauth`], [`import`]), `agent.*` ([`providers`],
//!   [`login`], [`styles`]) and `session.mcpStatus` / `mcpReconnect`
//!   (forwarded to the sidecar) are answered by [`dispatch`].

pub mod import;
pub mod login;
pub mod mcp;
pub mod mcp_client;
pub mod oauth;
pub mod plugin;
pub mod providers;
pub mod secrets;
pub mod styles;
pub mod tools;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use mx_proto::local::{IdParams, SessionIdParams};
use mx_proto::m3::agent::{
    AgentLoginCancelParams, AgentLoginCompleteParams, AgentOutputStylesParams,
    AgentOutputStylesResult, McpImportParams, McpOauthCompleteParams, McpServerInput,
    McpStatusResult, McpUpdateParams, ProviderInput, SessionMcpReconnectParams,
};
use mx_proto::rpc::Empty;
use mx_proto::sidecar::{
    McpServerConfig, MultiplexToolDef, PluginRef, PluginType, ToolCallParams, ToolCallResult,
};
use mx_proto::{ErrorReason, PermissionMode, Workspace};
use mx_store::Queries;
use serde_json::Value;

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Test-only: enables `agent.internalToolCall` (runs a tool as if the
/// sidecar called it).
pub const TEST_HOOKS_ENV: &str = "MULTIPLEX_INTERNAL_AGENT_TEST_HOOKS";
const SIDECAR_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the background task looks at settings and OAuth expiries.
const TICK: Duration = Duration::from_secs(2);
const OAUTH_EVERY_TICKS: u32 = 15;

/// Agent's daemon-wide state.
#[derive(Default)]
pub struct State {
    /// Cached provider configuration (the Keychain item).
    pub(crate) providers: Mutex<Option<providers::Stored>>,
    /// OAuth flows waiting for their callback, by `state`.
    pub(crate) oauth: Mutex<HashMap<String, oauth::Pending>>,
    /// One refresh at a time per MCP server, by server id.
    pub(crate) oauth_refresh: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Claude sign-ins in progress, by login id.
    pub(crate) logins: Mutex<HashMap<String, login::Login>>,
}

impl State {
    /// The refresh lock of one MCP server.
    pub(crate) fn refresh_lock(&self, server_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.oauth_refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(server_id.to_owned())
            .or_default()
            .clone()
    }

    pub(crate) fn mcp_secrets(&self) -> secrets::Secrets {
        secrets::mcp()
    }

    pub(crate) fn provider_secrets(&self) -> secrets::Secrets {
        secrets::provider()
    }
}

/// What session start knows about the session being started.
#[derive(Debug, Clone)]
pub struct SessionCtx {
    pub session_id: String,
    pub workspace: Workspace,
    pub repo_id: String,
    pub repo_path: String,
    pub permission_mode: PermissionMode,
    /// True when the query resumes an existing SDK session.
    pub resuming: bool,
    /// M4: the chat's harness. Codex gets neither the `multiplex` server
    /// nor plugins, so its guidance names none of their tools.
    pub agent: mx_proto::m4::AgentKind,
}

/// Agent's additions to `session.start` (protocols §5.8).
#[derive(Debug, Clone, Default)]
pub struct SessionExtras {
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
    /// The built-in `multiplex` server's tools (empty = no server).
    pub multiplex_tools: Vec<MultiplexToolDef>,
    pub plugins: Vec<PluginRef>,
    /// Appended to the system prompt.
    pub system_prompt_append: String,
    /// Merged over the layered environment.
    pub env: BTreeMap<String, String>,
    pub output_style: Option<String>,
    pub chrome: Option<bool>,
}

fn test_hooks() -> bool {
    std::env::var(TEST_HOOKS_ENV).as_deref() == Ok("1")
}

macro_rules! with {
    ($p:expr, |$v:ident: $t:ty| $body:expr) => {
        match params::<$t>($p) {
            Ok($v) => $body.await.and_then(to_value),
            Err(e) => Err(e),
        }
    };
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        "mcp.list" => mcp::list(d).await.and_then(to_value),
        "mcp.add" => with!(p, |i: McpServerInput| mcp::add(d, i)),
        "mcp.update" => with!(p, |i: McpUpdateParams| mcp::update(d, i)),
        "mcp.remove" => with!(p, |i: IdParams| mcp::remove(d, &i.id)),
        "mcp.connect" => with!(p, |i: IdParams| mcp::connect(d, &i.id)),
        "mcp.oauthComplete" => {
            with!(p, |i: McpOauthCompleteParams| mcp::oauth_complete(
                d,
                &i.callback_url
            ))
        }
        "mcp.test" => with!(p, |i: IdParams| mcp::test(d, &i.id)),
        "mcp.importCandidates" => mcp::import_candidates(d).await.and_then(to_value),
        "mcp.import" => with!(p, |i: McpImportParams| mcp::import(d, &i.keys)),
        "session.mcpStatus" => with!(p, |i: SessionIdParams| mcp_status(d, &i.session_id)),
        "session.mcpReconnect" => {
            with!(p, |i: SessionMcpReconnectParams| mcp_reconnect(d, i))
        }
        "agent.providers" => to_value(providers::providers(d).await),
        "agent.setProvider" => with!(p, |i: ProviderInput| providers::set(d, i)),
        "agent.testProvider" => with!(p, |i: ProviderInput| providers::test(&i)),
        "agent.loginStart" => login::start(d).await.and_then(to_value),
        "agent.loginComplete" => {
            with!(p, |i: AgentLoginCompleteParams| login::complete(
                d,
                &i.login_id,
                &i.code
            ))
        }
        "agent.loginCancel" => with!(p, |i: AgentLoginCancelParams| async {
            login::cancel(d, &i.login_id).await.map(|_| Empty {})
        }),
        "agent.outputStyles" => with!(p, |i: AgentOutputStylesParams| output_styles(d, i)),
        "agent.internalToolCall" if test_hooks() => {
            with!(p, |i: ToolCallParams| tool_call(d, i))
        }
        _ => return None,
    })
}

/// The extras of a session's `session.start` (§4.6).
pub async fn session_extras(d: &Arc<Daemon>, ctx: &SessionCtx) -> SessionExtras {
    let settings = match d.settings().await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("agent extras without settings: {}", e.message());
            if !ctx.agent.is_claude() {
                return SessionExtras {
                    system_prompt_append: plugin::codex_prompt_append(false),
                    ..Default::default()
                };
            }
            return SessionExtras {
                multiplex_tools: tools::definitions(),
                system_prompt_append: plugin::prompt_append(false, false),
                ..Default::default()
            };
        }
    };
    let m3 = &settings.m3;
    let artifacts = m3.artifacts_enabled;
    let mcp_servers = if m3.enterprise_privacy {
        BTreeMap::new()
    } else {
        mcp::session_servers(d, &ctx.repo_id).await
    };
    // M4: Codex runs without the built-in server, plugins and skills
    // (protocols §6.4.5): only the worktree guidance and artifact tags.
    if !ctx.agent.is_claude() {
        return SessionExtras {
            mcp_servers,
            system_prompt_append: plugin::codex_prompt_append(artifacts),
            ..Default::default()
        };
    }
    let root = d.paths.data_dir.join("agent-plugin");
    let plugins =
        match tokio::task::spawn_blocking(move || plugin::materialize(&root, artifacts)).await {
            Ok(Ok(dir)) => vec![PluginRef {
                kind: PluginType::Local,
                path: dir.to_string_lossy().into_owned(),
            }],
            Ok(Err(e)) => {
                tracing::warn!("could not write the Multiplex plugin: {e}");
                Vec::new()
            }
            Err(_) => Vec::new(),
        };
    // M4: the browser tools and org artifact templates.
    let m4 = crate::m4::agent::tools::session_extras(d, &settings);
    let mut multiplex_tools = tools::definitions();
    // M4: the artifact tools of the local-control set need artifacts on.
    if !artifacts {
        multiplex_tools
            .retain(|t| !crate::m4::agent::control::ARTIFACT_TOOLS.contains(&t.name.as_str()));
    }
    multiplex_tools.extend(m4.tools);
    let mut system_prompt_append =
        plugin::prompt_append(artifacts, m3.allow_agents_edit_workspaces);
    system_prompt_append.push_str(&m4.prompt);
    SessionExtras {
        mcp_servers,
        multiplex_tools,
        plugins,
        system_prompt_append,
        env: BTreeMap::new(),
        output_style: m3
            .output_style
            .clone()
            .filter(|s| !s.trim().is_empty() && s != "default"),
        chrome: m3.chrome_mode.then_some(true),
    }
}

/// The active provider's environment for agent sessions (§4.6), applied
/// after the layered env.
pub async fn provider_env(d: &Arc<Daemon>) -> BTreeMap<String, String> {
    providers::active_env(d)
}

/// A call of a built-in `multiplex` MCP tool from the sidecar (`tool.call`).
pub async fn tool_call(d: &Arc<Daemon>, p: ToolCallParams) -> ApiResult<ToolCallResult> {
    tools::call(d, p).await
}

/// The provider overlay for `agent.status` (see [`providers::overlay_status`]).
pub fn overlay_status(d: &Daemon, s: mx_proto::local::AgentStatus) -> mx_proto::local::AgentStatus {
    providers::overlay_status(s, &providers::current(d))
}

async fn output_styles(
    d: &Arc<Daemon>,
    p: AgentOutputStylesParams,
) -> ApiResult<AgentOutputStylesResult> {
    let repo = match p.repo_id {
        Some(id) => Some(PathBuf::from(
            d.store.read_async(move |r| r.get_repo(&id)).await?.path,
        )),
        None => None,
    };
    let home = crate::paths::home_dir();
    let styles = tokio::task::spawn_blocking(move || styles::list(&home, repo.as_deref())).await?;
    Ok(AgentOutputStylesResult { styles })
}

// ---- live MCP status (sidecar) ------------------------------------------------------

fn not_running() -> ApiError {
    ApiError::invalid_state("The agent isn't running in this chat. Send a message to start it.")
}

async fn forward(
    d: &Arc<Daemon>,
    method: &str,
    session_id: &str,
    params: Value,
) -> ApiResult<Value> {
    let sid = session_id.to_owned();
    d.store.read_async(move |r| r.get_session(&sid)).await?;
    if d.sidecar.current().is_none() {
        return Err(not_running());
    }
    match d.sidecar.request(method, &params, SIDECAR_TIMEOUT).await {
        Err(e) if e.is(ErrorReason::NotFound) => Err(not_running()),
        r => r,
    }
}

async fn mcp_status(d: &Arc<Daemon>, session_id: &str) -> ApiResult<McpStatusResult> {
    let v = forward(
        d,
        "session.mcpStatus",
        session_id,
        serde_json::json!({"sessionId": session_id}),
    )
    .await?;
    Ok(serde_json::from_value(v)?)
}

async fn mcp_reconnect(d: &Arc<Daemon>, p: SessionMcpReconnectParams) -> ApiResult<Empty> {
    forward(
        d,
        "session.mcpReconnect",
        &p.session_id,
        serde_json::json!({"sessionId": p.session_id, "name": p.name}),
    )
    .await?;
    Ok(Empty {})
}

// ---- Claude executable --------------------------------------------------------------

/// The Claude executable chosen in Settings (`claudeExecutablePath`), read
/// by the sidecar launcher. `None` = the bundled one.
static CLAUDE_PATH: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn claude_path_cell() -> &'static Mutex<Option<String>> {
    CLAUDE_PATH.get_or_init(|| Mutex::new(None))
}

/// The Claude executable path the sidecar should use instead of its
/// default, if the user set one.
pub fn sidecar_claude_path() -> Option<String> {
    claude_path_cell()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn normalize_claude_path(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| crate::paths::expand_home(s).to_string_lossy().into_owned())
}

/// The `claude` binary for `setup-token`: the setting, `MX_CLAUDE_PATH`, the
/// copy next to `mx-agent`, the one the SDK reported, else `claude` on PATH.
pub async fn claude_binary(d: &Arc<Daemon>) -> String {
    if let Ok(s) = d.settings().await
        && let Some(p) = normalize_claude_path(s.m3.claude_executable_path.as_deref())
    {
        return p;
    }
    if let Ok(p) = std::env::var("MX_CLAUDE_PATH")
        && !p.is_empty()
    {
        return p;
    }
    if let Ok(agent) = crate::sidecar::resolve_agent_path()
        && let Some(dir) = agent.parent()
        && dir.join("claude").is_file()
    {
        return dir.join("claude").to_string_lossy().into_owned();
    }
    if let Some((s, _)) = d.m2.agent.lock().unwrap_or_else(|e| e.into_inner()).clone()
        && let Some(p) = s.claude_path
    {
        return p;
    }
    "claude".to_owned()
}

/// Restarts every live session's agent process so its next turn starts with
/// new credentials or a new executable: idle ones stop now, working ones
/// when their current turn ends.
pub(crate) async fn restart_idle_agents(d: &Arc<Daemon>) {
    restart_idle_agents_of(d, None).await
}

/// [`restart_idle_agents`] limited to one harness's chats (`None` = all).
pub(crate) async fn restart_idle_agents_of(
    d: &Arc<Daemon>,
    agent: Option<mx_proto::m4::AgentKind>,
) {
    let sessions = d
        .store
        .read_async(move |r| {
            let live: Vec<String> = r
                .list_workspaces(None)?
                .into_iter()
                .filter(|w| w.archived_at.is_none())
                .map(|w| w.id)
                .collect();
            Ok::<_, mx_store::StoreError>(
                r.list_sessions(None)?
                    .into_iter()
                    .filter(|s| {
                        s.sdk_session_id.is_some()
                            && s.closed_at.is_none()
                            && live.contains(&s.workspace_id)
                            && agent.as_ref().is_none_or(|a| &s.agent == a)
                    })
                    .map(|s| s.id)
                    .collect::<Vec<_>>(),
            )
        })
        .await
        .unwrap_or_default();
    for id in sessions {
        if let Ok(h) = d.session(&id).await
            && let Err(e) = h.restart_when_idle().await
        {
            tracing::debug!(session = %id, "agent kept running: {}", e.message());
        }
    }
}

/// Applies a changed `claudeExecutablePath`: once no session works, idle
/// agents stop and the sidecar restarts with the new executable.
async fn apply_claude_path(d: &Arc<Daemon>) -> bool {
    if crate::session::any_working(d).await {
        return false;
    }
    restart_idle_agents(d).await;
    if crate::session::any_working(d).await {
        return false;
    }
    d.sidecar.restart_now().await;
    tracing::info!("restarted the agent sidecar for the new Claude executable");
    true
}

pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![
        "mcpTools",
        "mcpServers",
        "mcpStatus",
        "providers",
        "agentLogin",
        "skills",
        "outputStyles",
    ]
}

pub fn start(d: &Arc<Daemon>) {
    let d = d.clone();
    tokio::spawn(async move {
        let mut shutdown = d.shutdown_signal();
        let mut first = true;
        let mut pending_restart = false;
        let mut ticks: u32 = 0;
        // M4: the Codex sandbox and executable a Codex chat started with.
        let mut codex: Option<(mx_proto::m4::shared::CodexSandbox, Option<String>)> = None;
        loop {
            if let Ok(s) = d.settings().await {
                // M4: a new Codex sandbox or executable reaches open Codex
                // chats now (idle) or when their turn ends (working);
                // tightening the sandbox is Codex's only guard.
                let want_codex = (
                    s.m4.codex_sandbox,
                    s.m4.codex_executable_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned),
                );
                if codex.as_ref().is_some_and(|c| *c != want_codex) {
                    tracing::info!("Codex settings changed; restarting Codex chats");
                    restart_idle_agents_of(&d, Some(mx_proto::m4::AgentKind::Codex)).await;
                }
                codex = Some(want_codex);
                let want = normalize_claude_path(s.m3.claude_executable_path.as_deref());
                let changed = {
                    let mut cell = claude_path_cell().lock().unwrap_or_else(|e| e.into_inner());
                    let changed = *cell != want;
                    *cell = want.clone();
                    changed
                };
                // At start, a sidecar launched before we read the setting
                // used the default; replace it if the user chose another.
                if (changed && !first) || (first && want.is_some() && d.sidecar.current().is_some())
                {
                    pending_restart = true;
                }
                first = false;
            }
            if pending_restart && apply_claude_path(&d).await {
                pending_restart = false;
            }
            if ticks.is_multiple_of(OAUTH_EVERY_TICKS) {
                let horizon = (TICK.as_millis() as i64) * i64::from(OAUTH_EVERY_TICKS);
                mcp::refresh_due(&d, horizon).await;
            }
            ticks = ticks.wrapping_add(1);
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = shutdown.changed() => return,
            }
        }
    });
}

pub async fn shutdown(d: &Arc<Daemon>) {
    login::cancel_all(d).await;
}
