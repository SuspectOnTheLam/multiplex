//! M4 team area against a fake cloud (no network, no Keychain): presence
//! heartbeats and the stale cache, workspace sharing with a snapshot upload
//! after a scripted turn, unshare on archive, poke error mapping, and uplink
//! notifications becoming local `team` and `notify` events.

mod common;

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TestEnv;
use futures_util::{SinkExt, StreamExt};
use mx_proto::{ErrorReason, EventBody, Topic};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;

// ---- the fake cloud ------------------------------------------------------------------

#[derive(Default)]
struct Cloud {
    /// (method, path, body bytes).
    requests: Vec<(String, String, Vec<u8>)>,
    /// Drop every team request on the floor (the cloud is unreachable).
    offline: bool,
    poked: bool,
    shares: Vec<Value>,
    snapshot: Option<Vec<u8>>,
}

struct Fake {
    url: String,
    cloud: Arc<Mutex<Cloud>>,
    uplink: broadcast::Sender<Value>,
}

impl Fake {
    fn requests(&self, method: &str, prefix: &str) -> Vec<Vec<u8>> {
        self.cloud
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(m, p, _)| m == method && p.starts_with(prefix))
            .map(|(_, _, b)| b.clone())
            .collect()
    }

    fn json_bodies(&self, method: &str, prefix: &str) -> Vec<Value> {
        self.requests(method, prefix)
            .iter()
            .map(|b| serde_json::from_slice(b).unwrap_or(Value::Null))
            .collect()
    }

    /// Pushes a `team` uplink event to every connected daemon.
    fn push(&self, offset: u64, data: Value) {
        let _ = self
            .uplink
            .send(json!({"type": "event", "topic": "team", "offset": offset, "data": data}));
    }
}

async fn fake_cloud() -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cloud = Arc::new(Mutex::new(Cloud::default()));
    let (tx, _) = broadcast::channel(64);
    let (c, t) = (cloud.clone(), tx.clone());
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let mut peek = [0u8; 32];
            let n = sock.peek(&mut peek).await.unwrap_or(0);
            if peek[..n].starts_with(b"GET /v1/uplink") {
                tokio::spawn(uplink(sock, t.subscribe()));
            } else {
                tokio::spawn(http(sock, c.clone()));
            }
        }
    });
    Fake {
        url,
        cloud,
        uplink: tx,
    }
}

async fn uplink(sock: TcpStream, mut rx: broadcast::Receiver<Value>) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
        return;
    };
    let mut team = false;
    loop {
        tokio::select! {
            msg = ws.next() => {
                let Some(Ok(Message::Text(t))) = msg else { return };
                let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                match v["type"].as_str() {
                    Some("hello") => {
                        let _ = ws.send(Message::Text(json!({"type": "welcome", "revision": 0, "offset": 0}).to_string().into())).await;
                    }
                    Some("subscribe") => {
                        if v["topics"].as_array().is_some_and(|t| t.iter().any(|x| x == "team")) {
                            team = true;
                        }
                        let _ = ws.send(Message::Text(json!({"type": "subscribed", "topics": v["topics"], "offset": 0}).to_string().into())).await;
                    }
                    Some("ping") => {
                        let _ = ws.send(Message::Text(json!({"type": "pong"}).to_string().into())).await;
                    }
                    _ => {}
                }
            }
            ev = rx.recv() => {
                let Ok(ev) = ev else { return };
                if team {
                    let _ = ws.send(Message::Text(ev.to_string().into())).await;
                }
            }
        }
    }
}

async fn http(mut sock: TcpStream, cloud: Arc<Mutex<Cloud>>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 16384];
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
    let team_route = path.contains("/presence")
        || path.contains("/pokes")
        || path.contains("shared-workspaces")
        || path.starts_with("/v1/notifications");
    if team_route && cloud.lock().unwrap().offline {
        // Unreachable: close without answering.
        let _ = sock.shutdown().await;
        return;
    }
    let (status, ctype, extra, resp) = route(&cloud, &method, &path, &body);
    let reply = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n",
        resp.len()
    );
    let _ = sock.write_all(reply.as_bytes()).await;
    let _ = sock.write_all(&resp).await;
    let _ = sock.shutdown().await;
}

fn j(status: u16, v: Value) -> (u16, &'static str, String, Vec<u8>) {
    (
        status,
        "application/json",
        String::new(),
        v.to_string().into_bytes(),
    )
}

