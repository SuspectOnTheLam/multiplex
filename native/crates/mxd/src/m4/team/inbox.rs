//! Team notifications, comments, watching and pokes, and the uplink `team`
//! events (protocols §6.4.6). A notification that arrives on the uplink is
//! re-published on the local `team` topic and, when the matching
//! `Settings.teamNotifications` toggle is on, as a `notify` event
//! (`teamPoke`, `teamMention`, `teamActivity`).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use mx_proto::m4::team::*;
use mx_proto::rpc::Empty;
use mx_proto::{EventBody, NotifyReason, Topic};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{cache_get, cache_put, keys, net, presence, team_org};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use mx_store::Queries;

#[derive(Default)]
pub struct InboxState {
    /// Notification ids already turned into `notify` events (uplink
    /// replays after a reconnect must not notify twice), for one account.
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    user: Option<String>,
    ids: HashSet<String>,
}

impl InboxState {
    /// Runs `f` on the seen ids of `user` (cleared when the account changed).
    fn seen<R>(&self, user: &str, f: impl FnOnce(&mut HashSet<String>) -> R) -> R {
        let mut s = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if s.user.as_deref() != Some(user) {
            s.user = Some(user.to_owned());
            s.ids.clear();
        }
        f(&mut s.ids)
    }
}

/// Signed out: forget which notifications were seen.
pub fn forget(d: &Daemon) {
    let mut s =
        d.m4.team
            .inbox
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    s.user = None;
    s.ids.clear();
}

/// The signed-in user's id.
fn me(d: &Daemon) -> ApiResult<String> {
    if !d.cloud.is_signed_in() {
        return Err(ApiError::unauthenticated("not signed in to Multiplex"));
    }
    d.store
        .read(|r| r.get_settings())
        .ok()
        .and_then(|s| s.account)
        .map(|a| a.user_id)
        .ok_or_else(|| ApiError::unauthenticated("not signed in to Multiplex"))
}

/// The notifications cache (first page and unread count).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Cached {
    notifications: Vec<TeamNotification>,
    unread: u32,
}

const CACHE_LIMIT: usize = 100;

fn signed_in(d: &Daemon) -> ApiResult<()> {
    if d.cloud.is_signed_in() {
        Ok(())
    } else {
        Err(ApiError::unauthenticated("not signed in to Multiplex"))
    }
}

// ---- pokes ---------------------------------------------------------------------------

/// `team.poke {userId, message?, shareId?}`.
pub async fn poke(d: &Arc<Daemon>, p: TeamPokeParams) -> ApiResult<Empty> {
    let (user, org) = team_org(d, None).await?;
    let s = d.settings().await?;
    if !s.m3.experiment(mx_proto::entities::experimental::POKES) {
        return Err(ApiError::kinded(
            mx_proto::ErrorReason::InvalidState,
            "pokesOff",
            "pokes are an experimental feature; turn them on in Settings › Experimental",
        ));
    }
    if p.user_id == user {
        return Err(ApiError::invalid_params("you can't poke yourself"));
    }
    let message = p
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| m.chars().take(280).collect::<String>());
    let mut body = json!({"toUserId": p.user_id});
    if let Some(m) = message {
        body["message"] = json!(m);
    }
    if let Some(sh) = &p.share_id {
        body["shareId"] = json!(sh);
    }
    let _: Value = net::json(
        d,
        Method::POST,
        &format!("/v1/orgs/{}/pokes", net::enc(&org)),
        Some(body),
    )
    .await?;
    Ok(Empty {})
}

// ---- watching and comments -----------------------------------------------------------

/// `team.watch {shareId, watching}`.
pub async fn watch(d: &Arc<Daemon>, p: TeamWatchParams) -> ApiResult<SharedWorkspace> {
    signed_in(d)?;
    net::json(
        d,
        if p.watching {
            Method::PUT
        } else {
            Method::DELETE
        },
        &format!("/v1/shared-workspaces/{}/watch", net::enc(&p.share_id)),
        None,
    )
    .await
}

/// `team.comments {shareId}`.
pub async fn comments(d: &Arc<Daemon>, p: ShareIdParams) -> ApiResult<TeamCommentsResult> {
    signed_in(d)?;
    net::json(
        d,
        Method::GET,
        &format!("/v1/shared-workspaces/{}/comments", net::enc(&p.share_id)),
        None,
    )
    .await
}

