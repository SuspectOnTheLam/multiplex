//! `agent.status` (protocols.md §2.5 M2): whether Claude Code runs and is
//! signed in, from the sidecar's `agent.status`, cached 5 minutes. Never an
//! error for a broken agent. M3: the provider chosen in Multiplex (API key,
//! setup token, Bedrock…) is laid over the answer, since the sidecar's probe
//! can't see credentials that only sessions get.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mx_proto::local::{AgentAuth, AgentStatus};

use crate::daemon::Daemon;

pub const TTL: Duration = Duration::from_secs(5 * 60);
const SIDECAR_TIMEOUT: Duration = Duration::from_secs(25);

pub async fn status(d: &Arc<Daemon>, refresh: bool) -> AgentStatus {
    if !refresh
        && let Some((s, at)) = d.m2.agent.lock().unwrap_or_else(|e| e.into_inner()).clone()
        && at.elapsed() < TTL
    {
        return crate::m3::agent::overlay_status(d, s);
    }
    let now = crate::now_ms();
    let r = d
        .sidecar
        .request("agent.status", &serde_json::json!({}), SIDECAR_TIMEOUT)
        .await
        .and_then(|v| Ok(serde_json::from_value::<AgentStatus>(v)?));
    let s = match r {
        Ok(mut s) => {
            s.checked_at = now;
            s
        }
        Err(e) => {
            let health = d.sidecar.health(Duration::from_millis(10)).await;
            AgentStatus {
                available: false,
                sdk_version: health.sdk_version,
                claude_version: None,
                claude_path: None,
                auth: AgentAuth::default(),
                error: Some(e.message().to_owned()),
                checked_at: now,
            }
        }
    };
    *d.m2.agent.lock().unwrap_or_else(|e| e.into_inner()) = Some((s.clone(), Instant::now()));
    crate::m3::agent::overlay_status(d, s)
}
