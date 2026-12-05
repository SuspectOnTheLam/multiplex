//! Workspace sharing (protocols §6.4.6 "Rules: Sharing"): one `team_shares`
//! row per shared local workspace; the owner's daemon uploads a transcript
//! snapshot (the items of every open chat, gzipped, ≤ 5 MiB and ≤ 16 MiB
//! uncompressed; older turns are dropped first and `truncated` is set) on
//! share and after every turn end (debounced 10 s), keeps the share's
//! title/branch/PR/status current, and posts activity for watchers (needs
//! input, PR opened or merged, status changed). Viewers never inflate a
//! snapshot past the same 16 MiB.
//!
//! Nothing is lost while offline or across a restart: a workspace whose
//! upload is due stays in `cache.team.dirty` until a snapshot goes up, a
//! share ended while the cloud was out of reach stays in
//! `cache.team.revokes` until the Worker confirms, and [`maintain`] (from
//! the presence loop) retries both and pushes title and status changes.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use mx_proto::InteractionKind;
use mx_proto::chat::InteractionStatus;
use mx_proto::chat::{ChatItem, NoticeLevel};
use mx_proto::entities::{PrState, Workspace};
use mx_proto::local::WorkspaceIdParams;
use mx_proto::m3::shared::WorkspaceStatusLabel;
use mx_proto::m4::team::*;
use mx_proto::rpc::Empty;
use mx_proto::{EventBody, Topic};
use mx_store::Queries;
use mx_store::m4::team_shares::{self, TeamShare};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{cache_get, cache_put, net, team_org};
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};

/// Snapshot cap (gzipped bytes); `MULTIPLEX_TEAM_SNAPSHOT_MAX_BYTES` in tests.
fn max_bytes() -> usize {
    super::env_ms("MULTIPLEX_TEAM_SNAPSHOT_MAX_BYTES", 5 * 1024 * 1024) as usize
}

/// Uncompressed snapshot cap: the Worker refuses snapshots that inflate past
/// 16 MiB, owners never produce one, and viewers never inflate more than
/// this (a teammate's gzip bomb stops here instead of costing gigabytes);
/// `MULTIPLEX_TEAM_SNAPSHOT_MAX_INFLATED_BYTES` in tests.
pub fn max_inflated_bytes() -> usize {
    super::env_ms(
        "MULTIPLEX_TEAM_SNAPSHOT_MAX_INFLATED_BYTES",
        16 * 1024 * 1024,
    ) as usize
}

/// Turn-end debounce (10 s; `MULTIPLEX_TEAM_SNAPSHOT_DEBOUNCE_MS` in tests).
fn debounce() -> Duration {
    Duration::from_millis(super::env_ms("MULTIPLEX_TEAM_SNAPSHOT_DEBOUNCE_MS", 10_000))
}

/// How often [`maintain`] retries uploads and revokes and checks titles
/// (15 s; `MULTIPLEX_TEAM_MAINTAIN_MS` in tests).
fn maintain_every() -> Duration {
    Duration::from_millis(super::env_ms("MULTIPLEX_TEAM_MAINTAIN_MS", 15_000))
}

#[derive(Default)]
pub struct ShareState {
    /// Workspace id → generation of its pending debounced upload.
    pending: Mutex<HashMap<String, u64>>,
    /// Interaction ids that already posted `needsInput` (this run).
    asked: Mutex<HashSet<String>>,
    /// Serializes read-modify-write of the persisted lists.
    lists: Mutex<()>,
    /// When [`maintain`] last ran.
    last_maintain: Mutex<Option<Instant>>,
    /// [`maintain`] is running.
    maintaining: std::sync::atomic::AtomicBool,
}

const DIRTY: &str = "cache.team.dirty";
const REVOKES: &str = "cache.team.revokes";

fn meta_key(ws_id: &str) -> String {
    format!("cache.team.meta.{ws_id}")
}

/// Adds (`add`) or removes `v` in the persisted string list `key`.
fn list_set(d: &Daemon, key: &str, v: &str, add: bool) {
    let _g =
        d.m4.team
            .shares
            .lists
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    let mut list: Vec<String> = cache_get(d, key).unwrap_or_default();
    let had = list.iter().any(|x| x == v);
    if add && !had {
        list.push(v.to_owned());
    } else if !add && had {
        list.retain(|x| x != v);
    } else {
        return;
    }
    cache_put(d, key, &list);
}

fn list_get(d: &Daemon, key: &str) -> Vec<String> {
    let _g =
        d.m4.team
            .shares
            .lists
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    cache_get(d, key).unwrap_or_default()
}

fn forget_workspace(d: &Daemon, ws_id: &str) {
    d.m4.team
        .shares
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(ws_id);
    list_set(d, DIRTY, ws_id, false);
    let key = meta_key(ws_id);
    let _ = d.store.write(move |w| w.delete_internal(&key));
}

