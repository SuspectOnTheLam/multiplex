//! Test-only methods (with `MULTIPLEX_INTERNAL_AGENT_TEST_HOOKS=1`):
//!
//! - `agent.internalSessionExtras {sessionId}`: what the session's next
//!   `session.start` would carry from agent (tool names, MCP server names,
//!   the system-prompt append), without starting it.
//! - `agent.internalSeedOrg {orgId, mcp?, templates?}`: signs in a fake
//!   account, makes `orgId` the active org and writes its MCP server and
//!   template caches (`cache.org.<orgId>.{mcp,templates}`, protocols §6.7),
//!   as cloud's refresh would.

use std::sync::Arc;

use mx_proto::Account;
use mx_proto::m4::shared::internal_keys;
use mx_store::Queries;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::daemon::Daemon;
use crate::error::ApiResult;

pub fn enabled() -> bool {
    std::env::var(crate::m3::agent::TEST_HOOKS_ENV).as_deref() == Ok("1")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtrasParams {
    session_id: String,
}

pub async fn session_extras(d: &Arc<Daemon>, p: ExtrasParams) -> ApiResult<Value> {
    let sid = p.session_id.clone();
    let (session, ws, repo) = d
        .store
        .read_async(move |r| {
            let s = r.get_session(&sid)?;
            let w = r.get_workspace(&s.workspace_id)?;
            let repo = r.get_repo(&w.repo_id)?;
            Ok::<_, mx_store::StoreError>((s, w, repo))
        })
        .await?;
    let extras = crate::m3::agent::session_extras(
        d,
        &crate::m3::agent::SessionCtx {
            session_id: session.id.clone(),
            workspace: ws,
            repo_id: repo.id.clone(),
            repo_path: repo.path.clone(),
            permission_mode: session.permission_mode,
            resuming: false,
            agent: session.agent.clone(),
        },
    )
    .await;
    Ok(json!({
        "tools": extras.multiplex_tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        "mcpServers": extras.mcp_servers.keys().cloned().collect::<Vec<_>>(),
        "systemPromptAppend": extras.system_prompt_append,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedParams {
    org_id: String,
    #[serde(default)]
    mcp: Option<Value>,
    #[serde(default)]
    templates: Option<Value>,
}

pub async fn seed_org(d: &Arc<Daemon>, p: SeedParams) -> ApiResult<Value> {
    let org = p.org_id.clone();
    d.store
        .write_async(move |w| {
            if w.get_settings()?.account.is_none() {
                w.set_account(Some(&Account {
                    user_id: "u-test".to_owned(),
                    login: "tester".to_owned(),
                    avatar_url: None,
                }))?;
            }
            w.update_settings(&mx_proto::SettingsPatch {
                m3: mx_proto::entities::SettingsPatchM3 {
                    active_org_id: Some(Some(org.clone())),
                    ..Default::default()
                },
                ..Default::default()
            })?;
            if let Some(m) = &p.mcp {
                w.put_internal(&internal_keys::org_mcp(&org), &m.to_string())?;
            }
            if let Some(t) = &p.templates {
                w.put_internal(&internal_keys::org_templates(&org), &t.to_string())?;
            }
            Ok::<_, mx_store::StoreError>(())
        })
        .await?;
    d.state_changed();
    Ok(json!({}))
}