fn err(status: u16, code: &str) -> (u16, &'static str, String, Vec<u8>) {
    j(status, json!({"error": {"code": code, "message": code}}))
}

fn members() -> Value {
    json!([
        {"userId": "user-1", "login": "octo", "state": "active", "lastSeenAt": 1},
        {"userId": "user-2", "login": "hubot", "name": "Hu Bot", "state": "idle", "deviceName": "Studio", "lastSeenAt": 2}
    ])
}

fn shared(id: &str, ws: &str, body: &Value) -> Value {
    json!({
        "id": id, "orgId": "org-1", "ownerId": "user-1", "ownerLogin": "octo", "workspaceId": ws,
        "deviceId": "device-session-1", "title": body["title"], "branch": body["data"]["branch"],
        "status": body["data"]["status"], "access": body["access"], "watching": false, "watchers": 0,
        "mine": true, "createdAt": 1, "updatedAt": 1
    })
}

fn route(
    cloud: &Mutex<Cloud>,
    method: &str,
    path: &str,
    raw: &[u8],
) -> (u16, &'static str, String, Vec<u8>) {
    let mut c = cloud.lock().unwrap();
    c.requests
        .push((method.to_owned(), path.to_owned(), raw.to_vec()));
    let body: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    let route = path.split('?').next().unwrap_or("").to_owned();
    let segs: Vec<&str> = route.split('/').collect();
    let tokens = json!({
        "accessToken": "access-1", "refreshToken": "mxr_refresh_token_1", "expiresIn": 900, "tokenType": "Bearer",
        "user": {"id": "user-1", "login": "octo", "name": "Octo Cat", "avatarUrl": null},
        "deviceId": "device-session-1"
    });
    match (method, segs.as_slice()) {
        ("POST", ["", "v1", "auth", "token" | "refresh"]) => j(200, tokens),
        ("GET", ["", "v1", "me"]) => j(
            200,
            json!({"user": {"id": "user-1", "login": "octo"},
                   "orgs": [{"id": "user-1", "name": "octo", "kind": "personal", "plan": "free", "role": "owner"},
                            {"id": "org-1", "name": "Acme", "kind": "team", "plan": "team", "role": "owner"}],
                   "devices": []}),
        ),
        ("POST", ["", "v1", "sync", "push"]) => j(200, json!({"accepted": 0, "revision": 1})),
        ("GET", ["", "v1", "sync", "pull"]) => {
            j(200, json!({"changes": [], "revision": 1, "hasMore": false}))
        }
        ("POST" | "GET", ["", "v1", "orgs", "org-1", "presence"]) => {
            j(200, json!({"members": members()}))
        }
        ("POST", ["", "v1", "orgs", "org-1", "pokes"]) => {
            if c.poked {
                err(429, "RATE_LIMITED")
            } else {
                c.poked = true;
                j(200, json!({}))
            }
        }
        ("POST", ["", "v1", "orgs", "org-1", "shared-workspaces"]) => {
            let ws = body["workspaceId"].as_str().unwrap_or("").to_owned();
            let s = shared(&format!("share-{ws}"), &ws, &body);
            c.shares.retain(|x| x["workspaceId"] != ws.as_str());
            c.shares.push(s.clone());
            j(201, s)
        }
        ("GET", ["", "v1", "orgs", "org-1", "shared-workspaces"]) => {
            j(200, json!({"workspaces": c.shares}))
        }
        ("DELETE", ["", "v1", "shared-workspaces", id]) => {
            let before = c.shares.len();
            c.shares.retain(|x| x["id"] != *id);
            if c.shares.len() == before {
                err(404, "SHARE_NOT_FOUND")
            } else {
                j(200, json!({}))
            }
        }
        ("PATCH", ["", "v1", "shared-workspaces", _]) => j(200, json!({})),
        ("PUT", ["", "v1", "shared-workspaces", _, "snapshot"]) => {
            c.snapshot = Some(raw.to_vec());
            j(200, json!({"snapshotAt": 1234}))
        }
        ("GET", ["", "v1", "shared-workspaces", _, "snapshot"]) => match &c.snapshot {
            Some(b) => (
                200,
                "application/gzip",
                "x-snapshot-at: 1234\r\n".to_owned(),
                b.clone(),
            ),
            None => err(404, "SNAPSHOT_NOT_FOUND"),
        },
        ("POST", ["", "v1", "shared-workspaces", _, "activity"]) => j(200, json!({"notified": 1})),
        ("GET", ["", "v1", "notifications"]) => j(
            200,
            json!({"notifications": [notification("n-0", "poke")], "unread": 1}),
        ),
        ("POST", ["", "v1", "notifications", "read"]) => j(200, json!({"unread": 0})),
        _ => err(404, "NOT_FOUND"),
    }
}

