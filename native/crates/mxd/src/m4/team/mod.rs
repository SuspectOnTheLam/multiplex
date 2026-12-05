//! Team, M4 (protocols §6.4.6; owner: team): presence, pokes, workspace
//! sharing, watchers, comments and team notifications (`team` topic).
//!
//! Every `team.*` method proxies to the Worker's team routes (protocols §6.9)
//! with the M3 cloud client ([`crate::cloud::Cloud::api_raw`]):
//! - [`presence`]: heartbeats (every 60 s and on change) and the presence
//!   cache (answers `stale: true` while offline);
//! - [`share`]: `team_shares` rows, snapshot uploads after turns (debounced
//!   10 s) and PR activity;
//! - [`inbox`]: notifications (cached), comments, watching, pokes, and the
//!   uplink `team` events, which become local `team` events and `notify`
//!   events (honouring `Settings.teamNotifications`).
//!
//! Hooks return at once; cloud work runs on spawned tasks.

pub mod inbox;
pub mod net;
pub mod presence;
pub mod share;

use std::sync::{Arc, Mutex};

use mx_proto::Topic;
use mx_proto::m4::team::*;
use serde_json::Value;
use tokio::task::JoinHandle;

use super::{Params, params, to_value};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;
use mx_store::Queries;

/// Team's daemon-wide state.
#[derive(Default)]
pub struct State {
    pub(crate) presence: presence::PresenceState,
    pub(crate) shares: share::ShareState,
    pub(crate) inbox: inbox::InboxState,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl State {
    fn track(&self, h: JoinHandle<()>) {
        let mut t = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        t.retain(|h| !h.is_finished());
        t.push(h);
    }
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    let r = async {
        match method {
            "team.presence" => to_value(presence::get(d, params(p)?).await?),
            "team.poke" => to_value(inbox::poke(d, params(p)?).await?),
            "team.share" => to_value(share::share(d, params(p)?).await?),
            "team.unshare" => to_value(share::unshare(d, params(p)?).await?),
            "team.shared" => to_value(share::shared(d, params(p)?).await?),
            "team.sharedItems" => to_value(share::shared_items(d, params(p)?).await?),
            "team.watch" => to_value(inbox::watch(d, params(p)?).await?),
            "team.comments" => to_value(inbox::comments(d, params(p)?).await?),
            "team.comment" => to_value(inbox::comment(d, params(p)?).await?),
            "team.notifications" => to_value(inbox::notifications(d, params(p)?).await?),
            "team.markRead" => to_value(inbox::mark_read(d, params(p)?).await?),
            _ => unreachable!("checked by METHODS"),
        }
    };
    if !METHODS.contains(&method) {
        return None;
    }
    Some(r.await)
}

/// `team`, always (M4 integration): `hello.features` is computed once per
/// connection, so a feature that depended on being signed in would stay
/// hidden after a sign-in until the app reconnected. The app shows team
/// surfaces only while signed in to a team org; signed out the methods
/// answer `UNAUTHENTICATED`, and `personalOrg` for a personal org.
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    mx_proto::features::m4::TEAM.to_vec()
}

pub fn start(d: &Arc<Daemon>) {
    let h = presence::spawn_loop(d);
    d.m4.team.track(h);
}

pub async fn shutdown(d: &Arc<Daemon>) {
    // A last "offline" heartbeat so teammates see us leave at once, and the
    // snapshots still waiting on their debounce.
    presence::go_offline(d).await;
    share::flush(d).await;
    let tasks: Vec<_> =
        d.m4.team
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
    for t in tasks {
        t.abort();
    }
}

/// A client subscribed to `topics` (`team`): send it the cached presence.
pub fn subscribed(d: &Arc<Daemon>, _client: &Arc<Client>, topics: &[Topic]) {
    if topics.contains(&Topic::Team) {
        d.m4.team.presence.wake();
    }
}

/// A client unsubscribed or went away.
pub fn unsubscribed(d: &Arc<Daemon>, _client: &Arc<Client>, topics: &[Topic]) {
    if topics.contains(&Topic::Team) {
        d.m4.team.presence.wake();
    }
}

// ---- m4-plan §4.5 hooks ------------------------------------------------------------

/// A turn ended (chat): re-upload the snapshot of a shared workspace
/// (debounced).
pub async fn on_turn_ended(d: &Arc<Daemon>, ws_id: &str, session_id: &str) {
    share::on_turn_ended(d, ws_id, session_id);
}

