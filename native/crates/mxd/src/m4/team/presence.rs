//! Presence (protocols §6.4.6 "Rules: Presence"): while signed in to a team
//! org with `presenceSharing` on and an app connected, the daemon sends a
//! heartbeat every 60 s and whenever the state (app active/idle) or the
//! shared workspace on screen changes. Turning sharing off, signing out
//! (`on_sign_out`, before the tokens go) or quitting sends `offline` once.
//! "An app connected" means a client subscribed to `team`. `team.presence` answers from the cache
//! with `stale: true` while the cloud can't be reached.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mx_proto::m4::team::{PresenceEntry, TeamOrgParams, TeamPresenceResult};
use mx_proto::{EventBody, Topic};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::{cache_get, cache_put, keys, net, team_org};
use crate::daemon::Daemon;
use crate::error::ApiResult;
use mx_store::Queries;

/// A heartbeat as sent (what decides "changed").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beat {
    pub org_id: String,
    pub state: &'static str,
    pub device_name: String,
    pub share_id: Option<String>,
}

#[derive(Default)]
struct Inner {
    app_active: bool,
    focus: Option<String>,
    focus_known: bool,
    last: Option<Beat>,
    last_at: Option<Instant>,
    retry_after: Option<Instant>,
    /// Signing out: send nothing until then.
    held_until: Option<Instant>,
}

#[derive(Default)]
pub struct PresenceState {
    inner: Mutex<Inner>,
    wake: Notify,
}

impl PresenceState {
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Sends nothing for a while (signing out: the tokens are about to go).
    pub fn hold(&self) {
        let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        i.held_until = Some(Instant::now() + Duration::from_secs(15));
    }

    /// `client.focus` (latest report wins).
    pub fn focus(&self, workspace_id: Option<&str>, active: bool) {
        {
            let mut i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            i.app_active = active;
            i.focus = workspace_id.map(str::to_owned);
            i.focus_known = true;
        }
        self.wake();
    }

    fn snapshot(&self) -> (bool, Option<String>, bool) {
        let i = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (i.app_active, i.focus.clone(), i.focus_known)
    }
}

/// The heartbeat interval (60 s; `MULTIPLEX_TEAM_HEARTBEAT_MS` in tests).
fn interval() -> Duration {
    Duration::from_millis(super::env_ms("MULTIPLEX_TEAM_HEARTBEAT_MS", 60_000))
}

/// How often the loop re-checks settings and focus without sending.
const CHECK_EVERY: Duration = Duration::from_secs(5);
const RETRY_AFTER: Duration = Duration::from_secs(30);

pub fn spawn_loop(d: &Arc<Daemon>) -> JoinHandle<()> {
    let weak = Arc::downgrade(d);
    tokio::spawn(async move {
        loop {
            let Some(d) = weak.upgrade() else { return };
            tick(&d).await;
            // Owed snapshots, revokes and title changes (throttled inside).
            let d2 = d.clone();
            d.m4.team.track(tokio::spawn(async move {
                super::share::maintain(&d2, false).await;
            }));
            let wake = async { d.m4.team.presence.wake.notified().await };
            tokio::select! {
                _ = tokio::time::sleep(CHECK_EVERY) => {}
                _ = wake => {}
            }
        }
    })
}

/// What we should be sending now (`None`: nothing, i.e. offline).
fn desired(d: &Daemon) -> Option<Beat> {
    let (_, org) = super::active_team_org(d)?;
    let s = d.store.read(|r| r.get_settings()).ok()?;
    if !s.m4.presence_sharing {
        return None;
    }
    // No app on screen (the app subscribes to `team`; a CLI or a remote
    // client alone does not make you present). Integration tests' clients
    // stand in for the app.
    use mx_proto::local::ClientKind;
    if !d
        .hub
        .has_subscribers_of_kind(&Topic::Team, &[ClientKind::App, ClientKind::Test])
    {
        return None;
    }
    let (active, focus, known) = d.m4.team.presence.snapshot();
    let share_id = focus.and_then(|f| match f.strip_prefix("share:") {
        Some(id) if !id.is_empty() => Some(id.to_owned()),
        Some(_) => None,
        None => d
            .store
            .read(|r| mx_store::m4::team_shares::get(r, &f))
            .ok()
            .flatten()
            .filter(|row| row.org_id == org)
            .map(|row| row.share_id),
    });
    Some(Beat {
        org_id: org,
        // Before the first `client.focus` an app that is connected counts
        // as active.
        state: if active || !known { "active" } else { "idle" },
        device_name: crate::cloud::device_name(),
        share_id,
    })
}

