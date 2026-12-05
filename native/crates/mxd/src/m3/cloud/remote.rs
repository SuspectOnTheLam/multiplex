//! `remote.workspaces` (protocols §5.4.7): the workspaces other devices of
//! this account pushed, grouped by device. Read-only; built from the pulled
//! sync entities in `cloud-state.json` and the device names of `/v1/me`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use mx_proto::local::AccountDevice;
use mx_proto::m3::cloud::{RemoteDevice, RemoteWorkspace, RemoteWorkspacesResult};
use mx_proto::{SessionStatus, WorkspaceState};
use serde_json::Value;

use crate::daemon::Daemon;
use crate::error::ApiResult;

/// How old the device names may be.
const ME_MAX_AGE: Duration = Duration::from_secs(60);
/// A running Mac renews its access token (stamping `lastSeenAt`) at least
/// every 15 minutes while it works; a device unseen this long is asleep or
/// offline, and the session state it last pushed is no longer news.
pub const STALE_AFTER_MS: i64 = 60 * 60 * 1000;

pub async fn workspaces(d: &Arc<Daemon>) -> ApiResult<RemoteWorkspacesResult> {
    if !d.cloud.is_signed_in() {
        return Ok(RemoteWorkspacesResult {
            devices: Vec::new(),
        });
    }
    let entities = d.cloud.remote_snapshot();
    let own = d.cloud.device_id();
    let devices = d
        .cloud
        .me_cached(ME_MAX_AGE)
        .await
        .map(|me| me.devices)
        .unwrap_or_default();
    Ok(RemoteWorkspacesResult {
        devices: group(&entities, own.as_deref(), &devices, crate::now_ms()),
    })
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// Groups pulled `Change`s by the device that pushed them, leaving out this
/// device, entities with no device (pushed before M3), revoked devices,
/// archived workspaces and deleted entities. Devices are ordered by their
/// newest workspace; workspaces newest first. A device last seen more than
/// [`STALE_AFTER_MS`] before `now_ms` shows no session status: what it
/// pushed before going to sleep (say, "working") is stale.
pub fn group(
    entities: &[Value],
    own_device: Option<&str>,
    devices: &[AccountDevice],
    now_ms: i64,
) -> Vec<RemoteDevice> {
    let data = |c: &Value| c.get("data").cloned().unwrap_or(Value::Null);
    let mut repos: HashMap<&str, String> = HashMap::new();
    // workspace id → the most urgent status of its sessions.
    let mut sessions: HashMap<String, SessionStatus> = HashMap::new();
    for c in entities {
        if c.get("deleted").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let d = data(c);
        match s(c, "entity") {
            Some("repo") => {
                if let (Some(id), Some(name)) = (s(c, "id"), s(&d, "name")) {
                    repos.insert(id, name.to_owned());
                }
            }
            Some("session") => {
                let (Some(ws), Some(status)) = (
                    s(&d, "workspaceId"),
                    d.get("status")
                        .and_then(|v| serde_json::from_value::<SessionStatus>(v.clone()).ok()),
                ) else {
                    continue;
                };
                let e = sessions.entry(ws.to_owned()).or_insert(status);
                if urgency(status) > urgency(*e) {
                    *e = status;
                }
            }
            _ => {}
        }
    }
    let known: HashMap<&str, &AccountDevice> = devices.iter().map(|d| (d.id.as_str(), d)).collect();
    let mut by_device: BTreeMap<String, Vec<RemoteWorkspace>> = BTreeMap::new();
    for c in entities {
        if s(c, "entity") != Some("workspace")
            || c.get("deleted").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let Some(device) = s(c, "deviceId") else {
            continue;
        };
        if Some(device) == own_device {
            continue;
        }
        // A device the account no longer lists was revoked or signed out;
        // when `/v1/me` was unavailable (no list), show everything.
        if !devices.is_empty() && !known.contains_key(device) {
            continue;
        }
        let stale = known
            .get(device)
            .and_then(|d| d.last_seen_at)
            .is_some_and(|seen| now_ms - seen > STALE_AFTER_MS);
        let d = data(c);
        let Some(id) = s(c, "id") else { continue };
        let state = d
            .get("state")
            .and_then(|v| serde_json::from_value::<WorkspaceState>(v.clone()).ok())
            .unwrap_or(WorkspaceState::Ready);
        if state == WorkspaceState::Archived {
            continue;
        }
        let repo_name = s(&d, "repoId")
            .and_then(|r| repos.get(r).cloned())
            .unwrap_or_default();
        let ws = RemoteWorkspace {
            id: id.to_owned(),
            short_id: d.get("shortId").and_then(Value::as_u64).filter(|n| *n > 0),
            title: s(&d, "title").unwrap_or_default().to_owned(),
            repo_name,
            branch: s(&d, "branch").unwrap_or_default().to_owned(),
            state,
            status: d
                .get("status")
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
            stats: d
                .get("stats")
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
            pr_url: s(&d, "prUrl").map(str::to_owned),
            pr: d
                .get("pr")
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
            session_status: if stale {
                None
            } else {
                sessions.get(id).copied()
            },
            updated_at: d.get("updatedAt").and_then(Value::as_i64).unwrap_or(0),
        };
        by_device.entry(device.to_owned()).or_default().push(ws);
    }
    let mut out: Vec<RemoteDevice> = by_device
        .into_iter()
        .map(|(device_id, mut workspaces)| {
            workspaces.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
            let info = known.get(device_id.as_str());
            RemoteDevice {
                name: info
                    .map(|d| d.name.clone())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| "Another device".to_owned()),
                last_seen_at: info.and_then(|d| d.last_seen_at),
                device_id,
                workspaces,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        let newest = |d: &RemoteDevice| d.workspaces.first().map(|w| w.updated_at).unwrap_or(0);
        newest(b)
            .cmp(&newest(a))
            .then(a.name.cmp(&b.name))
            .then(a.device_id.cmp(&b.device_id))
    });
    out
}

/// Which session status to show for a workspace with several sessions.
fn urgency(s: SessionStatus) -> u8 {
    match s {
        SessionStatus::NeedsPermission
        | SessionStatus::NeedsAnswer
        | SessionStatus::NeedsPlanReview => 4,
        SessionStatus::Error => 3,
        SessionStatus::Working | SessionStatus::Cancelling => 2,
        SessionStatus::Idle => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dev(id: &str, name: &str) -> AccountDevice {
        AccountDevice {
            id: id.into(),
            name: name.into(),
            created_at: 1,
            last_seen_at: Some(50),
            current: false,
        }
    }

    #[test]
    fn groups_other_devices() {
        let e = vec![
            json!({"entity": "repo", "id": "r1", "revision": 1, "deviceId": "laptop", "data": {"name": "app"}}),
            json!({"entity": "workspace", "id": "w1", "revision": 1, "deviceId": "laptop", "data": {
                "repoId": "r1", "title": "Fix login", "branch": "fix-login", "state": "ready",
                "shortId": 4, "status": "inReview", "stats": {"files": 2, "additions": 5, "deletions": 1},
                "prUrl": "https://github.com/o/r/pull/9", "updatedAt": 30}}),
            json!({"entity": "workspace", "id": "w2", "revision": 1, "deviceId": "laptop", "data": {
                "repoId": "r1", "title": "Older", "branch": "b", "state": "ready", "updatedAt": 10}}),
            json!({"entity": "workspace", "id": "w3", "revision": 1, "deviceId": "laptop", "data": {
                "title": "Gone", "branch": "g", "state": "archived", "updatedAt": 99}}),
            json!({"entity": "workspace", "id": "w4", "revision": 1, "deviceId": "me", "data": {
                "title": "Mine", "branch": "m", "state": "ready", "updatedAt": 99}}),
            json!({"entity": "workspace", "id": "w5", "revision": 1, "data": {
                "title": "No device (M2)", "branch": "x", "state": "ready", "updatedAt": 99}}),
            json!({"entity": "workspace", "id": "w6", "revision": 1, "deviceId": "studio", "data": {
                "title": "Studio work", "branch": "s", "state": "ready", "updatedAt": 40}}),
            json!({"entity": "workspace", "id": "w7", "revision": 1, "deviceId": "revoked", "data": {
                "title": "Old Mac", "branch": "o", "state": "ready", "updatedAt": 40}}),
            json!({"entity": "session", "id": "s1", "revision": 1, "deviceId": "laptop", "data": {
                "workspaceId": "w1", "status": "working"}}),
            json!({"entity": "session", "id": "s2", "revision": 1, "deviceId": "laptop", "data": {
                "workspaceId": "w1", "status": "needsPermission"}}),
            json!({"entity": "workspace", "id": "w8", "revision": 2, "deviceId": "laptop", "deleted": true}),
        ];
        let devices = [
            dev("laptop", "Laptop"),
            dev("studio", ""),
            dev("me", "This Mac"),
        ];
        let g = group(&e, Some("me"), &devices, 60);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].device_id, "studio");
        assert_eq!(g[0].name, "Another device", "empty names get a fallback");
        assert_eq!(g[1].name, "Laptop");
        assert_eq!(g[1].last_seen_at, Some(50));
        let ids: Vec<&str> = g[1].workspaces.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["w1", "w2"]);
        let w1 = &g[1].workspaces[0];
        assert_eq!(w1.repo_name, "app");
        assert_eq!(w1.short_id, Some(4));
        assert_eq!(w1.stats.unwrap().additions, 5);
        assert_eq!(w1.session_status, Some(SessionStatus::NeedsPermission));
        assert_eq!(w1.pr_url.as_deref(), Some("https://github.com/o/r/pull/9"));
        assert!(w1.status.is_some());
        // Without a device list (offline), unknown devices still show.
        let g = group(&e, Some("me"), &[], 60);
        assert_eq!(g.len(), 3);
        assert!(g.iter().all(|d| d.name == "Another device"));
        // A device asleep for hours shows no session status.
        let later = 50 + STALE_AFTER_MS + 1;
        let g = group(&e, Some("me"), &devices, later);
        assert_eq!(g[1].workspaces[0].session_status, None);
        assert_eq!(g[1].workspaces[0].id, "w1");
    }
}