fn notification(id: &str, kind: &str) -> Value {
    json!({"id": id, "orgId": "org-1", "kind": kind, "actorId": "user-2", "actorLogin": "hubot",
           "shareId": "share-x", "title": format!("hubot {kind}"), "body": "hello", "createdAt": 5})
}

fn query_param(url: &str, key: &str) -> String {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

async fn signed_in(fake: &Fake, extra: Vec<(String, String)>) -> TestEnv {
    let mut env_vars = vec![
        ("MULTIPLEX_API_URL".to_owned(), fake.url.clone()),
        (
            "MULTIPLEX_TEAM_SNAPSHOT_DEBOUNCE_MS".to_owned(),
            "300".to_owned(),
        ),
    ];
    env_vars.extend(extra);
    let env = TestEnv::start_with(common::SCRIPT, env_vars).await;
    let start = env.call("account.signInStart", json!({})).await;
    let state = query_param(start["url"].as_str().unwrap(), "state");
    env.call(
        "account.signInComplete",
        json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
    )
    .await;
    env
}

async fn team_org(env: &TestEnv) {
    env.call("settings.update", json!({"activeOrgId": "org-1"}))
        .await;
}

fn gunzip(b: &[u8]) -> Value {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(b)
        .read_to_end(&mut out)
        .unwrap();
    serde_json::from_slice(&out).unwrap()
}

/// Collects events until `pred` matches one (10 s).
async fn wait_event(
    env: &TestEnv,
    what: &str,
    pred: impl Fn(&mx_proto::Event) -> bool,
) -> mx_proto::Event {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(ev) = env.client.next_event(Duration::from_millis(200)).await
            && pred(&ev)
        {
            return ev;
        }
        assert!(tokio::time::Instant::now() < deadline, "no {what} event");
    }
}