/// The snapshot document stored in R2.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub items: Vec<ChatItem>,
    #[serde(default)]
    pub truncated: bool,
}

// ---- methods -------------------------------------------------------------------------

/// `team.share {workspaceId, access, userIds?}`.
pub async fn share(d: &Arc<Daemon>, p: TeamShareParams) -> ApiResult<SharedWorkspace> {
    let (user, org) = team_org(d, None).await?;
    let wid = p.workspace_id.clone();
    let ws = d
        .store
        .read_async(move |r| r.find_workspace(&wid))
        .await?
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", p.workspace_id)))?;
    if ws.archived_at.is_some() {
        return Err(ApiError::kinded(
            mx_proto::ErrorReason::InvalidState,
            "archived",
            "an archived workspace can't be shared",
        ));
    }
    let user_ids: Vec<String> = p
        .user_ids
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter(|u| *u != user)
        .collect();
    if p.access == ShareAccess::Users && user_ids.is_empty() {
        return Err(ApiError::invalid_params(
            "choose at least one person to share with",
        ));
    }
    // A share of the same workspace id made from another device stays its
    // owner's.
    let device = d.cloud.device_id();
    let listed: TeamSharedResult = net::json(
        d,
        Method::GET,
        &format!("/v1/orgs/{}/shared-workspaces", net::enc(&org)),
        None,
    )
    .await?;
    if listed
        .workspaces
        .iter()
        .any(|s| s.mine && s.workspace_id == ws.id && Some(&s.device_id) != device.as_ref())
    {
        return Err(ApiError::kinded(
            mx_proto::ErrorReason::InvalidState,
            "notOwner",
            "this workspace is shared from another device",
        ));
    }
    // Shared with another org before (the active org changed): end that one.
    let wid = ws.id.clone();
    let old = d
        .store
        .read_async(move |r| team_shares::get(r, &wid))
        .await?;
    if let Some(old) = old.filter(|o| o.org_id != org) {
        list_set(d, REVOKES, &old.share_id, true);
        revoke(d, &old.share_id).await;
    }
    let meta = share_meta(&ws);
    let mut body = json!({
        "workspaceId": ws.id,
        "title": meta["title"],
        "data": meta["data"],
        "access": p.access,
    });
    if p.access == ShareAccess::Users {
        body["userIds"] = json!(user_ids);
    }
    let shared: SharedWorkspace = net::json(
        d,
        Method::POST,
        &format!("/v1/orgs/{}/shared-workspaces", net::enc(&org)),
        Some(body),
    )
    .await?;
    // Sharing again revives the share: an old pending revoke must not end it.
    list_set(d, REVOKES, &shared.id, false);
    cache_put(d, &meta_key(&ws.id), &meta);
    let row = TeamShare {
        workspace_id: ws.id.clone(),
        share_id: shared.id.clone(),
        org_id: org.clone(),
        access: match p.access {
            ShareAccess::Org => "org",
            ShareAccess::Users => "users",
        }
        .to_owned(),
        snapshot_at: shared.snapshot_at,
    };
    d.store
        .write_async(move |w| team_shares::upsert(w, &row))
        .await?;
    remember_pr(d, &ws);
    // The first snapshot goes up right away.
    let (d2, wid) = (d.clone(), ws.id.clone());
    let h = tokio::spawn(async move {
        if let Err(e) = upload(&d2, &wid).await {
            tracing::warn!("team: snapshot upload for {wid} failed: {e}");
        }
    });
    d.m4.team.track(h);
    d.hub.publish(
        Topic::Team,
        EventBody::Shared {
            org_id: org,
            share_id: Some(shared.id.clone()),
        },
    );
    Ok(shared)
}

/// `team.unshare {workspaceId}`.
pub async fn unshare(d: &Arc<Daemon>, p: WorkspaceIdParams) -> ApiResult<Empty> {
    if !d.cloud.is_signed_in() {
        return Err(ApiError::unauthenticated("not signed in to Multiplex"));
    }
    let wid = p.workspace_id.clone();
    let row = d
        .store
        .read_async(move |r| team_shares::get(r, &wid))
        .await?
        .ok_or_else(|| {
            ApiError::not_found(format!("workspace {} is not shared", p.workspace_id))
        })?;
    let r = net::raw(
        d,
        Method::DELETE,
        &format!("/v1/shared-workspaces/{}", net::enc(&row.share_id)),
        None,
    )
    .await?;
    // Already gone in the cloud (revoked elsewhere) is fine.
    if !(200..300).contains(&r.status) && r.status != 404 {
        return Err(net::map_reply_error(&r));
    }
    let wid = row.workspace_id.clone();
    d.store
        .write_async(move |w| team_shares::delete(w, &wid))
        .await?;
    forget_workspace(d, &row.workspace_id);
    d.hub.publish(
        Topic::Team,
        EventBody::Shared {
            org_id: row.org_id,
            share_id: Some(row.share_id),
        },
    );
    Ok(Empty {})
}