/// A chat raised a permission request, a question or a plan review (chat,
/// next to its `needsInput` notify): watchers of a shared workspace get
/// `needsInput` activity, once per interaction.
pub fn on_needs_input(
    d: &Arc<Daemon>,
    ws_id: &str,
    session_id: &str,
    interaction_id: &str,
    kind: mx_proto::InteractionKind,
) {
    share::on_needs_input(d, ws_id, session_id, interaction_id, kind);
}

/// The user is signing out (`account.signOut`, before the tokens go):
/// teammates see us leave at once, and nothing of this account lingers.
pub async fn on_sign_out(d: &Arc<Daemon>) {
    d.m4.team.presence.hold();
    presence::go_offline(d).await;
    inbox::forget(d);
}

/// A workspace's `PrSummary` changed (git's poller): update the share's
/// metadata and post PR activity.
pub async fn on_pr_changed(d: &Arc<Daemon>, ws_id: &str) {
    share::on_pr_changed(d, ws_id);
}

/// An uplink `team` event that is not an `org.*` kind (cloud's uplink
/// router), or `{"type":"gap"}` after lost events.
pub fn on_uplink_event(d: &Arc<Daemon>, data: Value) {
    inbox::on_uplink_event(d, data);
}

/// A workspace was archived or deleted (lifecycle): end its share.
pub async fn on_workspace_archived(d: &Arc<Daemon>, ws_id: &str) {
    share::on_workspace_archived(d, ws_id).await;
}

/// A client's focus changed (`client.focus`, chat): presence. A
/// `workspace_id` of `share:<shareId>` means a teammate's shared workspace
/// is on screen.
pub async fn on_focus_changed(d: &Arc<Daemon>, workspace_id: Option<&str>, active: bool) {
    d.m4.team.presence.focus(workspace_id, active);
}

// ---- shared helpers ------------------------------------------------------------------

/// The signed-in user and the team org a call is about (`given`, else the
/// active org). Errors: signed out → `UNAUTHENTICATED`; a personal org →
/// `INVALID_STATE` `kind: "personalOrg"`.
pub(crate) async fn team_org(d: &Arc<Daemon>, given: Option<&str>) -> ApiResult<(String, String)> {
    let s = d.settings().await?;
    let account = match (&s.account, d.cloud.is_signed_in()) {
        (Some(a), true) => a.clone(),
        _ => return Err(ApiError::unauthenticated("not signed in to Multiplex")),
    };
    let org = given
        .map(str::to_owned)
        .or(s.m3.active_org_id.clone())
        .filter(|o| !o.is_empty());
    match org {
        Some(o) if o != account.user_id => Ok((account.user_id, o)),
        _ => Err(ApiError::kinded(
            mx_proto::ErrorReason::InvalidState,
            "personalOrg",
            "a personal organization has no team; switch to a team organization",
        )),
    }
}

/// The active team org, when signed in and it is not personal.
pub(crate) fn active_team_org(d: &Daemon) -> Option<(String, String)> {
    if !d.cloud.is_signed_in() {
        return None;
    }
    let s = d.store.read(|r| r.get_settings()).ok()?;
    let account = s.account?;
    let org = s.m3.active_org_id.filter(|o| !o.is_empty())?;
    (org != account.user_id).then_some((account.user_id, org))
}

/// Env override for tests (milliseconds); `default` otherwise.
pub(crate) fn env_ms(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Small typed cache helpers over internal settings keys (`cache.team.*`).
pub(crate) fn cache_put<T: serde::Serialize>(d: &Daemon, key: &str, v: &T) {
    if let Ok(json) = serde_json::to_string(v) {
        let key = key.to_owned();
        let _ = d.store.write(move |w| w.put_internal(&key, &json));
    }
}

pub(crate) fn cache_get<T: serde::de::DeserializeOwned>(d: &Daemon, key: &str) -> Option<T> {
    let raw = d.store.read(|r| r.get_internal(key)).ok()??;
    serde_json::from_str(&raw).ok()
}

/// Keys of the team caches.
pub(crate) mod keys {
    pub fn presence(org: &str) -> String {
        format!("cache.team.presence.{org}")
    }
    /// Per account: another account's inbox never shows offline.
    pub fn notifications(user: &str) -> String {
        format!("cache.team.notifications.{user}")
    }
}