/// `team.comment {shareId, body}` (≤ 4,000 chars).
pub async fn comment(d: &Arc<Daemon>, p: TeamCommentParams) -> ApiResult<ShareComment> {
    let body = p.body.trim();
    if body.is_empty() {
        return Err(ApiError::invalid_params("the comment is empty"));
    }
    if body.chars().count() > MAX_COMMENT_CHARS {
        return Err(ApiError::invalid_params(format!(
            "comments are limited to {MAX_COMMENT_CHARS} characters"
        )));
    }
    signed_in(d)?;
    net::json(
        d,
        Method::POST,
        &format!("/v1/shared-workspaces/{}/comments", net::enc(&p.share_id)),
        Some(json!({"body": body})),
    )
    .await
}

// ---- notifications -------------------------------------------------------------------

/// `team.notifications {after?, limit?}`; the cached first page with
/// `stale: true` while offline.
pub async fn notifications(
    d: &Arc<Daemon>,
    p: TeamNotificationsParams,
) -> ApiResult<TeamNotificationsResult> {
    let user = me(d)?;
    let key = keys::notifications(&user);
    let limit = p.limit.unwrap_or(50).clamp(1, 100);
    let mut path = format!("/v1/notifications?limit={limit}");
    if let Some(a) = &p.after {
        path.push_str(&format!("&after={}", net::enc(a)));
    }
    match net::json::<TeamNotificationsResult>(d, Method::GET, &path, None).await {
        Ok(r) => {
            if p.after.is_none() {
                cache_put(
                    d,
                    &key,
                    &Cached {
                        notifications: r.notifications.clone(),
                        unread: r.unread,
                    },
                );
            }
            d.m4.team.inbox.seen(&user, |seen| {
                seen.extend(r.notifications.iter().map(|n| n.id.clone()))
            });
            Ok(TeamNotificationsResult { stale: None, ..r })
        }
        Err(e) if net::is_offline(&e) => {
            let c: Cached = cache_get(d, &key).ok_or(e)?;
            let start = match &p.after {
                Some(a) => c
                    .notifications
                    .iter()
                    .position(|n| &n.id == a)
                    .map(|i| i + 1)
                    .unwrap_or(c.notifications.len()),
                None => 0,
            };
            Ok(TeamNotificationsResult {
                notifications: c
                    .notifications
                    .into_iter()
                    .skip(start)
                    .take(limit as usize)
                    .collect(),
                unread: c.unread,
                stale: Some(true),
            })
        }
        Err(e) => Err(e),
    }
}

/// `team.markRead {ids?, all?}`.
pub async fn mark_read(d: &Arc<Daemon>, p: TeamMarkReadParams) -> ApiResult<TeamMarkReadResult> {
    let user = me(d)?;
    let all = p.all.unwrap_or(false);
    let ids = p.ids.clone().unwrap_or_default();
    if !all && ids.is_empty() {
        return Err(ApiError::invalid_params("give ids or all"));
    }
    let body = if all {
        json!({"all": true})
    } else {
        json!({"ids": ids})
    };
    let r: TeamMarkReadResult =
        net::json(d, Method::POST, "/v1/notifications/read", Some(body)).await?;
    // Keep the cache in step.
    let key = keys::notifications(&user);
    if let Some(mut c) = cache_get::<Cached>(d, &key) {
        let now = chrono_ms();
        for n in &mut c.notifications {
            if n.read_at.is_none() && (all || ids.contains(&n.id)) {
                n.read_at = Some(now);
            }
        }
        c.unread = r.unread;
        cache_put(d, &key, &c);
    }
    Ok(r)
}

fn chrono_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---- uplink --------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PresenceEvent {
    org_id: String,
    members: Vec<PresenceEntry>,
}