/// `team.shared {orgId?}`: mine and the ones visible to me.
pub async fn shared(d: &Arc<Daemon>, p: TeamOrgParams) -> ApiResult<TeamSharedResult> {
    let (_, org) = team_org(d, p.org_id.as_deref()).await?;
    net::json(
        d,
        Method::GET,
        &format!("/v1/orgs/{}/shared-workspaces", net::enc(&org)),
        None,
    )
    .await
}

/// `team.sharedItems {shareId}`.
pub async fn shared_items(d: &Arc<Daemon>, p: ShareIdParams) -> ApiResult<TeamSharedItemsResult> {
    if !d.cloud.is_signed_in() {
        return Err(ApiError::unauthenticated("not signed in to Multiplex"));
    }
    let r = net::raw(
        d,
        Method::GET,
        &format!("/v1/shared-workspaces/{}/snapshot", net::enc(&p.share_id)),
        None,
    )
    .await?;
    if r.status == 404 && r.error_code().as_deref() == Some("SNAPSHOT_NOT_FOUND") {
        return Ok(TeamSharedItemsResult {
            items: Vec::new(),
            snapshot_at: 0,
            truncated: false,
        });
    }
    if !(200..300).contains(&r.status) {
        return Err(net::map_reply_error(&r));
    }
    let snapshot_at = r
        .headers
        .get("x-snapshot-at")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let doc = decode_snapshot(&r.body)
        .map_err(|e| ApiError::internal(format!("the shared transcript could not be read: {e}")))?;
    Ok(TeamSharedItemsResult {
        items: doc.items,
        snapshot_at,
        truncated: doc.truncated,
    })
}

// ---- hooks ---------------------------------------------------------------------------

fn row_of(d: &Daemon, ws_id: &str) -> Option<TeamShare> {
    d.store.read(|r| team_shares::get(r, ws_id)).ok().flatten()
}

/// Turn end: debounced snapshot upload.
pub fn on_turn_ended(d: &Arc<Daemon>, ws_id: &str, _session_id: &str) {
    if row_of(d, ws_id).is_none() {
        return;
    }
    schedule_upload(d, ws_id);
}

/// A chat of a shared workspace raised a permission request, a question or
/// a plan review: watchers hear about it once per interaction.
pub fn on_needs_input(
    d: &Arc<Daemon>,
    ws_id: &str,
    session_id: &str,
    interaction_id: &str,
    kind: InteractionKind,
) {
    let Some(row) = row_of(d, ws_id) else {
        return;
    };
    {
        let mut asked =
            d.m4.team
                .shares
                .asked
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        if asked.len() > 4096 {
            asked.clear();
        }
        if !asked.insert(interaction_id.to_owned()) {
            return;
        }
    }
    let title = d
        .store
        .read(|r| r.find_session(session_id))
        .ok()
        .flatten()
        .map(|s| s.title.trim().to_owned())
        .unwrap_or_default();
    let text = needs_input_text(&title, kind);
    let d2 = d.clone();
    let h = tokio::spawn(async move {
        if let Err(e) = post_activity(&d2, &row.share_id, "needsInput", &text).await {
            tracing::warn!("team: needsInput activity failed: {e}");
        }
    });
    d.m4.team.track(h);
}

/// "“Fix login” needs permission".
pub fn needs_input_text(chat_title: &str, kind: InteractionKind) -> String {
    let what = match kind {
        InteractionKind::Permission => "needs permission",
        InteractionKind::Question => "has a question",
        InteractionKind::Plan => "has a plan to review",
    };
    if chat_title.is_empty() {
        format!("A chat {what}")
    } else {
        format!("“{chat_title}” {what}")
    }
}

fn schedule_upload(d: &Arc<Daemon>, ws_id: &str) {
    // Persisted first: an upload cut short (offline, quit) is retried.
    list_set(d, DIRTY, ws_id, true);
    let generation = {
        let mut p =
            d.m4.team
                .shares
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        let g = p.get(ws_id).copied().unwrap_or(0) + 1;
        p.insert(ws_id.to_owned(), g);
        g
    };
    let (d2, wid) = (d.clone(), ws_id.to_owned());
    let h = tokio::spawn(async move {
        tokio::time::sleep(debounce()).await;
        let current = {
            let mut p = d2
                .m4
                .team
                .shares
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if p.get(&wid) == Some(&generation) {
                p.remove(&wid);
                true
            } else {
                false
            }
        };
        if current && let Err(e) = upload(&d2, &wid).await {
            tracing::warn!("team: snapshot upload for {wid} failed: {e}");
        }
    });
    d.m4.team.track(h);
}