async fn tick(d: &Arc<Daemon>) {
    let want = desired(d);
    let (last, last_at, retry_after, held) = {
        let i =
            d.m4.team
                .presence
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        (
            i.last.clone(),
            i.last_at,
            i.retry_after,
            i.held_until.is_some_and(|t| Instant::now() < t),
        )
    };
    if held {
        return;
    }
    if retry_after.is_some_and(|t| Instant::now() < t) && want == last {
        return;
    }
    match (want, last) {
        (Some(b), Some(l)) if b == l && last_at.is_some_and(|t| t.elapsed() < interval()) => {}
        (Some(b), last) => {
            // Leaving another org: say so there first.
            if let Some(l) = last.filter(|l| l.org_id != b.org_id) {
                let _ = send(d, &l.org_id, "offline", None, &l.device_name).await;
            }
            match send(d, &b.org_id, b.state, b.share_id.as_deref(), &b.device_name).await {
                Ok(()) => set_last(d, Some(b)),
                Err(_) => set_retry(d),
            }
        }
        (None, Some(l)) => {
            let _ = send(d, &l.org_id, "offline", None, &l.device_name).await;
            set_last(d, None);
        }
        (None, None) => {}
    }
}

fn set_last(d: &Daemon, b: Option<Beat>) {
    let mut i =
        d.m4.team
            .presence
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    i.last = b;
    i.last_at = Some(Instant::now());
    i.retry_after = None;
}

fn set_retry(d: &Daemon) {
    let mut i =
        d.m4.team
            .presence
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    i.retry_after = Some(Instant::now() + RETRY_AFTER);
}

#[derive(Deserialize)]
struct Members {
    members: Vec<PresenceEntry>,
}

/// `POST /v1/orgs/:id/presence`; caches and publishes the roster it answers.
async fn send(
    d: &Arc<Daemon>,
    org: &str,
    state: &str,
    share_id: Option<&str>,
    device_name: &str,
) -> ApiResult<()> {
    let mut body = json!({"state": state, "deviceName": device_name});
    if let Some(s) = share_id {
        body["shareId"] = json!(s);
    }
    let r: Members = net::json(
        d,
        Method::POST,
        &format!("/v1/orgs/{}/presence", net::enc(org)),
        Some(body),
    )
    .await?;
    store_roster(d, org, r.members);
    Ok(())
}

/// Caches a roster and publishes it on the local `team` topic.
pub fn store_roster(d: &Daemon, org: &str, members: Vec<PresenceEntry>) {
    cache_put(d, &keys::presence(org), &members);
    d.hub.publish(
        Topic::Team,
        EventBody::Presence {
            org_id: org.to_owned(),
            members,
        },
    );
}

/// Sends `offline` for the last org we reported to (shutdown).
pub async fn go_offline(d: &Arc<Daemon>) {
    let last =
        d.m4.team
            .presence
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last
            .take();
    if let Some(l) = last {
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            send(d, &l.org_id, "offline", None, &l.device_name),
        )
        .await;
    }
}

/// `team.presence {orgId?}`.
pub async fn get(d: &Arc<Daemon>, p: TeamOrgParams) -> ApiResult<TeamPresenceResult> {
    let (_, org) = team_org(d, p.org_id.as_deref()).await?;
    let path = format!("/v1/orgs/{}/presence", net::enc(&org));
    match net::json::<Members>(d, Method::GET, &path, None).await {
        Ok(m) => {
            cache_put(d, &keys::presence(&org), &m.members);
            Ok(TeamPresenceResult {
                members: m.members,
                stale: None,
            })
        }
        Err(e) if net::is_offline(&e) => {
            match cache_get::<Vec<PresenceEntry>>(d, &keys::presence(&org)) {
                Some(members) => Ok(TeamPresenceResult {
                    members,
                    stale: Some(true),
                }),
                None => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}