/// One uplink `team` event (`presence`, `notification`, `shared`,
/// `comments`, or `gap`).
pub fn on_uplink_event(d: &Arc<Daemon>, data: Value) {
    match data.get("type").and_then(Value::as_str) {
        Some("presence") => {
            if let Ok(p) = serde_json::from_value::<PresenceEvent>(data) {
                presence::store_roster(d, &p.org_id, p.members);
            }
        }
        Some("notification") => {
            if let Some(n) = data
                .get("notification")
                .cloned()
                .and_then(|v| serde_json::from_value::<TeamNotification>(v).ok())
            {
                deliver(d, n);
            }
        }
        Some("shared") => {
            if let Some(org) = data.get("orgId").and_then(Value::as_str) {
                d.hub.publish(
                    Topic::Team,
                    EventBody::Shared {
                        org_id: org.to_owned(),
                        share_id: data
                            .get("shareId")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    },
                );
            }
        }
        Some("comments") => {
            if let Some(id) = data.get("shareId").and_then(Value::as_str) {
                d.hub.publish(
                    Topic::Team,
                    EventBody::Comments {
                        share_id: id.to_owned(),
                    },
                );
            }
        }
        Some("gap") => {
            // Lost events: everyone re-reads shares; presence is re-sent.
            if let Some((_, org)) = super::active_team_org(d) {
                d.hub.publish(
                    Topic::Team,
                    EventBody::Shared {
                        org_id: org,
                        share_id: None,
                    },
                );
            }
            d.m4.team.presence.wake();
            // Back online: what is owed to the cloud goes now.
            let d2 = d.clone();
            d.m4.team.track(tokio::spawn(async move {
                super::share::maintain(&d2, true).await;
            }));
        }
        _ => {}
    }
}

/// The `notify` reason of a notification kind under the user's toggles.
pub fn notify_reason(
    kind: TeamNotificationKind,
    prefs: &mx_proto::m4::shared::TeamNotificationPrefs,
) -> Option<NotifyReason> {
    match kind {
        TeamNotificationKind::Poke if prefs.pokes => Some(NotifyReason::TeamPoke),
        TeamNotificationKind::Mention if prefs.mentions => Some(NotifyReason::TeamMention),
        TeamNotificationKind::Comment if prefs.comments => Some(NotifyReason::TeamActivity),
        TeamNotificationKind::Activity | TeamNotificationKind::Share if prefs.watched => {
            Some(NotifyReason::TeamActivity)
        }
        _ => None,
    }
}

/// A new notification: local `team` event, cache, and `notify`.
fn deliver(d: &Arc<Daemon>, n: TeamNotification) {
    let Ok(user) = me(d) else { return };
    let fresh =
        d.m4.team
            .inbox
            .seen(&user, |seen| seen.insert(n.id.clone()));
    if !fresh {
        return;
    }
    let key = keys::notifications(&user);
    let mut c: Cached = cache_get(d, &key).unwrap_or_default();
    if !c.notifications.iter().any(|x| x.id == n.id) {
        c.notifications.insert(0, n.clone());
        c.notifications.truncate(CACHE_LIMIT);
        if n.read_at.is_none() {
            c.unread += 1;
        }
        cache_put(d, &key, &c);
    }
    d.hub.publish(
        Topic::Team,
        EventBody::Notification {
            notification: n.clone(),
        },
    );
    let Ok(s) = d.store.read(|r| r.get_settings()) else {
        return;
    };
    if let Some(reason) = notify_reason(n.kind, &s.m4.team_notifications) {
        // Team notifications have no local workspace: the app opens the
        // share (`share:<id>`) or the inbox (`""`).
        let ws = n
            .share_id
            .as_deref()
            .map(|id| format!("share:{id}"))
            .unwrap_or_default();
        crate::m3::toast::notify(d, &ws, None, reason, n.title.clone(), n.body.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mx_proto::m4::shared::TeamNotificationPrefs;

    #[test]
    fn reasons_follow_the_toggles() {
        let all = TeamNotificationPrefs::default();
        assert_eq!(
            notify_reason(TeamNotificationKind::Poke, &all),
            Some(NotifyReason::TeamPoke)
        );
        assert_eq!(
            notify_reason(TeamNotificationKind::Mention, &all),
            Some(NotifyReason::TeamMention)
        );
        assert_eq!(
            notify_reason(TeamNotificationKind::Comment, &all),
            Some(NotifyReason::TeamActivity)
        );
        let off = TeamNotificationPrefs {
            pokes: false,
            mentions: true,
            watched: false,
            comments: false,
        };
        assert_eq!(notify_reason(TeamNotificationKind::Poke, &off), None);
        assert_eq!(notify_reason(TeamNotificationKind::Activity, &off), None);
        assert_eq!(notify_reason(TeamNotificationKind::Comment, &off), None);
        assert_eq!(notify_reason(TeamNotificationKind::Unknown, &all), None);
    }
}
