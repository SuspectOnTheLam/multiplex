//! M4 cloud workspaces (protocols §6.4.9; owner: cloudws): `cloudws.*`
//! against a fake cloud (no network, no Keychain): list, create, get, items,
//! send, sleep, wake, archive; signed out → `UNAUTHENTICATED`; the flag off
//! or a 501 server → `notEnabled`; a container failure surfaced in
//! `CloudWorkspace.failure`; 409 codes as kinds; validation.

mod common;

use std::sync::{Arc, Mutex};

use common::TestEnv;
use futures_util::{SinkExt, StreamExt};
use mx_proto::ErrorReason;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

// ---- the fake cloud ------------------------------------------------------------------

#[derive(Default)]
struct Cloud {
    /// Answer every cloud workspace route with 501 (the server has them off).
    disabled: bool,
    /// Created workspaces get a container (state `starting`) instead of failing.
    containers: bool,
    workspaces: Vec<Value>,
    /// Session id → items.
    items: Vec<(String, Value)>,
    /// Items per page (0 = all at once), to exercise `hasMore`.
    page_size: usize,
    requests: Vec<(String, String, Value)>,
    next: u64,
}

struct Fake {
    url: String,
    cloud: Arc<Mutex<Cloud>>,
}

impl Fake {
    fn requests(&self, method: &str, prefix: &str) -> Vec<(String, Value)> {
        self.cloud
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(m, p, _)| m == method && p.starts_with(prefix))
            .map(|(_, p, b)| (p.clone(), b.clone()))
            .collect()
    }
}

async fn fake_cloud() -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cloud = Arc::new(Mutex::new(Cloud::default()));
    let c = cloud.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let mut peek = [0u8; 32];
            let n = sock.peek(&mut peek).await.unwrap_or(0);
            if peek[..n].starts_with(b"GET /v1/uplink") {
                tokio::spawn(uplink(sock));
            } else {
                tokio::spawn(http(sock, c.clone()));
            }
        }
    });
    Fake { url, cloud }
}

async fn uplink(sock: TcpStream) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
        return;
    };
    while let Some(Ok(msg)) = ws.next().await {
        let Message::Text(t) = msg else { continue };
        let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
        let reply = match v["type"].as_str() {
            Some("hello") => json!({"type": "welcome", "revision": 0}),
            Some("ping") => json!({"type": "pong"}),
            _ => continue,
        };
        let _ = ws.send(Message::Text(reply.to_string().into())).await;
    }
}

async fn http(mut sock: TcpStream, cloud: Arc<Mutex<Cloud>>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let (head, body) = loop {
        let n = sock.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..i]).into_owned();
            let len = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            while buf.len() < i + 4 + len {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            break (head, buf[i + 4..].to_vec());
        }
    };
    let first = head.lines().next().unwrap_or("").to_owned();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();
    let auth = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("authorization")
                .then(|| v.trim().to_owned())
        })
        .unwrap_or_default();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let (status, resp) = route(&cloud, &method, &path, &auth, &body);
    let body = resp.to_string();
    let reply = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = sock.write_all(reply.as_bytes()).await;
    let _ = sock.shutdown().await;
}

fn err(status: u16, code: &str, msg: &str) -> (u16, Value) {
    (status, json!({"error": {"code": code, "message": msg}}))
}