/// The PR changed: refresh the share's metadata; post PR activity.
pub fn on_pr_changed(d: &Arc<Daemon>, ws_id: &str) {
    let Some(row) = row_of(d, ws_id) else {
        return;
    };
    let d2 = d.clone();
    let wid = ws_id.to_owned();
    let h = tokio::spawn(async move {
        let Some(ws) = d2.store.read(|r| r.find_workspace(&wid)).ok().flatten() else {
            return;
        };
        // The PR's own activity says it; no separate status line.
        sync_meta(&d2, &row, &ws, false).await;
        if let Some((kind, text)) = pr_activity(d2.as_ref(), &ws) {
            let _ = post_activity(&d2, &row.share_id, kind, &text).await;
        }
    });
    d.m4.team.track(h);
}

/// Archived or deleted: forget the share here and end it in the cloud. The
/// end is remembered until the Worker confirms it (offline, quit).
pub async fn on_workspace_archived(d: &Arc<Daemon>, ws_id: &str) {
    let Some(row) = row_of(d, ws_id) else {
        return;
    };
    list_set(d, REVOKES, &row.share_id, true);
    let wid = ws_id.to_owned();
    let _ = d
        .store
        .write_async(move |w| team_shares::delete(w, &wid))
        .await;
    forget_workspace(d, ws_id);
    d.hub.publish(
        Topic::Team,
        EventBody::Shared {
            org_id: row.org_id.clone(),
            share_id: Some(row.share_id.clone()),
        },
    );
    let d2 = d.clone();
    let h = tokio::spawn(async move {
        revoke(&d2, &row.share_id).await;
    });
    d.m4.team.track(h);
}

/// Ends a share in the cloud; forgets the pending revoke once the Worker
/// answered for good (2xx, or a 4xx such as 404 for one already gone).
/// Returns whether it is settled.
async fn revoke(d: &Arc<Daemon>, share_id: &str) -> bool {
    let r = net::raw(
        d,
        Method::DELETE,
        &format!("/v1/shared-workspaces/{}", net::enc(share_id)),
        None,
    )
    .await;
    let settled = match r {
        Ok(r) => {
            (200..300).contains(&r.status)
                || (400..500).contains(&r.status) && !matches!(r.status, 401 | 408 | 429)
        }
        Err(_) => false,
    };
    if settled {
        list_set(d, REVOKES, share_id, false);
    }
    settled
}

/// Retries what is owed to the cloud (pending revokes, due snapshots) and
/// pushes title and status changes. Called by the presence loop every few
/// seconds; runs at most every [`maintain_every`] unless `force`d (an
/// uplink reconnect).
pub async fn maintain(d: &Arc<Daemon>, force: bool) {
    use std::sync::atomic::Ordering;
    if !d.cloud.is_signed_in() {
        return;
    }
    {
        let mut last =
            d.m4.team
                .shares
                .last_maintain
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        if !force && last.is_some_and(|t| t.elapsed() < maintain_every()) {
            return;
        }
        *last = Some(Instant::now());
    }
    let s = &d.m4.team.shares;
    if s.maintaining.swap(true, Ordering::SeqCst) {
        return;
    }
    for id in list_get(d, REVOKES) {
        if !revoke(d, &id).await {
            break; // still offline: try again next time
        }
    }
    let rows = d
        .store
        .read(|r| team_shares::list(r, None))
        .unwrap_or_default();
    let shared: HashSet<&str> = rows.iter().map(|r| r.workspace_id.as_str()).collect();
    for ws_id in list_get(d, DIRTY) {
        if !shared.contains(ws_id.as_str()) {
            list_set(d, DIRTY, &ws_id, false);
            continue;
        }
        let waiting = s
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&ws_id);
        if !waiting && let Err(e) = upload(d, &ws_id).await {
            tracing::debug!("team: snapshot retry for {ws_id} failed: {e}");
            break;
        }
    }
    for row in &rows {
        let wid = row.workspace_id.clone();
        if let Some(ws) = d.store.read(|r| r.find_workspace(&wid)).ok().flatten() {
            sync_meta(d, row, &ws, true).await;
        }
    }
    s.maintaining.store(false, Ordering::SeqCst);
}

/// Shutdown: uploads the snapshots still waiting on their debounce (short
/// timeout; what does not make it stays due for the next start).
pub async fn flush(d: &Arc<Daemon>) {
    let due: Vec<String> = {
        let mut p =
            d.m4.team
                .shares
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
        p.drain().map(|(k, _)| k).collect()
    };
    if due.is_empty() {
        return;
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        for ws_id in due {
            let _ = upload(d, &ws_id).await;
        }
    })
    .await;
}

// ---- snapshot ------------------------------------------------------------------------

