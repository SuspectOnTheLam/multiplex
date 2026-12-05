//! M3 daemon layer (m3-parity §4.3). Foundation-owned and frozen; each area
//! owns `m3/<area>/**`.
//!
//! - [`State`]: one substate per area, held as `Daemon.m3`.
//! - [`dispatch`]: the local-API router's fallback. It tries each area's
//!   `dispatch` in turn; `None` from all of them becomes -32601.
//! - [`features`]: `hello.features` additions (each area lists a feature only
//!   once it works end to end).
//! - [`start`] / [`shutdown`]: each area's pollers, watchers and schedulers.
//! - [`subscribed`] / [`unsubscribed`]: topic hooks (`workspace:<id>` starts
//!   and stops per-workspace watchers).
//! - Shared helpers: [`jobs`] (long operations with progress and cancel) and
//!   [`toast`] (in-app toasts and `notify` events).

pub mod agent;
pub mod chat;
pub mod cloud;
pub mod git;
pub mod jobs;
pub mod lifecycle;
pub mod panel;
pub mod shell;
pub mod toast;

use std::sync::Arc;

// Crates foundation added for the workstreams (m3-parity F3): FS watching,
// content search, Noise and QR pairing, repo icons, process ports. Named
// here so the build stays warning-free until their owners use them.
use {
    globset as _, grep_matcher as _, grep_regex as _, grep_searcher as _, ignore as _, image as _,
    libproc as _, notify as _, qrcode as _, snow as _,
};

use mx_proto::Topic;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Raw `params` of a request.
pub type Params = Option<Value>;

/// The M3 state of the daemon: one part per area.
#[derive(Default)]
pub struct State {
    pub jobs: jobs::Jobs,
    pub lifecycle: lifecycle::State,
    pub panel: panel::State,
    pub chat: chat::State,
    pub git: git::State,
    pub agent: agent::State,
    pub shell: shell::State,
    pub cloud: cloud::State,
}

/// Routes a method no M1/M2 handler took. `None` = unknown method.
pub async fn dispatch(
    d: &Arc<Daemon>,
    client: &Arc<Client>,
    method: &str,
    params: &Params,
) -> Option<ApiResult<Value>> {
    if let Some(r) = jobs::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = lifecycle::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = panel::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = chat::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = git::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = agent::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = shell::dispatch(d, client, method, params).await {
        return Some(r);
    }
    if let Some(r) = cloud::dispatch(d, client, method, params).await {
        return Some(r);
    }
    None
}

/// The M3 features this daemon implements end to end (§5.1).
pub fn features(d: &Daemon) -> Vec<&'static str> {
    let mut f = Vec::new();
    f.extend(jobs::features(d));
    f.extend(toast::features(d));
    f.extend(lifecycle::features(d));
    f.extend(panel::features(d));
    f.extend(chat::features(d));
    // M3 transcript: turn details and system/compaction items are derived
    // in mx-store's items.rs; there is no daemon area to start.
    f.extend(mx_proto::features::m3::TRANSCRIPT.iter().copied());
    f.extend(git::features(d));
    f.extend(agent::features(d));
    f.extend(shell::features(d));
    f.extend(cloud::features(d));
    f
}

/// Starts every area's background work. Called once the daemon is up.
pub fn start(d: &Arc<Daemon>) {
    jobs::start(d);
    lifecycle::start(d);
    panel::start(d);
    chat::start(d);
    git::start(d);
    agent::start(d);
    shell::start(d);
    cloud::start(d);
}

/// Stops every area's background work (graceful daemon shutdown).
pub async fn shutdown(d: &Arc<Daemon>) {
    cloud::shutdown(d).await;
    shell::shutdown(d).await;
    agent::shutdown(d).await;
    git::shutdown(d).await;
    chat::shutdown(d).await;
    panel::shutdown(d).await;
    lifecycle::shutdown(d).await;
    jobs::shutdown(d).await;
}

/// A client subscribed to `topics` (already validated and recorded).
pub fn subscribed(d: &Arc<Daemon>, client: &Arc<Client>, topics: &[Topic]) {
    panel::subscribed(d, client, topics);
    git::subscribed(d, client, topics);
}

/// A client unsubscribed from `topics`, or disconnected (`topics` = all of
/// its topics).
pub fn unsubscribed(d: &Arc<Daemon>, client: &Arc<Client>, topics: &[Topic]) {
    panel::unsubscribed(d, client, topics);
    git::unsubscribed(d, client, topics);
}

// ---- helpers shared by the areas ---------------------------------------------------

/// Decodes `params` (absent = `{}`); a mismatch is -32602.
pub fn params<T: DeserializeOwned>(params: &Params) -> ApiResult<T> {
    let v = params
        .clone()
        .unwrap_or_else(|| Value::Object(Default::default()));
    serde_json::from_value(v).map_err(|e| ApiError::invalid_params(e.to_string()))
}

/// Encodes a result.
pub fn to_value<T: Serialize>(v: T) -> ApiResult<Value> {
    Ok(serde_json::to_value(v)?)
}

/// The typed error of a §4.6 function whose owner has not implemented it
/// yet: `INVALID_STATE` with `data.kind: "notImplemented"`.
pub fn not_implemented(what: &str) -> ApiError {
    ApiError::kinded(
        mx_proto::ErrorReason::InvalidState,
        "notImplemented",
        format!("{what} is not available in this version of multiplexd"),
    )
}
