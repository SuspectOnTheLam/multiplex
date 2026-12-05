//! M4 daemon layer (m4-plan §4.1). Foundation-owned and frozen; each area
//! owns `m4/<area>/**`.
//!
//! - [`State`]: one substate per area, held as `Daemon.m4`.
//! - [`dispatch`]: tried after [`crate::m3::dispatch`]; `None` from every
//!   area becomes -32601. Every M4 method of protocols §6.4 is routed to its
//!   area; a method its owner has not built answers `INVALID_STATE`
//!   `kind: "notImplemented"`.
//! - [`features`]: `hello.features` additions (each area lists a feature
//!   only once it works end to end; empty after foundation).
//! - [`start`] / [`shutdown`]: each area's background work.
//! - [`subscribed`] / [`unsubscribed`]: topic hooks (`browser` for panel's
//!   bridge, `team` for team).
//! - The cross-workstream functions of m4-plan §4.5 live in their owners'
//!   modules (`lifecycle::members`, `panel::browser::call`,
//!   `agent::harness_for`, `git::stack::*`, `team::on_*`, `cloud::*`).

pub mod agent;
pub mod chat;
pub mod cloud;
pub mod cloudws;
pub mod git;
pub mod lifecycle;
pub mod panel;
pub mod shell;
pub mod team;

use std::sync::Arc;

use mx_proto::Topic;
use serde_json::Value;

pub use crate::m3::{Params, not_implemented, params, to_value};

use crate::daemon::Daemon;
use crate::error::ApiResult;
use crate::hub::Client;

/// The M4 state of the daemon: one part per area.
#[derive(Default)]
pub struct State {
    pub lifecycle: lifecycle::State,
    pub git: git::State,
    pub chat: chat::State,
    pub panel: panel::State,
    pub agent: agent::State,
    pub cloudws: cloudws::State,
    pub team: team::State,
    pub cloud: cloud::State,
    pub shell: shell::State,
}

/// Routes a method no M1/M2/M3 handler took. `None` = unknown method.
pub async fn dispatch(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    method: &str,
    params: &Params,
) -> Option<ApiResult<Value>> {
    if let Some(r) = lifecycle::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = git::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = chat::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = panel::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = agent::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = cloudws::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = team::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = cloud::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = shell::dispatch(d, client, method, params).await {
        return Some(r);
    }
    None
}

/// The M4 features this daemon implements end to end (§6.1).
pub fn features(d: &Daemon) -> Vec<&'static str> {
    let mut f = Vec::new();
    f.extend(lifecycle::features(d));
    f.extend(git::features(d));
    f.extend(chat::features(d));
    f.extend(panel::features(d));
    f.extend(agent::features(d));
    f.extend(cloudws::features(d));
    f.extend(team::features(d));
    f.extend(cloud::features(d));
    f.extend(shell::features(d));
    f
}

/// Starts every area's background work. Called once the daemon is up.
pub fn start(d: &Arc<Daemon>) {
    // The uplink `team` topic: `org.*` kinds to cloud, the rest to team
    // (m4-plan §4.1).
    let weak = Arc::downgrade(d);
    d.cloud.set_team_event_handler(Arc::new(move |data: Value| {
        let Some(d) = weak.upgrade() else {
            return;
        };
        match crate::cloud::team_event_route(&data) {
            crate::cloud::TeamEventRoute::Org => cloud::on_uplink_event(&d, data),
            crate::cloud::TeamEventRoute::Team => team::on_uplink_event(&d, data),
        }
    }));
    lifecycle::start(d);
    git::start(d);
    chat::start(d);
    panel::start(d);
    agent::start(d);
    cloudws::start(d);
    team::start(d);
    cloud::start(d);
    shell::start(d);
}

/// Stops every area's background work (graceful daemon shutdown).
pub async fn shutdown(d: &Arc<Daemon>) {
    shell::shutdown(d).await;
    cloud::shutdown(d).await;
    team::shutdown(d).await;
    cloudws::shutdown(d).await;
    agent::shutdown(d).await;
    panel::shutdown(d).await;
    chat::shutdown(d).await;
    git::shutdown(d).await;
    lifecycle::shutdown(d).await;
}

/// A client subscribed to `topics` (already validated and recorded).
pub fn subscribed(d: &Arc<Daemon>, client: &Arc<Client>, topics: &[Topic]) {
    panel::subscribed(d, client, topics);
    team::subscribed(d, client, topics);
}

/// A client unsubscribed from `topics`, or disconnected (`topics` = all of
/// its topics).
pub fn unsubscribed(d: &Arc<Daemon>, client: &Arc<Client>, topics: &[Topic]) {
    panel::unsubscribed(d, client, topics);
    team::unsubscribed(d, client, topics);
}

/// The stub answer of a method whose owner has not built it yet.
#[allow(dead_code)] // M4 team: every area has built its methods.
pub(crate) fn stub(method: &str) -> ApiResult<Value> {
    Err(not_implemented(method))
}