fn route(cloud: &Mutex<Cloud>, method: &str, path: &str, auth: &str, body: &Value) -> (u16, Value) {
    let mut c = cloud.lock().unwrap();
    c.requests
        .push((method.to_owned(), path.to_owned(), body.clone()));
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let segs: Vec<&str> = route.split('/').collect();
    let tokens = json!({
        "accessToken": "access-1", "refreshToken": "mxr_refresh_token_1", "expiresIn": 900, "tokenType": "Bearer",
        "user": {"id": "user-1", "login": "octo", "name": "Octo Cat", "avatarUrl": null},
        "deviceId": "device-session-1"
    });
    if let ("POST", ["", "v1", "auth", "token" | "refresh"]) = (method, segs.as_slice()) {
        return (200, tokens);
    }
    if auth != "Bearer access-1" {
        return err(401, "UNAUTHENTICATED", "Authentication required.");
    }
    let cloud_route = route.starts_with("/v1/cloud/");
    if cloud_route && c.disabled {
        return err(
            501,
            "NOT_ENABLED",
            "Cloud workspaces are not enabled on this server.",
        );
    }
    let find = |c: &Cloud, id: &str| c.workspaces.iter().position(|w| w["id"] == id);
    match (method, segs.as_slice()) {
        ("POST", ["", "v1", "auth", "signout"]) => (200, json!({})),
        ("POST", ["", "v1", "sync", "push"]) => (200, json!({"accepted": 1, "revision": 1})),
        ("GET", ["", "v1", "sync", "pull"]) => {
            (200, json!({"changes": [], "revision": 0, "hasMore": false}))
        }
        ("GET", ["", "v1", "me"]) => (
            200,
            json!({"user": {"id": "user-1", "login": "octo", "name": "Octo Cat", "avatarUrl": null},
                   "orgs": [{"id": "user-1", "name": "octo", "kind": "personal", "plan": "free", "role": "owner"}],
                   "devices": []}),
        ),
        ("GET", ["", "v1", "cloud", "workspaces"]) => {
            let org = query.strip_prefix("orgId=");
            if org.is_some_and(|o| o != "user-1") {
                return err(404, "ORG_NOT_FOUND", "No such organization.");
            }
            (200, json!({"workspaces": c.workspaces}))
        }
        ("POST", ["", "v1", "cloud", "workspaces"]) => {
            if !body["repoUrl"]
                .as_str()
                .unwrap_or("")
                .starts_with("https://")
            {
                return err(400, "INVALID_REQUEST", "repoUrl: must be an https URL");
            }
            if body["orgId"].as_str().is_some_and(|o| o != "user-1") {
                return err(404, "ORG_NOT_FOUND", "No such organization.");
            }
            c.next += 1;
            let n = c.next;
            let mut ws = json!({
                "id": format!("ws-{n}"), "orgId": "user-1", "createdBy": "user-1",
                "repoUrl": body["repoUrl"], "branch": body["branch"], "title": body["task"],
                "task": body["task"], "state": "starting", "sessionId": format!("session-{n}"),
                "createdAt": 1000 + n, "updatedAt": 1000 + n
            });
            if !c.containers {
                ws["state"] = json!("failed");
                ws["failure"] = json!({"code": "CONTAINERS_UNAVAILABLE",
                    "message": "This server has no container runtime, so cloud runs can't start."});
            }
            let session = format!("session-{n}");
            let task = body["task"].clone();
            c.items.push((
                session,
                json!({"kind": "user", "id": format!("m-{n}"), "ts": 1, "text": task, "delivery": "queued"}),
            ));
            c.workspaces.push(ws.clone());
            (201, json!({"workspace": ws}))
        }
        ("GET", ["", "v1", "cloud", "workspaces", id]) => match find(&c, id) {
            Some(i) => (200, json!({"workspace": c.workspaces[i]})),
            None => err(404, "NOT_FOUND", "No such workspace."),
        },
        ("POST", ["", "v1", "cloud", "workspaces", id, action]) => {
            let Some(i) = find(&c, id) else {
                return err(404, "NOT_FOUND", "No such workspace.");
            };
            let state = c.workspaces[i]["state"].as_str().unwrap_or("").to_owned();
            if state == "archived" && *action != "archive" {
                return err(409, "ARCHIVED", "This cloud workspace is archived.");
            }
            match *action {
                "messages" => {
                    let text = body["text"].as_str().unwrap_or("");
                    if text.trim().is_empty() {
                        return err(400, "INVALID_REQUEST", "text: must not be empty");
                    }
                    c.next += 1;
                    let mid = format!("m-{}", c.next);
                    let session = c.workspaces[i]["sessionId"].as_str().unwrap().to_owned();
                    let delivery = if body["mode"] == "steer" {
                        "steer"
                    } else {
                        "queued"
                    };
                    c.items.push((
                        session,
                        json!({"kind": "user", "id": mid, "ts": 2, "text": text, "delivery": delivery}),
                    ));
                    (201, json!({"messageId": mid}))
                }
                "sleep" => {
                    if state != "running" && state != "starting" && state != "sleeping" {
                        return err(409, "INVALID_STATE", "A failed workspace can't sleep.");
                    }
                    c.workspaces[i]["state"] = json!("sleeping");
                    (200, json!({"workspace": c.workspaces[i]}))
                }
                "wake" => {
                    if !c.containers {
                        return err(
                            409,
                            "CONTAINERS_UNAVAILABLE",
                            "This server has no container runtime, so cloud runs can't start.",
                        );
                    }
                    c.workspaces[i]["state"] = json!("starting");
                    c.workspaces[i].as_object_mut().unwrap().remove("failure");
                    (200, json!({"workspace": c.workspaces[i]}))
                }
                "archive" => {
                    c.workspaces[i]["state"] = json!("archived");
                    c.workspaces[i].as_object_mut().unwrap().remove("failure");
                    (200, json!({"workspace": c.workspaces[i]}))
                }
                _ => err(404, "NOT_FOUND", "No such route."),
            }
        }
        ("GET", ["", "v1", "cloud", "workspaces", id, "changes"]) => {
            if !c.workspaces.iter().any(|w| w["id"] == *id) {
                return err(404, "NOT_FOUND", "No such workspace.");
            }
            (
                200,
                json!({"runs": [{"generation": 2, "at": 5, "base": "abc", "patch": "diff --git a/x b/x\n",
                    "truncated": false, "files": [{"path": "x", "additions": 1, "deletions": 0}]}]}),
            )
        }
        ("GET", ["", "v1", "cloud", "sessions", session, "items"]) => {
            let after: usize = query
                .strip_prefix("after=")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let all: Vec<Value> = c
                .items
                .iter()
                .filter(|(s, _)| s == session)
                .map(|(_, i)| i.clone())
                .collect();
            if all.is_empty() && !c.workspaces.iter().any(|w| w["sessionId"] == *session) {
                return err(404, "NOT_FOUND", "No such session.");
            }
            let rest: Vec<Value> = all.iter().skip(after).cloned().collect();
            let take = if c.page_size == 0 {
                rest.len()
            } else {
                c.page_size.min(rest.len())
            };
            let page = &rest[..take];
            let more = take < rest.len();
            (
                200,
                json!({"items": page, "revision": after.min(all.len()) + take, "hasMore": more, "status": "working"}),
            )
        }
        _ => err(404, "NOT_FOUND", "No such route."),
    }
}

