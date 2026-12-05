//! Cloud workspaces, M4 (protocols §6.4.9; owner: cloudws): the daemon's
//! proxy to the Worker's cloud workspaces (`/v1/cloud/*`, protocols §6.9),
//! through the M3 cloud client (`Cloud::api`).
//!
//! Errors: signed out → `UNAUTHENTICATED`; the experimental flag
//! `cloudWorkspaces` off, or the Worker answering 501 → `INVALID_STATE`
//! `kind: "notEnabled"`; an unknown workspace or one in an org the user is
//! not a member of → `NOT_FOUND`; the Worker's 409 codes become `kind`s
//! (`ARCHIVED` → `archived`, `CONTAINERS_UNAVAILABLE` →
//! `containersUnavailable`, `INVALID_STATE` → `invalidState`); a non-https
//! `repoUrl` or an empty `task`/`text` → -32602. A workspace whose container
//! could not start is still created: `cloudws.create` answers it with
//! `state: "failed"` and `failure.code: "CONTAINERS_UNAVAILABLE"`.
//! `cloudws.changes` reads the patches the Worker keeps of each container
//! run (relative to the remote; they outlive the container).
//! `cloudws.items` follows the Worker's `hasMore` (up to `MAX_ITEM_PAGES`
//! pages per call), so a long transcript arrives in one answer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use mx_proto::ErrorReason;
use mx_proto::chat::ChatItem;
use mx_proto::local::IdParams;
use mx_proto::m4::cloudws::{
    CloudWorkspace, CloudwsChangesResult, CloudwsCreateParams, CloudwsItemsParams,
    CloudwsItemsResult, CloudwsListParams, CloudwsListResult, CloudwsSendParams, CloudwsSendResult,
};
use reqwest::Method;
use serde_json::{Value, json};

use super::{Params, params, to_value};

/// Worker pages (≤ 500 items each) one `cloudws.items` call reads at most.
pub const MAX_ITEM_PAGES: usize = 10;
use crate::daemon::Daemon;
use crate::error::{ApiError, ApiResult};
use crate::hub::Client;

/// Cloudws's daemon-wide state: the session id of each workspace seen, so
/// `cloudws.items {id}` reads the session without a second request.
#[derive(Default)]
pub struct State {
    sessions: Mutex<HashMap<String, String>>,
}

impl State {
    fn remember(&self, ws: &CloudWorkspace) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(ws.id.clone(), ws.session_id.clone());
    }

    fn session_of(&self, id: &str) -> Option<String> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }
}

pub async fn dispatch(
    d: &Arc<Daemon>,
    _client: &Arc<Client>,
    method: &str,
    p: &Params,
) -> Option<ApiResult<Value>> {
    if !mx_proto::m4::cloudws::METHODS.contains(&method) {
        return None;
    }
    Some(handle(d, method, p).await)
}

