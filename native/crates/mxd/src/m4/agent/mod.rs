//! Agent, M4 (protocols §6.4.5; owner: agent): harnesses (Codex), config
//! sync, browser tool schemas, org MCP servers and artifact templates in
//! the agent's guidance.
//!
//! - `harness`: `agent.harnesses`, [`harness_for`] (the sidecar harness
//!   of a chat), the Codex mode → sandbox table and model list.
//! - `sync`: `agent.syncConfigs`.
//! - `org_mcp`: org servers merged into `mcp.*` and sessions (called from
//!   `m3/agent/mcp.rs`).
//! - `tools`: the `Browser*` tools and `GetArtifactTemplate` (called from
//!   `m3/agent/{mod,tools}.rs`).
//! - `control`: the local-control tools (other chats, sections, repos,
//!   projects, pull requests, artifacts and templates; called from
//!   `m3/agent/tools.rs`).

pub mod control;
pub mod harness;
pub mod org_mcp;
pub mod sync;
mod test_hooks;
pub mod tools;

use std::sync::Arc;
use std::time::Duration;

use mx_proto::Session;
use mx_proto::m4::agent::{
    AgentHarnessesResult, AgentSetCodexPersonalityParams, AgentSyncConfigsParams,
};
use mx_proto::m4::{AgentKind, HarnessSpec};
use mx_store::Queries;
use serde_json::Value;

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::ApiResult;
use crate::hub::Client;

/// Agent's M4 daemon-wide state.
#[derive(Default)]
pub struct State {
    pub(crate) harness: harness::HarnessCache,
    pub(crate) org_mcp: org_mcp::OrgMcpState,
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        "agent.harnesses" => harness::list(d)
            .await
            .and_then(|harnesses| to_value(AgentHarnessesResult { harnesses })),
        "agent.syncConfigs" => match params::<AgentSyncConfigsParams>(p) {
            Ok(p) => sync::sync_configs(d, p).await,
            Err(e) => Err(e),
        },
        "agent.setCodexPersonality" => match params::<AgentSetCodexPersonalityParams>(p) {
            Ok(p) => harness::set_personality(d, p.personality)
                .await
                .and_then(|()| to_value(serde_json::json!({}))),
            Err(e) => Err(e),
        },
        "agent.internalSessionExtras" if test_hooks::enabled() => match params(p) {
            Ok(p) => test_hooks::session_extras(d, p).await,
            Err(e) => Err(e),
        },
        "agent.internalSeedOrg" if test_hooks::enabled() => match params(p) {
            Ok(p) => test_hooks::seed_org(d, p).await,
            Err(e) => Err(e),
        },
        _ => return None,
    })
}

/// `harnesses`, `browserTools`, `orgMcp`, `agentConfigSync`,
/// `artifactTemplateTool`. `browserTools` needs panel's bridge.
pub fn features(d: &Daemon) -> Vec<&'static str> {
    let mut f = vec![
        "harnesses",
        "orgMcp",
        "agentConfigSync",
        "artifactTemplateTool",
    ];
    if crate::m4::panel::features(d).contains(&"browserBridge") {
        f.push("browserTools");
    }
    f
}

pub fn start(d: &Arc<Daemon>) {
    // Learn the login shell's PATH early, so the first Codex chat finds
    // the binary without waiting.
    let d = d.clone();
    tokio::spawn(async move {
        harness::refresh_shell_path(&d).await;
        let mut shutdown = d.shutdown_signal();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(300)) => harness::refresh_shell_path(&d).await,
                _ = shutdown.changed() => return,
            }
        }
    });
}

pub async fn shutdown(_d: &Arc<Daemon>) {}

/// The sidecar `harness` of a session (m4-plan §4.5): `None` for Claude;
/// `INVALID_STATE` `kind: "harnessUnavailable"` when another harness is
/// chosen but cannot run (Codex missing, or `codexAgent` off).
pub fn harness_for(d: &Daemon, session: &Session) -> ApiResult<Option<HarnessSpec>> {
    harness::harness_for(d, &session.agent)
}

/// The harness of a new chat (`session.create` / `workspace.create
/// {agent}`): Claude when unset; refuses a harness that can't run now.
pub fn check_new_agent(d: &Daemon, agent: Option<&AgentKind>) -> ApiResult<AgentKind> {
    harness::check_new(d, agent)
}

/// The model a chat runs with on its harness (chat's session start; see
/// [`harness::model_for`]): Codex never gets a Claude model id.
pub fn model_for(
    d: &Daemon,
    agent: &AgentKind,
    model: Option<String>,
    settings: &mx_proto::Settings,
) -> Option<String> {
    harness::model_for(d, agent, model, settings)
}

/// Refuses going back to an earlier message (rewind, edit and resend, fork
/// at a turn) in a chat whose harness can't drop later turns:
/// `INVALID_STATE` `kind: "harnessCantRollback"`.
pub fn check_rollback(session: &Session) -> ApiResult<()> {
    harness::check_rollback(&session.agent)
}

/// [`check_rollback`] by session id.
pub async fn check_rollback_of(d: &Daemon, session_id: &str) -> ApiResult<()> {
    let sid = session_id.to_owned();
    let s = d.store.read_async(move |r| r.get_session(&sid)).await?;
    check_rollback(&s)
}