fn query_param(url: &str, key: &str) -> String {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

async fn signed_in(fake: &Fake) -> TestEnv {
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![("MULTIPLEX_API_URL".to_owned(), fake.url.clone())],
    )
    .await;
    let start = env.call("account.signInStart", json!({})).await;
    let state = query_param(start["url"].as_str().unwrap(), "state");
    env.call(
        "account.signInComplete",
        json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
    )
    .await;
    env
}

async fn enable(env: &TestEnv) {
    env.call(
        "settings.update",
        json!({"experimental": ["cloudWorkspaces"]}),
    )
    .await;
}

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

const CREATE: &str = r#"{"repoUrl": "https://github.com/acme/widgets.git", "branch": "mx/cloud", "task": "Write the changelog"}"#;

fn create_params() -> Value {
    serde_json::from_str(CREATE).unwrap()
}

// ---- tests ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn signed_out_is_unauthenticated() {
    let env = TestEnv::start().await;
    // Listed regardless of the account (hello is computed once per
    // connection; a sign-in must not need a reconnect).
    assert!(env.hello.features.iter().any(|f| f == "cloudWorkspaces"));
    enable(&env).await;
    for (m, p) in [
        ("cloudws.list", json!({})),
        ("cloudws.create", create_params()),
        ("cloudws.get", json!({"id": "ws-1"})),
        ("cloudws.items", json!({"id": "ws-1"})),
        ("cloudws.send", json!({"id": "ws-1", "text": "hi"})),
        ("cloudws.sleep", json!({"id": "ws-1"})),
        ("cloudws.wake", json!({"id": "ws-1"})),
        ("cloudws.archive", json!({"id": "ws-1"})),
        ("cloudws.changes", json!({"id": "ws-1"})),
    ] {
        let e = env.call_err(m, p).await;
        assert_eq!(e.reason(), Some(ErrorReason::Unauthenticated), "{m}: {e:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn proxies_every_method_and_surfaces_the_container_failure() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake).await;

    // The feature is listed (a fresh hello sees it).
    let fresh = mxd::client::Client::connect(&env.data.join("multiplexd.sock"))
        .await
        .unwrap();
    let hello = fresh
        .hello(mx_proto::local::ClientKind::Test, "second client")
        .await
        .unwrap();
    assert!(
        hello.features.iter().any(|f| f == "cloudWorkspaces"),
        "{:?}",
        hello.features
    );

    // The experimental flag is off: notEnabled, and nothing reaches the cloud.
    let e = env.call_err("cloudws.list", json!({})).await;
    assert_eq!(e.reason(), Some(ErrorReason::InvalidState));
    assert_eq!(kind(&e).as_deref(), Some("notEnabled"));
    assert!(fake.requests("GET", "/v1/cloud/").is_empty());
    enable(&env).await;

    // Create: no container runtime, so it is failed with the code.
    let ws = env
        .call(
            "cloudws.create",
            json!({"repoUrl": "https://github.com/acme/widgets.git", "branch": "mx/cloud",
                   "task": "Write the changelog", "model": "claude-sonnet-4-5"}),
        )
        .await;
    assert_eq!(ws["state"], "failed");
    assert_eq!(ws["failure"]["code"], "CONTAINERS_UNAVAILABLE");
    assert_eq!(ws["title"], "Write the changelog");
    let id = ws["id"].as_str().unwrap().to_owned();
    let sent = fake.requests("POST", "/v1/cloud/workspaces");
    assert_eq!(sent[0].1["model"], "claude-sonnet-4-5");
    assert_eq!(sent[0].1["task"], "Write the changelog");
    // Decodes as the typed entity.
    let typed: mx_proto::m4::cloudws::CloudWorkspace = serde_json::from_value(ws.clone()).unwrap();
    assert_eq!(
        typed.state,
        mx_proto::m4::cloudws::CloudWorkspaceState::Failed
    );

    // Wake without a runtime: containersUnavailable.
    let e = env.call_err("cloudws.wake", json!({"id": id})).await;
    assert_eq!(e.reason(), Some(ErrorReason::InvalidState));
    assert_eq!(kind(&e).as_deref(), Some("containersUnavailable"));
    // A failed workspace can't sleep.
    let e = env.call_err("cloudws.sleep", json!({"id": id})).await;
    assert_eq!(kind(&e).as_deref(), Some("invalidState"), "{e:?}");

    let list = env.call("cloudws.list", json!({})).await;
    assert_eq!(list["workspaces"].as_array().unwrap().len(), 1);
    let list = env.call("cloudws.list", json!({"orgId": "user-1"})).await;
    assert_eq!(list["workspaces"][0]["id"], id.as_str());
    let e = env
        .call_err("cloudws.list", json!({"orgId": "org-x"}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));

    let got = env.call("cloudws.get", json!({"id": id})).await;
    assert_eq!(got["sessionId"], ws["sessionId"]);

    // Items, then send, then items after the cursor.
    let items = env.call("cloudws.items", json!({"id": id})).await;
    assert_eq!(items["revision"], 1);
    assert_eq!(items["status"], "working");
    assert_eq!(items["items"][0]["kind"], "user");
    assert_eq!(items["items"][0]["text"], "Write the changelog");
    let sent = env
        .call(
            "cloudws.send",
            json!({"id": id, "text": "Also bump the version", "mode": "steer"}),
        )
        .await;
    let mid = sent["messageId"].as_str().unwrap().to_owned();
    let posted = fake.requests("POST", &format!("/v1/cloud/workspaces/{id}/messages"));
    assert_eq!(
        posted[0].1,
        json!({"text": "Also bump the version", "mode": "steer"})
    );
    env.call("cloudws.send", json!({"id": id, "text": "Then a PR"}))
        .await;
    let posted = fake.requests("POST", &format!("/v1/cloud/workspaces/{id}/messages"));
    assert_eq!(posted[1].1["mode"], "queue");
    let later = env
        .call("cloudws.items", json!({"id": id, "after": 1}))
        .await;
    let ids: Vec<&str> = later["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], mid);
    assert_eq!(later["revision"], 3);
    // The items read used the session id it already knew (no extra workspace read).
    let session = ws["sessionId"].as_str().unwrap();
    assert_eq!(
        fake.requests("GET", &format!("/v1/cloud/sessions/{session}/items"))
            .iter()
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>(),
        vec![
            format!("/v1/cloud/sessions/{session}/items?after=0"),
            format!("/v1/cloud/sessions/{session}/items?after=1"),
        ]
    );

    // A transcript longer than a Worker page arrives in one answer.
    fake.cloud.lock().unwrap().page_size = 1;
    let all = env.call("cloudws.items", json!({"id": id})).await;
    assert_eq!(all["revision"], 3);
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
    let pages = fake.requests("GET", &format!("/v1/cloud/sessions/{session}/items"));
    assert_eq!(
        pages[2..]
            .iter()
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>(),
        vec![
            format!("/v1/cloud/sessions/{session}/items?after=0"),
            format!("/v1/cloud/sessions/{session}/items?after=1"),
            format!("/v1/cloud/sessions/{session}/items?after=2"),
        ]
    );
    fake.cloud.lock().unwrap().page_size = 0;

    // The changes each container run left.
    let changes = env.call("cloudws.changes", json!({"id": id})).await;
    assert_eq!(changes["runs"][0]["generation"], 2);
    assert_eq!(changes["runs"][0]["files"][0]["path"], "x");
    assert_eq!(changes["runs"][0]["patch"], "diff --git a/x b/x\n");

    // Archive, then the refusals.
    let archived = env.call("cloudws.archive", json!({"id": id})).await;
    assert_eq!(archived["state"], "archived");
    assert!(archived.get("failure").is_none());
    for (m, p) in [
        ("cloudws.send", json!({"id": id, "text": "hi"})),
        ("cloudws.wake", json!({"id": id})),
    ] {
        let e = env.call_err(m, p).await;
        assert_eq!(e.reason(), Some(ErrorReason::InvalidState), "{m}");
        assert_eq!(kind(&e).as_deref(), Some("archived"), "{m}");
    }

    // Unknown workspaces.
    for m in [
        "cloudws.get",
        "cloudws.changes",
        "cloudws.items",
        "cloudws.sleep",
        "cloudws.wake",
        "cloudws.archive",
    ] {
        let e = env.call_err(m, json!({"id": "ws-nope"})).await;
        assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{m}: {e:?}");
    }
    let e = env
        .call_err("cloudws.send", json!({"id": "ws-nope", "text": "x"}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn sleep_and_wake_with_a_container_runtime() {
    let fake = fake_cloud().await;
    fake.cloud.lock().unwrap().containers = true;
    let env = signed_in(&fake).await;
    enable(&env).await;
    let ws = env.call("cloudws.create", create_params()).await;
    assert_eq!(ws["state"], "starting");
    assert!(ws.get("failure").is_none());
    let id = ws["id"].as_str().unwrap();
    assert_eq!(
        env.call("cloudws.sleep", json!({"id": id})).await["state"],
        "sleeping"
    );
    assert_eq!(
        env.call("cloudws.wake", json!({"id": id})).await["state"],
        "starting"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_cloud_workspaces_is_not_enabled() {
    let fake = fake_cloud().await;
    fake.cloud.lock().unwrap().disabled = true;
    let env = signed_in(&fake).await;
    enable(&env).await;
    for (m, p) in [
        ("cloudws.list", json!({})),
        ("cloudws.create", create_params()),
        ("cloudws.get", json!({"id": "ws-1"})),
        ("cloudws.send", json!({"id": "ws-1", "text": "hi"})),
        ("cloudws.archive", json!({"id": "ws-1"})),
    ] {
        let e = env.call_err(m, p).await;
        assert_eq!(e.reason(), Some(ErrorReason::InvalidState), "{m}: {e:?}");
        assert_eq!(kind(&e).as_deref(), Some("notEnabled"), "{m}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_params_never_reach_the_cloud() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake).await;
    enable(&env).await;
    for p in [
        json!({"repoUrl": "git@github.com:acme/widgets.git", "branch": "main", "task": "x"}),
        json!({"repoUrl": "http://github.com/acme/widgets.git", "branch": "main", "task": "x"}),
        json!({"repoUrl": "https://github.com/acme/widgets.git", "branch": "main", "task": "  "}),
        json!({"repoUrl": "https://github.com/acme/widgets.git", "branch": "", "task": "x"}),
        json!({"repoUrl": "https://github.com/acme/widgets.git"}),
    ] {
        let e = env.call_err("cloudws.create", p.clone()).await;
        assert_eq!(e.code, -32602, "{p}: {e:?}");
    }
    let e = env
        .call_err("cloudws.send", json!({"id": "ws-1", "text": " "}))
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err(
            "cloudws.send",
            json!({"id": "ws-1", "text": "x", "mode": "now"}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let e = env.call_err("cloudws.get", json!({"id": ""})).await;
    assert_eq!(e.code, -32602);
    assert!(fake.requests("POST", "/v1/cloud/").is_empty());
    assert!(fake.requests("GET", "/v1/cloud/").is_empty());
}