async fn handle(d: &Arc<Daemon>, method: &str, p: &Params) -> ApiResult<Value> {
    match method {
        "cloudws.list" => {
            let p: CloudwsListParams = params(p)?;
            enabled(d).await?;
            let path = match &p.org_id {
                Some(org) => format!("/v1/cloud/workspaces?orgId={}", seg(org)),
                None => "/v1/cloud/workspaces".to_owned(),
            };
            let v = call(d, Method::GET, &path, None).await?;
            let workspaces: Vec<CloudWorkspace> = v
                .get("workspaces")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|w| decode_workspace(w).ok()).collect())
                .unwrap_or_default();
            for ws in &workspaces {
                d.m4.cloudws.remember(ws);
            }
            to_value(CloudwsListResult { workspaces })
        }
        "cloudws.create" => {
            let p: CloudwsCreateParams = params(p)?;
            validate_create(&p)?;
            enabled(d).await?;
            let mut body =
                json!({"repoUrl": p.repo_url.trim(), "branch": p.branch.trim(), "task": p.task});
            if let Some(org) = &p.org_id {
                body["orgId"] = json!(org);
            }
            if let Some(model) = p.model.as_deref().filter(|m| !m.trim().is_empty()) {
                body["model"] = json!(model.trim());
            }
            let v = call(d, Method::POST, "/v1/cloud/workspaces", Some(body)).await?;
            workspace_result(d, &v)
        }
        "cloudws.get" => {
            let p: IdParams = params(p)?;
            require_id(&p.id)?;
            enabled(d).await?;
            let v = call(
                d,
                Method::GET,
                &format!("/v1/cloud/workspaces/{}", seg(&p.id)),
                None,
            )
            .await?;
            workspace_result(d, &v)
        }
        "cloudws.items" => {
            let p: CloudwsItemsParams = params(p)?;
            require_id(&p.id)?;
            enabled(d).await?;
            let session = match d.m4.cloudws.session_of(&p.id) {
                Some(s) => s,
                None => {
                    let v = call(
                        d,
                        Method::GET,
                        &format!("/v1/cloud/workspaces/{}", seg(&p.id)),
                        None,
                    )
                    .await?;
                    let ws = decode_workspace(v.get("workspace").unwrap_or(&Value::Null))?;
                    d.m4.cloudws.remember(&ws);
                    ws.session_id
                }
            };
            let after = p.after.unwrap_or(0);
            let mut result: Option<CloudwsItemsResult> = None;
            let mut cursor = after;
            for _ in 0..MAX_ITEM_PAGES {
                let v = call(
                    d,
                    Method::GET,
                    &format!("/v1/cloud/sessions/{}/items?after={cursor}", seg(&session)),
                    None,
                )
                .await?;
                let more = v.get("hasMore").and_then(Value::as_bool).unwrap_or(false);
                let page = decode_items(&v);
                // A cursor from elsewhere (the revision went down) or no
                // progress: stop here and let the caller start over.
                let progressed = page.revision > cursor;
                cursor = page.revision;
                result = Some(match result.take() {
                    None => page,
                    Some(acc) => merge_pages(acc, page),
                });
                if !more || !progressed {
                    break;
                }
            }
            to_value(result.unwrap_or(CloudwsItemsResult {
                items: Vec::new(),
                revision: after,
                status: None,
                checkout: None,
                changes: None,
            }))
        }
        "cloudws.send" => {
            let p: CloudwsSendParams = params(p)?;
            require_id(&p.id)?;
            if p.text.trim().is_empty() {
                return Err(ApiError::invalid_params("text must not be empty"));
            }
            enabled(d).await?;
            let mode = p.mode.unwrap_or_default();
            let v = call(
                d,
                Method::POST,
                &format!("/v1/cloud/workspaces/{}/messages", seg(&p.id)),
                Some(json!({"text": p.text, "mode": mode})),
            )
            .await?;
            let message_id = v
                .get("messageId")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::internal("the cloud sent an unexpected message reply"))?;
            to_value(CloudwsSendResult {
                message_id: message_id.to_owned(),
            })
        }
        "cloudws.changes" => {
            let p: IdParams = params(p)?;
            require_id(&p.id)?;
            enabled(d).await?;
            let v = call(
                d,
                Method::GET,
                &format!("/v1/cloud/workspaces/{}/changes", seg(&p.id)),
                None,
            )
            .await?;
            let r: CloudwsChangesResult = serde_json::from_value(v).map_err(|e| {
                ApiError::internal(format!("the cloud sent unexpected changes: {e}"))
            })?;
            to_value(r)
        }
        "cloudws.sleep" | "cloudws.wake" | "cloudws.archive" => {
            let p: IdParams = params(p)?;
            require_id(&p.id)?;
            enabled(d).await?;
            let action = method.trim_start_matches("cloudws.");
            let v = call(
                d,
                Method::POST,
                &format!("/v1/cloud/workspaces/{}/{action}", seg(&p.id)),
                Some(json!({})),
            )
            .await?;
            workspace_result(d, &v)
        }
        _ => Err(ApiError::new(
            ErrorReason::Internal,
            format!("unrouted method {method}"),
        )),
    }
}

