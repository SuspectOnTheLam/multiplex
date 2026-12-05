//! Panel, M4 (protocols §6.4.4; owner: panel): the agent browser bridge
//! (`browser` topic, `browser.respond`) and the agent-login PTY rules (L8).

pub mod browser;

use std::sync::Arc;

use mx_proto::Topic;
use serde_json::Value;

use super::Params;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Panel's M4 daemon-wide state.
#[derive(Default)]
pub struct State {
    pub browser: browser::Bridge,
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    Some(match method {
        "browser.respond" => browser::respond(d, client, p).await,
        _ => return None,
    })
}

/// `browserBridge`: the `browser` topic and `browser.respond` work.
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![mx_proto::features::m4::BROWSER_BRIDGE]
}

pub fn start(_d: &Arc<Daemon>) {}

pub async fn shutdown(_d: &Arc<Daemon>) {}

/// A client subscribed (`browser`: it can drive previews; subscribing again
/// makes it the most recent target).
pub fn subscribed(d: &Arc<Daemon>, client: &Arc<Client>, topics: &[Topic]) {
    if topics.contains(&Topic::Browser) {
        d.m4.panel.browser.subscribe(client);
    }
}

/// A client unsubscribed or went away.
pub fn unsubscribed(d: &Arc<Daemon>, client: &Arc<Client>, topics: &[Topic]) {
    if topics.contains(&Topic::Browser) {
        d.m4.panel.browser.unsubscribe(client.id);
    }
}

// ---- L8: the agent-login PTY ------------------------------------------------------

/// Whether a PTY owner key is the hidden agent-login PTY's (L8): never
/// listed, attached, observed, restored or counted in resources.
pub fn is_login_owner(owner: &str) -> bool {
    owner == crate::m3::agent::login::PTY_OWNER
}

/// Whether `pty_id` is the hidden agent-login PTY.
pub fn is_login_pty(d: &Daemon, pty_id: &str) -> bool {
    d.ptys
        .info(pty_id)
        .is_ok_and(|i| is_login_owner(&i.workspace_id))
}

/// `NOT_FOUND` for the agent-login PTY, as if it did not exist.
pub fn hide_login_pty(d: &Daemon, pty_id: &str) -> ApiResult<()> {
    if is_login_pty(d, pty_id) {
        return Err(ApiError::not_found(format!("pty {pty_id} not found")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn login_owner_matches_the_wire_constant() {
        assert!(super::is_login_owner(
            mx_proto::m4::panel::AGENT_LOGIN_PTY_OWNER
        ));
        assert!(!super::is_login_owner("ws-1"));
    }
}