/// Builds and uploads the workspace's snapshot; records `snapshot_at`.
pub async fn upload(d: &Arc<Daemon>, ws_id: &str) -> ApiResult<()> {
    let Some(row) = row_of(d, ws_id) else {
        return Ok(());
    };
    let wid = ws_id.to_owned();
    let gz = tokio::task::spawn_blocking({
        let d = d.clone();
        move || build_snapshot(&d, &wid)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;
    let r = net::raw(
        d,
        Method::PUT,
        &format!("/v1/shared-workspaces/{}/snapshot", net::enc(&row.share_id)),
        Some((gz, "application/gzip")),
    )
    .await?;
    if r.status == 404 {
        // Revoked elsewhere: this workspace is no longer shared.
        let wid = ws_id.to_owned();
        d.store
            .write_async(move |w| team_shares::delete(w, &wid))
            .await?;
        forget_workspace(d, ws_id);
        d.hub.publish(
            Topic::Team,
            EventBody::Shared {
                org_id: row.org_id,
                share_id: Some(row.share_id),
            },
        );
        return Ok(());
    }
    if !(200..300).contains(&r.status) {
        return Err(net::map_reply_error(&r));
    }
    list_set(d, DIRTY, ws_id, false);
    let at = serde_json::from_slice::<Value>(&r.body)
        .ok()
        .and_then(|v| v.get("snapshotAt").and_then(Value::as_i64))
        .unwrap_or_else(now_ms);
    let wid = ws_id.to_owned();
    d.store
        .write_async(move |w| team_shares::set_snapshot_at(w, &wid, at))
        .await?;
    // The title and status may have changed since they were last sent.
    let wid = ws_id.to_owned();
    if let Some(ws) = d.store.read(|r| r.find_workspace(&wid)).ok().flatten() {
        sync_meta(d, &row, &ws, true).await;
    }
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The gzipped snapshot of a workspace's open chats.
pub fn build_snapshot(d: &Daemon, ws_id: &str) -> ApiResult<Vec<u8>> {
    let (ws, chats) = d.store.read(|r| {
        let ws = r.get_workspace(ws_id)?;
        let mut ids = ws.open_session_ids.clone();
        if ids.is_empty() {
            ids = r
                .list_sessions(Some(ws_id))?
                .into_iter()
                .filter(|s| s.closed_at.is_none())
                .map(|s| s.id)
                .collect();
        }
        let mut chats = Vec::new();
        for id in ids {
            let Some(s) = r.find_session(&id)? else {
                continue;
            };
            let items = r.session_items(&id)?;
            chats.push((s.title, items));
        }
        Ok((ws, chats))
    })?;
    let _ = ws;
    let (doc, _) = fit_snapshot(&chats, max_bytes());
    gzip(&serde_json::to_vec(&doc)?)
}

/// Splits a chat's items into turns (each ending with its `turn` item);
/// thinking and pending requests are not shared.
fn turns(items: &[ChatItem]) -> Vec<Vec<ChatItem>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for it in items {
        // Thinking is private; a pending request can only be answered on
        // the owner's Mac (watchers get `needsInput` activity instead).
        if matches!(
            it,
            ChatItem::Thinking { .. }
                | ChatItem::Interaction {
                    status: InteractionStatus::Pending,
                    ..
                }
        ) {
            continue;
        }
        let end = matches!(it, ChatItem::Turn { .. });
        cur.push(it.clone());
        if end {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Composes the snapshot of `chats` (title, items) that fits `cap` gzipped
/// bytes and [`max_inflated_bytes`] uncompressed, dropping the oldest turns
/// first. Returns it and its gzip size.
pub fn fit_snapshot(chats: &[(String, Vec<ChatItem>)], cap: usize) -> (Snapshot, usize) {
    fit_snapshot_within(chats, cap, max_inflated_bytes())
}

/// [`fit_snapshot`] with an explicit uncompressed cap `raw_cap`.
pub fn fit_snapshot_within(
    chats: &[(String, Vec<ChatItem>)],
    cap: usize,
    raw_cap: usize,
) -> (Snapshot, usize) {
    let per_chat: Vec<Vec<Vec<ChatItem>>> = chats.iter().map(|(_, items)| turns(items)).collect();
    // Every turn (chat index, turn index, start ts), oldest first.
    let mut order: Vec<(usize, usize, i64)> = per_chat
        .iter()
        .enumerate()
        .flat_map(|(c, ts)| {
            ts.iter()
                .enumerate()
                .map(move |(t, items)| (c, t, items.first().map(ChatItem::ts).unwrap_or(0)))
        })
        .collect();
    order.sort_by_key(|&(_, _, ts)| ts);
    let mut dropped = 0usize;
    loop {
        let skip: std::collections::HashSet<(usize, usize)> =
            order[..dropped].iter().map(|&(c, t, _)| (c, t)).collect();
        let mut items = Vec::new();
        for (c, (title, _)) in chats.iter().enumerate() {
            if chats.len() > 1 {
                items.push(ChatItem::Notice {
                    id: format!("share-chat-{c}"),
                    ts: per_chat[c]
                        .first()
                        .and_then(|t| t.first())
                        .map(ChatItem::ts)
                        .unwrap_or(0),
                    level: NoticeLevel::Info,
                    title: format!("Chat: {title}"),
                    text: None,
                });
            }
            for (t, turn) in per_chat[c].iter().enumerate() {
                if !skip.contains(&(c, t)) {
                    items.extend(turn.iter().cloned());
                }
            }
        }
        let doc = Snapshot {
            items,
            truncated: dropped > 0,
        };
        let size = serde_json::to_vec(&doc)
            .ok()
            .filter(|b| b.len() <= raw_cap)
            .and_then(|b| gzip(&b).ok())
            .map(|g| g.len())
            .unwrap_or(usize::MAX);
        if size <= cap || dropped >= order.len() {
            return (doc, size);
        }
        // Drop about a tenth of what is left (at least one turn) per pass.
        dropped += ((order.len() - dropped) / 10).max(1);
        dropped = dropped.min(order.len());
    }
}

pub fn gzip(bytes: &[u8]) -> ApiResult<Vec<u8>> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(bytes)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    enc.finish().map_err(|e| ApiError::internal(e.to_string()))
}

/// Reads a snapshot (gzip, or plain JSON), refusing one that is larger than
/// [`max_inflated_bytes`] uncompressed.
pub fn decode_snapshot(bytes: &[u8]) -> Result<Snapshot, String> {
    decode_snapshot_within(bytes, max_inflated_bytes())
}

/// [`decode_snapshot`] with an explicit uncompressed cap: inflation stops
/// one byte past `cap`, so at most `cap + 1` bytes are ever held.
pub fn decode_snapshot_within(bytes: &[u8], cap: usize) -> Result<Snapshot, String> {
    let too_large = || {
        format!(
            "it is larger than {} MiB uncompressed",
            cap.div_ceil(1024 * 1024)
        )
    };
    let inflated;
    let plain: &[u8] = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        GzDecoder::new(bytes)
            .take(cap as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|e| e.to_string())?;
        inflated = out;
        &inflated
    } else {
        bytes
    };
    if plain.len() > cap {
        return Err(too_large());
    }
    serde_json::from_slice(plain).map_err(|e| e.to_string())
}

// ---- metadata and activity -----------------------------------------------------------

/// `s` with control characters as spaces, cut to `max` UTF-16 units (the
/// Worker counts JavaScript string length and refuses control characters).
pub fn clean_text(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut units = 0;
    for c in s.chars() {
        let c = if c.is_control() { ' ' } else { c };
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

/// The share's title: the workspace title, else its branch (≤ 200 UTF-16
/// units, never empty).
pub fn share_title(ws: &Workspace) -> String {
    for t in [ws.title.as_str(), ws.branch.as_str()] {
        let t = clean_text(t.trim(), 200);
        let t = t.trim();
        if !t.is_empty() {
            return t.to_owned();
        }
    }
    "Workspace".to_owned()
}

/// `{branch, pr?, status}` of a workspace.
pub fn share_data(ws: &Workspace) -> Value {
    let mut v = json!({"branch": clean_text(&ws.branch, 255), "status": status_of(ws)});
    if let Some(pr) = &ws.pr {
        v["pr"] = serde_json::to_value(pr).unwrap_or(Value::Null);
    }
    v
}

/// `{title, data}` as sent to the Worker (and cached to see changes).
fn share_meta(ws: &Workspace) -> Value {
    json!({"title": share_title(ws), "data": share_data(ws)})
}

/// PATCHes the share's title and data when they differ from what was last
/// sent. A manual status change also posts activity when `announce`.
async fn sync_meta(d: &Arc<Daemon>, row: &TeamShare, ws: &Workspace, announce: bool) {
    let meta = share_meta(ws);
    let key = meta_key(&ws.id);
    let prev: Option<Value> = cache_get(d, &key);
    if prev.as_ref() == Some(&meta) {
        return;
    }
    let r = net::raw(
        d,
        Method::PATCH,
        &format!("/v1/shared-workspaces/{}", net::enc(&row.share_id)),
        Some((meta.to_string().into_bytes(), "application/json")),
    )
    .await;
    if !matches!(&r, Ok(r) if (200..300).contains(&r.status)) {
        return; // retried by `maintain`
    }
    cache_put(d, &key, &meta);
    let before = prev.as_ref().map(|p| &p["data"]["status"]);
    if announce
        && let Some(status) = ws.status
        && before.is_some_and(|b| *b != meta["data"]["status"])
    {
        let text = format!("Status changed to {}", status_label(status));
        let _ = post_activity(d, &row.share_id, "statusChanged", &text).await;
    }
}

fn status_label(s: WorkspaceStatusLabel) -> &'static str {
    match s {
        WorkspaceStatusLabel::Backlog => "Backlog",
        WorkspaceStatusLabel::InProgress => "In progress",
        WorkspaceStatusLabel::InReview => "In review",
        WorkspaceStatusLabel::Done => "Done",
        WorkspaceStatusLabel::Canceled => "Canceled",
    }
}

/// The manual status, else one derived from the PR.
fn status_of(ws: &Workspace) -> WorkspaceStatusLabel {
    if let Some(s) = ws.status {
        return s;
    }
    match ws.pr.as_ref().map(|p| p.state) {
        Some(PrState::Merged) => WorkspaceStatusLabel::Done,
        Some(PrState::Closed) => WorkspaceStatusLabel::Canceled,
        Some(PrState::Open | PrState::Draft) => WorkspaceStatusLabel::InReview,
        None => WorkspaceStatusLabel::InProgress,
    }
}

fn pr_key(ws_id: &str) -> String {
    format!("cache.team.pr.{ws_id}")
}

fn pr_state_name(ws: &Workspace) -> Option<String> {
    ws.pr.as_ref().map(|p| {
        serde_json::to_value(p.state)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    })
}

/// Records the PR state at share time (no activity for an existing PR).
fn remember_pr(d: &Daemon, ws: &Workspace) {
    cache_put(d, &pr_key(&ws.id), &pr_state_name(ws));
}

/// The activity a PR change deserves: opened or merged (once each).
fn pr_activity(d: &Daemon, ws: &Workspace) -> Option<(&'static str, String)> {
    let prev: Option<String> = cache_get::<Option<String>>(d, &pr_key(&ws.id)).flatten();
    let now = pr_state_name(ws);
    cache_put(d, &pr_key(&ws.id), &now);
    pr_transition(prev.as_deref(), ws.pr.as_ref())
}

/// The activity for a PR going from state `prev` (as remembered) to `pr`.
pub fn pr_transition(
    prev: Option<&str>,
    pr: Option<&mx_proto::entities::PrSummary>,
) -> Option<(&'static str, String)> {
    let pr = pr?;
    let was_open = matches!(prev, Some("open" | "draft"));
    match pr.state {
        PrState::Open | PrState::Draft if !was_open && prev != Some("merged") => Some((
            "prOpened",
            format!("Opened PR #{}: {}", pr.number, pr.title),
        )),
        PrState::Merged if prev != Some("merged") => Some((
            "prMerged",
            format!("Merged PR #{}: {}", pr.number, pr.title),
        )),
        _ => None,
    }
}

async fn post_activity(d: &Arc<Daemon>, share_id: &str, kind: &str, text: &str) -> ApiResult<()> {
    let text: String = text.chars().take(500).collect();
    let _: Value = net::json(
        d,
        Method::POST,
        &format!("/v1/shared-workspaces/{}/activity", net::enc(share_id)),
        Some(json!({"kind": kind, "text": text})),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &str, ts: i64, text: &str) -> ChatItem {
        ChatItem::User {
            id: id.into(),
            ts,
            text: text.into(),
            delivery: mx_proto::UserDelivery::Sent,
            attachments: None,
            origin: None,
        }
    }

    fn turn(id: &str, ts: i64) -> ChatItem {
        serde_json::from_value(json!({
            "kind": "turn", "id": id, "ts": ts, "index": 1, "outcome": "success",
            "startCheckpoint": "a", "endCheckpoint": "b",
            "stats": {"additions": 0, "deletions": 0, "files": 0}, "durationMs": 1
        }))
        .unwrap()
    }

    fn noise(n: usize, seed: u64) -> String {
        // Hard to compress: a simple LCG over letters.
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (b'a' + ((x >> 33) % 26) as u8) as char
            })
            .collect()
    }

    #[test]
    fn titles_fit_the_worker_rules() {
        assert_eq!(clean_text("a\tb\nc", 10), "a b c");
        // 😀 is two UTF-16 units: 199 + 2 > 200.
        let long = format!("{}😀x", "a".repeat(199));
        assert_eq!(clean_text(&long, 200), "a".repeat(199));
        assert_eq!(clean_text("héllo", 3), "hél");
        assert_eq!(
            needs_input_text("Fix login", InteractionKind::Permission),
            "“Fix login” needs permission"
        );
        assert_eq!(
            needs_input_text("", InteractionKind::Question),
            "A chat has a question"
        );
    }

    #[test]
    fn pr_activity_once_per_state_change() {
        let pr = |state: &str| -> mx_proto::entities::PrSummary {
            serde_json::from_value(json!({
                "number": 7, "url": "https://x/7", "title": "Pricing", "state": state,
                "checks": "none",
                "mergeable": "unknown", "updatedAt": 1
            }))
            .unwrap()
        };
        let open = pr("open");
        let merged = pr("merged");
        assert_eq!(
            pr_transition(None, Some(&open)),
            Some(("prOpened", "Opened PR #7: Pricing".to_owned()))
        );
        assert_eq!(pr_transition(Some("open"), Some(&open)), None);
        assert_eq!(pr_transition(Some("draft"), Some(&open)), None);
        assert_eq!(
            pr_transition(Some("open"), Some(&merged)).map(|a| a.0),
            Some("prMerged")
        );
        assert_eq!(pr_transition(Some("merged"), Some(&merged)), None);
        assert_eq!(pr_transition(Some("merged"), Some(&open)), None);
        assert_eq!(pr_transition(Some("open"), None), None);
    }

    #[test]
    fn pending_requests_are_not_shared() {
        let pending: ChatItem = serde_json::from_value(json!({
            "kind": "interaction", "id": "i1", "ts": 2, "status": "pending",
            "interaction": {"type": "plan", "plan": "x", "planPath": "p"}
        }))
        .unwrap();
        let chats = vec![("A".to_owned(), vec![user("a1", 1, "x"), pending])];
        let (doc, _) = fit_snapshot(&chats, 1 << 20);
        assert_eq!(doc.items.len(), 1);
    }

    #[test]
    fn keeps_everything_under_the_cap() {
        let chats = vec![(
            "One".to_owned(),
            vec![
                user("u1", 1, "hi"),
                turn("t1", 2),
                user("u2", 3, "again"),
                turn("t2", 4),
            ],
        )];
        let (doc, _) = fit_snapshot(&chats, 1 << 20);
        assert!(!doc.truncated);
        assert_eq!(doc.items.len(), 4);
    }

    #[test]
    fn drops_oldest_turns_first_and_marks_truncated() {
        let mut items = Vec::new();
        for i in 0..20 {
            items.push(user(&format!("u{i}"), i * 10, &noise(2000, i as u64)));
            items.push(turn(&format!("t{i}"), i * 10 + 1));
        }
        let chats = vec![("One".to_owned(), items)];
        let (doc, size) = fit_snapshot(&chats, 12_000);
        assert!(doc.truncated);
        assert!(size <= 12_000, "size {size}");
        // The newest turn is kept, the oldest is gone.
        assert!(doc.items.iter().any(|i| i.id() == "u19"));
        assert!(!doc.items.iter().any(|i| i.id() == "u0"));
    }

    #[test]
    fn several_chats_get_headers_and_thinking_is_dropped() {
        let think: ChatItem =
            serde_json::from_value(json!({"kind": "thinking", "id": "th", "ts": 1, "text": "hmm"}))
                .unwrap();
        let chats = vec![
            ("A".to_owned(), vec![user("a1", 1, "x"), think]),
            ("B".to_owned(), vec![user("b1", 2, "y")]),
        ];
        let (doc, _) = fit_snapshot(&chats, 1 << 20);
        let ids: Vec<&str> = doc.items.iter().map(ChatItem::id).collect();
        assert_eq!(ids, vec!["share-chat-0", "a1", "share-chat-1", "b1"]);
        let gz = gzip(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert_eq!(decode_snapshot(&gz).unwrap().items.len(), 4);
    }

    #[test]
    fn decoding_stops_at_the_inflated_cap() {
        // A tiny gzip that inflates to far more than the cap.
        let mut padded = br#"{"items":[],"truncated":false,"pad":""#.to_vec();
        padded.extend(std::iter::repeat_n(b'x', 4 << 20));
        padded.extend(br#""}"#);
        let bomb = gzip(&padded).unwrap();
        assert!(bomb.len() < 64 * 1024, "gzip is {} bytes", bomb.len());
        let err = decode_snapshot_within(&bomb, 1 << 20).unwrap_err();
        assert!(err.contains("larger than 1 MiB"), "{err}");
        // Plain JSON over the cap is refused too; under it, both decode.
        assert!(decode_snapshot_within(&padded, 1 << 20).is_err());
        assert!(decode_snapshot_within(&bomb, 8 << 20).is_ok());
        assert!(decode_snapshot_within(&padded, 8 << 20).is_ok());
    }

    #[test]
    fn owners_keep_snapshots_under_the_inflated_cap() {
        // Highly compressible turns: the gzip cap alone would keep them all.
        let mut items = Vec::new();
        for i in 0..20 {
            items.push(user(&format!("u{i}"), i * 10, &"y".repeat(10_000)));
            items.push(turn(&format!("t{i}"), i * 10 + 1));
        }
        let chats = vec![("One".to_owned(), items)];
        let (all, _) = fit_snapshot_within(&chats, 1 << 20, 1 << 30);
        assert!(!all.truncated);
        let (doc, _) = fit_snapshot_within(&chats, 1 << 20, 50_000);
        assert!(doc.truncated);
        assert!(serde_json::to_vec(&doc).unwrap().len() <= 50_000);
        assert!(doc.items.iter().any(|i| i.id() == "u19"));
        assert!(
            decode_snapshot_within(&gzip(&serde_json::to_vec(&doc).unwrap()).unwrap(), 50_000)
                .is_ok()
        );
    }
}