/// Signed in and the experimental flag on.
async fn enabled(d: &Arc<Daemon>) -> ApiResult<()> {
    if !d.cloud.is_signed_in() {
        return Err(ApiError::unauthenticated("not signed in to Multiplex"));
    }
    if !d
        .settings()
        .await?
        .m3
        .experiment(mx_proto::entities::experimental::CLOUD_WORKSPACES)
    {
        return Err(not_enabled(
            "cloud workspaces are experimental; turn them on in Settings › Experimental",
        ));
    }
    Ok(())
}

fn not_enabled(message: &str) -> ApiError {
    ApiError::kinded(ErrorReason::InvalidState, "notEnabled", message)
}

/// `Cloud::api`, with the Worker's 501 (cloud workspaces off on that
/// server) as `kind: "notEnabled"`.
async fn call(
    d: &Arc<Daemon>,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> ApiResult<Value> {
    d.cloud
        .api(method, path, body)
        .await
        .map_err(map_cloud_error)
}

/// `Cloud::api` reports statuses it has no mapping for as `INTERNAL`
/// "the Multiplex cloud failed (HTTP <status>): …".
pub fn map_cloud_error(e: ApiError) -> ApiError {
    if e.is(ErrorReason::Internal) && e.kind().is_none() && e.message().contains("(HTTP 501)") {
        return not_enabled("cloud workspaces are not enabled on this server");
    }
    e
}

fn workspace_result(d: &Arc<Daemon>, v: &Value) -> ApiResult<Value> {
    let ws = decode_workspace(v.get("workspace").unwrap_or(&Value::Null))?;
    d.m4.cloudws.remember(&ws);
    to_value(ws)
}

fn decode_workspace(v: &Value) -> ApiResult<CloudWorkspace> {
    serde_json::from_value(v.clone())
        .map_err(|e| ApiError::internal(format!("the cloud sent an unexpected workspace: {e}")))
}

/// Items one by one: an item this daemon can't read is skipped rather than
/// failing the page.
pub fn decode_items(v: &Value) -> CloudwsItemsResult {
    let items: Vec<ChatItem> = v
        .get("items")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|i| serde_json::from_value(i.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    let revision = v.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let status = v
        .get("status")
        .and_then(|s| serde_json::from_value(s.clone()).ok());
    let checkout = v
        .get("checkout")
        .and_then(|c| serde_json::from_value(c.clone()).ok());
    let changes = v
        .get("changes")
        .and_then(|c| serde_json::from_value(c.clone()).ok());
    CloudwsItemsResult {
        items,
        revision,
        status,
        checkout,
        changes,
    }
}

/// Two consecutive pages as one: items upserted by id (first-seen order,
/// newest content), the later page's cursor, status and checkout.
pub fn merge_pages(mut acc: CloudwsItemsResult, next: CloudwsItemsResult) -> CloudwsItemsResult {
    for item in next.items {
        match acc.items.iter().position(|i| i.id() == item.id()) {
            Some(i) => acc.items[i] = item,
            None => acc.items.push(item),
        }
    }
    acc.revision = next.revision;
    acc.status = next.status.or(acc.status);
    acc.checkout = next.checkout.or(acc.checkout);
    acc.changes = next.changes.or(acc.changes);
    acc
}

fn require_id(id: &str) -> ApiResult<()> {
    if id.trim().is_empty() {
        return Err(ApiError::invalid_params("id must not be empty"));
    }
    Ok(())
}

/// The local checks of `cloudws.create` (the Worker checks the rest).
pub fn validate_create(p: &CloudwsCreateParams) -> ApiResult<()> {
    let https = url::Url::parse(p.repo_url.trim())
        .ok()
        .filter(|u| u.scheme() == "https" && u.host_str().is_some_and(|h| !h.is_empty()));
    if https.is_none() {
        return Err(ApiError::invalid_params(
            "repoUrl must be an https URL (cloud workspaces clone over https)",
        ));
    }
    if p.task.trim().is_empty() {
        return Err(ApiError::invalid_params("task must not be empty"));
    }
    if p.branch.trim().is_empty() {
        return Err(ApiError::invalid_params("branch must not be empty"));
    }
    Ok(())
}

fn seg(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

/// `cloudWorkspaces`, always: `hello.features` is computed once per
/// connection, and a feature that appeared only while signed in would stay
/// hidden after a sign-in until the app reconnects. The methods answer
/// `UNAUTHENTICATED` while signed out, and the app shows cloud workspaces
/// only with an account and the experimental flag.
pub fn features(_d: &Daemon) -> Vec<&'static str> {
    mx_proto::features::m4::CLOUDWS.to_vec()
}

pub fn start(_d: &Arc<Daemon>) {}

pub async fn shutdown(_d: &Arc<Daemon>) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(repo: &str, task: &str) -> CloudwsCreateParams {
        CloudwsCreateParams {
            repo_url: repo.into(),
            branch: "main".into(),
            task: task.into(),
            org_id: None,
            model: None,
        }
    }

    #[test]
    fn create_needs_https_and_a_task() {
        assert!(validate_create(&create("https://github.com/a/b.git", "go")).is_ok());
        for bad in [
            "http://github.com/a/b.git",
            "git@github.com:a/b.git",
            "ssh://git@github.com/a/b",
            "https://",
            "",
        ] {
            let e = validate_create(&create(bad, "go")).unwrap_err();
            assert_eq!(e.0.code, -32602, "{bad}");
        }
        assert_eq!(
            validate_create(&create("https://x.y/a", "  "))
                .unwrap_err()
                .0
                .code,
            -32602
        );
    }

    #[test]
    fn a_501_is_not_enabled() {
        let e = map_cloud_error(ApiError::internal(
            "the Multiplex cloud failed (HTTP 501): Cloud workspaces are not enabled on this server.",
        ));
        assert_eq!(e.kind(), Some("notEnabled"));
        let other = map_cloud_error(ApiError::internal(
            "the Multiplex cloud failed (HTTP 500): x",
        ));
        assert_eq!(other.kind(), None);
    }

    #[test]
    fn items_decode_one_by_one() {
        let r = decode_items(&json!({"items": [
            {"kind": "assistant", "id": "a", "ts": 1, "text": "hi"},
            {"kind": "assistant", "id": "broken"},
            {"kind": "user", "id": "u", "ts": 2, "text": "go", "delivery": "sent"}
        ], "revision": 7, "hasMore": false, "status": "working"}));
        assert_eq!(r.revision, 7);
        assert_eq!(r.status, Some(mx_proto::entities::SessionStatus::Working));
        assert_eq!(r.items.len(), 2);
        assert_eq!(r.checkout, None);
        let r = decode_items(&json!({"items": [], "revision": 1,
            "checkout": {"dirty": true, "unpushedCommits": 2}}));
        assert_eq!(
            r.checkout,
            Some(mx_proto::m4::cloudws::CloudCheckout {
                dirty: true,
                unpushed_commits: 2
            })
        );
    }

    #[test]
    fn pages_merge_by_id() {
        let a = decode_items(&json!({"items": [
            {"kind": "assistant", "id": "a", "ts": 1, "text": "one"},
            {"kind": "assistant", "id": "b", "ts": 2, "text": "two"}
        ], "revision": 2, "status": "working"}));
        let b = decode_items(&json!({"items": [
            {"kind": "assistant", "id": "a", "ts": 1, "text": "one, edited"},
            {"kind": "assistant", "id": "c", "ts": 3, "text": "three"}
        ], "revision": 4, "status": "idle"}));
        let m = merge_pages(a, b);
        let ids: Vec<&str> = m.items.iter().map(|i| i.id()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(m.revision, 4);
        assert_eq!(m.status, Some(mx_proto::entities::SessionStatus::Idle));
        let first = serde_json::to_value(&m.items[0]).unwrap();
        assert_eq!(first["text"], "one, edited");
    }
}