// ---- tests ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn signed_out_and_personal_org() {
    let env = TestEnv::start().await;
    // Always listed (M4 integration): hello.features is fixed per connection.
    assert!(env.hello.features.iter().any(|f| f == "team"));
    let e = env.call_err("team.presence", json!({})).await;
    assert_eq!(e.reason(), Some(ErrorReason::Unauthenticated));

    let fake = fake_cloud().await;
    let env = signed_in(&fake, Vec::new()).await;
    let other = mxd::client::Client::connect(&env.base().join("data/multiplexd.sock"))
        .await
        .unwrap();
    let hello = other
        .hello(mx_proto::local::ClientKind::Test, "again")
        .await
        .unwrap();
    assert!(
        hello.features.iter().any(|f| f == "team"),
        "team listed when signed in"
    );
    // The personal org has no team.
    for (m, p) in [
        ("team.presence", json!({})),
        ("team.shared", json!({})),
        ("team.poke", json!({"userId": "user-2"})),
        ("team.share", json!({"workspaceId": "w", "access": "org"})),
    ] {
        let e = env.call_err(m, p).await;
        assert_eq!(
            e.data
                .as_ref()
                .and_then(|d| d.get("kind"))
                .and_then(Value::as_str),
            Some("personalOrg"),
            "{m}"
        );
    }
    let e = env
        .call_err(
            "team.comment",
            json!({"shareId": "s", "body": "x".repeat(4001)}),
        )
        .await;
    assert_eq!(e.code, -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn presence_heartbeats_and_stale_cache() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake, Vec::new()).await;
    env.call("subscribe", json!({"topics": ["team"]})).await;
    team_org(&env).await;
    env.call("client.focus", json!({"appActive": true})).await;
    let first = env
        .until("an active heartbeat", || async {
            fake.json_bodies("POST", "/v1/orgs/org-1/presence")
                .into_iter()
                .find(|b| b["state"] == "active")
        })
        .await;
    assert!(first["deviceName"].as_str().is_some_and(|n| !n.is_empty()));
    assert!(first.get("shareId").is_none());
    // The roster it answered reaches local clients.
    let ev = wait_event(&env, "presence", |e| {
        e.topic == Topic::Team && matches!(e.body, EventBody::Presence { .. })
    })
    .await;
    if let EventBody::Presence { org_id, members } = ev.body {
        assert_eq!(org_id, "org-1");
        assert_eq!(members.len(), 2);
    }
    // Idle on change.
    env.call("client.focus", json!({"appActive": false})).await;
    env.until("an idle heartbeat", || async {
        fake.json_bodies("POST", "/v1/orgs/org-1/presence")
            .into_iter()
            .find(|b| b["state"] == "idle")
    })
    .await;
    // A teammate's share on screen.
    env.call(
        "client.focus",
        json!({"appActive": true, "workspaceId": "share:share-abc"}),
    )
    .await;
    env.until("a heartbeat with the share", || async {
        fake.json_bodies("POST", "/v1/orgs/org-1/presence")
            .into_iter()
            .find(|b| b["shareId"] == "share-abc")
    })
    .await;

    let r = env.call("team.presence", json!({})).await;
    assert_eq!(r["members"][1]["login"], "hubot");
    assert!(r.get("stale").is_none());
    // Offline: the cache answers, marked stale.
    fake.cloud.lock().unwrap().offline = true;
    let r = env.call("team.presence", json!({})).await;
    assert_eq!(r["stale"], true);
    assert_eq!(r["members"].as_array().unwrap().len(), 2);
    // Nothing cached yet for the inbox: the error says offline.
    let e = env.call_err("team.notifications", json!({})).await;
    assert_eq!(
        e.data
            .as_ref()
            .and_then(|d| d.get("kind"))
            .and_then(Value::as_str),
        Some("offline")
    );
    // Presence sharing off: an offline heartbeat once back online.
    fake.cloud.lock().unwrap().offline = false;
    env.call("settings.update", json!({"presenceSharing": false}))
        .await;
    env.until("an offline heartbeat", || async {
        fake.json_bodies("POST", "/v1/orgs/org-1/presence")
            .into_iter()
            .find(|b| b["state"] == "offline")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn share_uploads_snapshots_and_unshares_on_archive() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake, Vec::new()).await;
    team_org(&env).await;
    env.call("subscribe", json!({"topics": ["team"]})).await;
    let (ws, sid) = env.ready_session().await;

    let e = env
        .call_err(
            "team.share",
            json!({"workspaceId": ws.id, "access": "users", "userIds": []}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let s = env
        .call("team.share", json!({"workspaceId": ws.id, "access": "org"}))
        .await;
    let share_id = s["id"].as_str().unwrap().to_owned();
    assert_eq!(s["workspaceId"], ws.id.as_str());
    let post = &fake.json_bodies("POST", "/v1/orgs/org-1/shared-workspaces")[0];
    assert_eq!(post["access"], "org");
    assert_eq!(post["data"]["branch"], ws.branch.as_str());
    assert_eq!(post["data"]["status"], "inProgress");
    wait_event(
        &env,
        "shared",
        |e| matches!(&e.body, EventBody::Shared { org_id, .. } if org_id == "org-1"),
    )
    .await;
    // The first snapshot goes up at once.
    env.until("the first snapshot", || async {
        (!fake.requests("PUT", "/v1/shared-workspaces/").is_empty()).then_some(())
    })
    .await;

    // A scripted turn: the snapshot is uploaded again with its items.
    env.send(&sid, "t:plain hi", None).await;
    env.wait_turns(&sid, 1).await;
    let doc = env
        .until("a snapshot with the turn", || async {
            fake.requests("PUT", &format!("/v1/shared-workspaces/{share_id}/snapshot"))
                .iter()
                .map(|b| gunzip(b))
                .find(|d| d.to_string().contains("Hello from the agent."))
        })
        .await;
    assert_eq!(doc["truncated"], false);
    assert!(
        !doc.to_string().contains("Let me think."),
        "thinking is not shared"
    );

    let items = env
        .call("team.sharedItems", json!({"shareId": share_id}))
        .await;
    assert_eq!(items["snapshotAt"], 1234);
    assert!(items["items"].to_string().contains("Hello from the agent."));

    // Listed as mine.
    let list = env.call("team.shared", json!({})).await;
    assert_eq!(list["workspaces"][0]["id"], share_id.as_str());

    // Archive ends the share.
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.until("the share deleted in the cloud", || async {
        (!fake
            .requests("DELETE", &format!("/v1/shared-workspaces/{share_id}"))
            .is_empty())
        .then_some(())
    })
    .await;
    let e = env
        .call_err("team.unshare", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let e = env
        .call_err("team.share", json!({"workspaceId": ws.id, "access": "org"}))
        .await;
    assert_eq!(
        e.data
            .as_ref()
            .and_then(|d| d.get("kind"))
            .and_then(Value::as_str),
        Some("archived")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unshare_and_snapshot_truncation() {
    let fake = fake_cloud().await;
    let env = signed_in(
        &fake,
        vec![(
            "MULTIPLEX_TEAM_SNAPSHOT_MAX_BYTES".to_owned(),
            "400".to_owned(),
        )],
    )
    .await;
    team_org(&env).await;
    let (ws, sid) = env.ready_session().await;
    for i in 0..3 {
        env.send(
            &sid,
            &format!("t:plain message {i} {}", "z".repeat(300)),
            None,
        )
        .await;
        env.wait_turns(&sid, i + 1).await;
    }
    let s = env
        .call("team.share", json!({"workspaceId": ws.id, "access": "org"}))
        .await;
    let share_id = s["id"].as_str().unwrap().to_owned();
    let doc = env
        .until("a truncated snapshot", || async {
            fake.requests("PUT", &format!("/v1/shared-workspaces/{share_id}/snapshot"))
                .first()
                .map(|b| gunzip(b))
        })
        .await;
    assert_eq!(doc["truncated"], true);
    env.call("team.unshare", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(
        fake.requests("DELETE", &format!("/v1/shared-workspaces/{share_id}"))
            .len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn poke_errors_map() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake, Vec::new()).await;
    team_org(&env).await;
    let kind = |e: &mx_proto::ErrorObject| {
        e.data
            .as_ref()
            .and_then(|d| d.get("kind"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    // Off unless the experimental flag is on.
    let s = env.call("settings.update", json!({})).await;
    let mut flags: Vec<Value> = s["experimental"].as_array().cloned().unwrap_or_default();
    flags.retain(|f| f != "pokes");
    env.call("settings.update", json!({"experimental": flags.clone()}))
        .await;
    let e = env.call_err("team.poke", json!({"userId": "user-2"})).await;
    assert_eq!(kind(&e).as_deref(), Some("pokesOff"));
    flags.push(json!("pokes"));
    env.call("settings.update", json!({"experimental": flags}))
        .await;
    let e = env.call_err("team.poke", json!({"userId": "user-1"})).await;
    assert_eq!(e.code, -32602, "can't poke yourself");
    env.call(
        "team.poke",
        json!({"userId": "user-2", "message": "  lunch?  "}),
    )
    .await;
    let body = &fake.json_bodies("POST", "/v1/orgs/org-1/pokes")[0];
    assert_eq!(body, &json!({"toUserId": "user-2", "message": "lunch?"}));
    let e = env.call_err("team.poke", json!({"userId": "user-2"})).await;
    assert_eq!(e.reason(), Some(ErrorReason::InvalidState));
    assert_eq!(kind(&e).as_deref(), Some("rateLimited"));
}

#[tokio::test(flavor = "multi_thread")]
async fn uplink_notifications_become_notify_events() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake, Vec::new()).await;
    team_org(&env).await;
    env.call("subscribe", json!({"topics": ["team", "notifications"]}))
        .await;
    // The uplink is up once the daemon subscribed.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut offset = 1;
    let notify = loop {
        fake.push(offset, json!({"type": "notification", "notification": notification(&format!("n-{offset}"), "mention")}));
        offset += 1;
        let got = tokio::time::timeout(
            Duration::from_secs(2),
            wait_event(&env, "notify", |e| {
                matches!(e.body, EventBody::Notify { .. })
            }),
        )
        .await;
        if let Ok(ev) = got {
            break ev;
        }
        assert!(offset < 15, "no notify event");
    };
    match notify.body {
        EventBody::Notify {
            reason,
            workspace_id,
            title,
            body,
            ..
        } => {
            assert_eq!(reason, mx_proto::NotifyReason::TeamMention);
            assert_eq!(workspace_id, "share:share-x");
            assert_eq!(title, "hubot mention");
            assert_eq!(body, "hello");
        }
        _ => unreachable!(),
    }
    // Mentions off: the team event still arrives, no notify.
    let s = env.call("settings.update", json!({})).await;
    let mut prefs = s["teamNotifications"].clone();
    prefs["mentions"] = json!(false);
    env.call("settings.update", json!({"teamNotifications": prefs}))
        .await;
    env.client.drain_events().await;
    fake.push(
        100,
        json!({"type": "notification", "notification": notification("n-100", "mention")}),
    );
    wait_event(&env, "team notification", |e| {
        matches!(&e.body, EventBody::Notification { notification } if notification.id == "n-100")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let rest = env.client.drain_events().await;
    assert!(
        !rest
            .iter()
            .any(|e| matches!(e.body, EventBody::Notify { .. })),
        "no notify with mentions off"
    );
    // Comments and shared events are relayed.
    fake.push(101, json!({"type": "comments", "shareId": "share-x"}));
    wait_event(
        &env,
        "comments",
        |e| matches!(&e.body, EventBody::Comments { share_id } if share_id == "share-x"),
    )
    .await;

    // The inbox proxies, and answers from its cache while offline.
    let n = env.call("team.notifications", json!({"limit": 10})).await;
    assert_eq!(n["unread"], 1);
    assert_eq!(n["notifications"][0]["id"], "n-0");
    fake.cloud.lock().unwrap().offline = true;
    let n = env.call("team.notifications", json!({})).await;
    assert_eq!(n["stale"], true);
    fake.cloud.lock().unwrap().offline = false;
    let r = env.call("team.markRead", json!({"all": true})).await;
    assert_eq!(r["unread"], 0);
    let e = env.call_err("team.markRead", json!({})).await;
    assert_eq!(e.code, -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn needs_input_activity_renames_and_offline_revoke() {
    let fake = fake_cloud().await;
    let env = signed_in(
        &fake,
        vec![("MULTIPLEX_TEAM_MAINTAIN_MS".to_owned(), "200".to_owned())],
    )
    .await;
    team_org(&env).await;
    let (ws, sid) = env.ready_session().await;
    let s = env
        .call("team.share", json!({"workspaceId": ws.id, "access": "org"}))
        .await;
    let share_id = s["id"].as_str().unwrap().to_owned();
    let activity = format!("/v1/shared-workspaces/{share_id}/activity");

    // A permission request mid-turn tells the watchers once.
    env.send(&sid, "t:bash", None).await;
    let (iid, _) = env.pending(&sid).await;
    let act = env
        .until("needsInput activity", || async {
            fake.json_bodies("POST", &activity)
                .into_iter()
                .find(|b| b["kind"] == "needsInput")
        })
        .await;
    assert!(
        act["text"]
            .as_str()
            .is_some_and(|t| t.ends_with("needs permission")),
        "{act}"
    );
    env.resolve(&sid, &iid, "allow", json!({})).await;
    env.wait_turns(&sid, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let asked = fake
        .json_bodies("POST", &activity)
        .into_iter()
        .filter(|b| b["kind"] == "needsInput")
        .count();
    assert_eq!(asked, 1, "once per interaction, none at turn end");

    // A rename reaches the share without a turn; so does a manual status,
    // which also posts activity.
    env.call(
        "workspace.update",
        json!({"id": ws.id, "title": "Renamed\tworkspace"}),
    )
    .await;
    let patch = env
        .until("a PATCH with the new title", || async {
            fake.json_bodies("PATCH", &format!("/v1/shared-workspaces/{share_id}"))
                .into_iter()
                .find(|b| b["title"] == "Renamed workspace")
        })
        .await;
    assert_eq!(patch["data"]["branch"], ws.branch.as_str());

    // Archived while the cloud is out of reach: the share ends once it is back.
    fake.cloud.lock().unwrap().offline = true;
    env.call("workspace.archive", json!({"id": ws.id})).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        fake.requests("DELETE", &format!("/v1/shared-workspaces/{share_id}"))
            .is_empty()
    );
    fake.cloud.lock().unwrap().offline = false;
    env.until("the share deleted after reconnecting", || async {
        (!fake
            .requests("DELETE", &format!("/v1/shared-workspaces/{share_id}"))
            .is_empty())
        .then_some(())
    })
    .await;
}
