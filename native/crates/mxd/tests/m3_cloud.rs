//! M3 cloud area against local fakes (no network, no Keychain): org and
//! account proxying, share links, remote workspaces, end-to-end encrypted
//! pairing through an emulated relay (library and CLI reference clients),
//! revoke, Linear against a fake GraphQL server, and the CLI commands.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TestEnv;
use futures_util::{SinkExt, StreamExt};
use mxd::cloud::relay::ClientHello;
use mxd::cloud::relay_client::{PairingLink, RemoteError, RemoteSession};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

const PHONE_TOKEN: &str = "phone-token";

// ---- the fake cloud ------------------------------------------------------------------

#[derive(Default)]
struct Cloud {
    requests: Vec<(String, String, Value)>,
    orgs: HashMap<String, (String, Vec<(String, String)>)>, // id → (name, [(user, role)])
    invites: HashMap<String, (String, String, bool)>,       // token → (org, role, used)
    shares: HashMap<String, Value>,
    revoked_devices: Vec<String>,
    next: u64,
    /// The changes `/v1/sync/pull` returns.
    pull: Vec<Value>,
}

#[derive(Default)]
struct Relay {
    host: Option<mpsc::UnboundedSender<Message>>,
    conns: HashMap<String, mpsc::UnboundedSender<Message>>,
    next: u64,
}

struct Fake {
    url: String,
    cloud: Arc<Mutex<Cloud>>,
    relay: Arc<Mutex<Relay>>,
}

impl Fake {
    fn seen(&self, method: &str, path: &str) -> bool {
        self.cloud
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(m, p, _)| m == method && p == path)
    }
}

async fn fake_cloud(pull: Vec<Value>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cloud = Arc::new(Mutex::new(Cloud {
        pull,
        ..Default::default()
    }));
    let relay = Arc::new(Mutex::new(Relay::default()));
    let (c, r) = (cloud.clone(), relay.clone());
    let base = url.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let mut peek = [0u8; 32];
            let n = sock.peek(&mut peek).await.unwrap_or(0);
            let head = &peek[..n];
            if head.starts_with(b"GET /v1/relay/host") {
                tokio::spawn(relay_host(sock, r.clone()));
            } else if head.starts_with(b"GET /v1/relay/connect") {
                tokio::spawn(relay_client(sock, r.clone()));
            } else if head.starts_with(b"GET /v1/uplink") {
                tokio::spawn(uplink(sock));
            } else {
                tokio::spawn(http(sock, c.clone(), base.clone()));
            }
        }
    });
    Fake { url, cloud, relay }
}

async fn http(mut sock: TcpStream, cloud: Arc<Mutex<Cloud>>, base: String) {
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
    let (status, resp) = route(&cloud, &base, &method, &path, &auth, &body);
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

fn route(
    cloud: &Mutex<Cloud>,
    base: &str,
    method: &str,
    path: &str,
    auth: &str,
    body: &Value,
) -> (u16, Value) {
    let mut c = cloud.lock().unwrap();
    c.requests
        .push((method.to_owned(), path.to_owned(), body.clone()));
    let route = path.split('?').next().unwrap_or("").to_owned();
    let segs: Vec<String> = route.split('/').map(str::to_owned).collect();
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let tokens = json!({
        "accessToken": "access-1", "refreshToken": "mxr_refresh_token_1", "expiresIn": 900, "tokenType": "Bearer",
        "user": {"id": "user-1", "login": "octo", "name": "Octo Cat", "avatarUrl": null},
        "deviceId": "device-session-1"
    });
    match (method, segs.as_slice()) {
        ("POST", ["", "v1", "auth", "token"]) => return (200, tokens),
        ("POST", ["", "v1", "auth", "refresh"]) => return (200, tokens),
        ("GET", ["", "v1", "shares", id]) => {
            return match c.shares.get(*id) {
                Some(s) => (200, s.clone()),
                None => err(404, "SHARE_NOT_FOUND", "No such share link."),
            };
        }
        _ => {}
    }
    if auth != "Bearer access-1" {
        return err(401, "UNAUTHENTICATED", "Authentication required.");
    }
    let org_json = |id: &str, name: &str, role: &str| json!({"id": id, "name": name, "kind": if id == "user-1" { "personal" } else { "team" }, "plan": "free", "role": role});
    match (method, segs.as_slice()) {
        ("POST", ["", "v1", "auth", "signout"]) => (200, json!({})),
        ("POST", ["", "v1", "sync", "push"]) => (200, json!({"accepted": 1, "revision": 10})),
        ("GET", ["", "v1", "sync", "pull"]) => {
            let after: u64 = path
                .split("after=")
                .nth(1)
                .and_then(|s| s.split('&').next())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let changes: Vec<Value> = c
                .pull
                .iter()
                .filter(|ch| ch["serverRevision"].as_u64().unwrap_or(0) > after)
                .cloned()
                .collect();
            let rev = c
                .pull
                .iter()
                .filter_map(|ch| ch["serverRevision"].as_u64())
                .max()
                .unwrap_or(0);
            (
                200,
                json!({"changes": changes, "revision": rev, "hasMore": false}),
            )
        }
        ("GET", ["", "v1", "me"]) => {
            let mut devices = vec![
                json!({"id": "device-session-1", "name": "This Mac", "createdAt": 1, "lastSeenAt": 5, "current": true}),
                json!({"id": "laptop", "name": "Studio Laptop", "createdAt": 2, "lastSeenAt": 1_700_000_000_000i64, "current": false}),
            ];
            devices.retain(|d| !c.revoked_devices.iter().any(|r| d["id"] == r.as_str()));
            let mut orgs = vec![org_json("user-1", "octo", "owner")];
            for (id, (name, members)) in &c.orgs {
                if let Some((_, role)) = members.iter().find(|(u, _)| u == "user-1") {
                    orgs.push(org_json(id, name, role));
                }
            }
            (
                200,
                json!({"user": {"id": "user-1", "login": "octo", "name": "Octo Cat", "avatarUrl": null, "email": "octo@example.com"},
                       "orgs": orgs, "devices": devices}),
            )
        }
        ("DELETE", ["", "v1", "devices", id]) => {
            if *id == "laptop" && !c.revoked_devices.iter().any(|d| d == id) {
                c.revoked_devices.push((*id).to_owned());
                (200, json!({}))
            } else {
                err(404, "DEVICE_NOT_FOUND", "No such device.")
            }
        }
        ("GET", ["", "v1", "export"]) => (
            200,
            json!({"user": {"id": "user-1"}, "orgs": [], "devices": [], "syncEntities": []}),
        ),
        ("POST", ["", "v1", "shares"]) => {
            c.next += 1;
            let id = format!("share{:06}", c.next);
            c.shares.insert(
                id.clone(),
                json!({"kind": body["kind"], "data": body["data"], "createdAt": 1}),
            );
            (201, json!({"id": id, "url": format!("{base}/s/{id}")}))
        }
        ("POST", ["", "v1", "orgs"]) => {
            c.next += 1;
            let id = format!("org-{}", c.next);
            let name = body["name"].as_str().unwrap_or("").to_owned();
            c.orgs.insert(
                id.clone(),
                (name.clone(), vec![("user-1".into(), "owner".into())]),
            );
            (201, org_json(&id, &name, "owner"))
        }
        ("PATCH", ["", "v1", "orgs", id]) => match c.orgs.get_mut(*id) {
            Some(o) => {
                o.0 = body["name"].as_str().unwrap_or("").to_owned();
                (200, org_json(id, &o.0, "owner"))
            }
            None => err(404, "ORG_NOT_FOUND", "No such organization."),
        },
        ("DELETE", ["", "v1", "orgs", id]) => match c.orgs.remove(*id) {
            Some(_) => (200, json!({})),
            None => err(404, "ORG_NOT_FOUND", "No such organization."),
        },
        ("GET", ["", "v1", "orgs", id, "members"]) => match c.orgs.get(*id) {
            Some((_, m)) => (
                200,
                json!({"members": m.iter().map(|(u, r)| json!({"userId": u, "login": u, "role": r, "joinedAt": 1})).collect::<Vec<_>>()}),
            ),
            None => err(404, "ORG_NOT_FOUND", "No such organization."),
        },
        ("POST", ["", "v1", "orgs", id, "invites"]) => {
            if !c.orgs.contains_key(*id) {
                return err(404, "ORG_NOT_FOUND", "No such organization.");
            }
            c.next += 1;
            let token = format!("mxi_{:032}", c.next);
            c.invites.insert(
                token.clone(),
                (
                    (*id).to_owned(),
                    body["role"].as_str().unwrap_or("member").to_owned(),
                    false,
                ),
            );
            (
                201,
                json!({"token": token, "url": format!("{base}/i/{token}"), "expiresAt": 2_000_000_000_000i64}),
            )
        }
        ("POST", ["", "v1", "invites", token, "accept"]) => {
            let Some((org, role, used)) = c.invites.get(*token).cloned() else {
                return err(404, "INVITE_NOT_FOUND", "This invite link is not valid.");
            };
            if used {
                return err(409, "INVITE_USED", "This invite link was already used.");
            }
            c.invites.get_mut(*token).unwrap().2 = true;
            let name = c.orgs[&org].0.clone();
            (200, org_json(&org, &name, &role))
        }
        ("PATCH", ["", "v1", "orgs", id, "members", user]) => {
            if let Some(m) = c
                .orgs
                .get_mut(*id)
                .and_then(|(_, members)| members.iter_mut().find(|(u, _)| u == user))
            {
                m.1 = body["role"].as_str().unwrap_or("member").to_owned();
            }
            (
                200,
                json!({"userId": user, "login": user, "role": body["role"], "joinedAt": 1, "orgId": id}),
            )
        }
        ("DELETE", ["", "v1", "orgs", id, "members", user]) => {
            let Some((_, members)) = c.orgs.get_mut(*id) else {
                return err(404, "ORG_NOT_FOUND", "No such organization.");
            };
            let actor = members
                .iter()
                .find(|(u, _)| u == "user-1")
                .map(|(_, r)| r.clone())
                .unwrap_or_default();
            let target = members
                .iter()
                .find(|(u, _)| u == user)
                .map(|(_, r)| r.clone());
            let Some(target) = target else {
                return err(404, "MEMBER_NOT_FOUND", "No such member.");
            };
            // Anyone may leave; admins remove members and admins; owners anyone.
            if *user != "user-1" && (actor == "member" || (actor == "admin" && target == "owner")) {
                return err(403, "FORBIDDEN", "Only an owner can do this.");
            }
            let owners = members.iter().filter(|(_, r)| r == "owner").count();
            let is_owner = members.iter().any(|(u, r)| u == user && r == "owner");
            if is_owner && owners <= 1 {
                return err(
                    409,
                    "LAST_OWNER",
                    "An organization needs at least one owner.",
                );
            }
            members.retain(|(u, _)| u != user);
            (200, json!({}))
        }
        _ => err(404, "NOT_FOUND", "No such route."),
    }
}

/// The UserHub: welcome and nothing else.
async fn uplink(sock: TcpStream) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
        return;
    };
    while let Some(Ok(msg)) = ws.next().await {
        let Message::Text(t) = msg else { continue };
        let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
        match v["type"].as_str() {
            Some("hello") => {
                let _ = ws
                    .send(Message::Text(
                        json!({"type": "welcome", "revision": 0}).to_string().into(),
                    ))
                    .await;
            }
            Some("ping") => {
                let _ = ws
                    .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                    .await;
            }
            _ => {}
        }
    }
}

fn check_auth(
    expected: &'static str,
) -> impl FnOnce(&Request, Response) -> Result<Response, ErrorResponse> {
    move |req: &Request, resp: Response| {
        let ok = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == format!("Bearer {expected}"));
        if ok {
            Ok(resp)
        } else {
            let mut e = ErrorResponse::new(Some("unauthorized".to_owned()));
            *e.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::UNAUTHORIZED;
            Err(e)
        }
    }
}

/// Sends what arrives on `rx` to the socket; closes it when `rx` ends.
fn writer<S>(mut sink: S, mut rx: mpsc::UnboundedReceiver<Message>)
where
    S: futures_util::Sink<Message> + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(m).await.is_err() {
                return;
            }
        }
        let _ = sink.send(Message::Close(None)).await;
        let _ = sink.close().await;
    });
}

/// The RelayHost DO, host side: forwards `{conn, dataB64}` to that client
/// verbatim and honours `{type: close, conn}`.
async fn relay_host(sock: TcpStream, relay: Arc<Mutex<Relay>>) {
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(sock, check_auth("access-1")).await else {
        return;
    };
    let (sink, mut stream) = ws.split();
    let (tx, rx) = mpsc::unbounded_channel();
    writer(sink, rx);
    relay.lock().unwrap().host = Some(tx.clone());
    while let Some(Ok(msg)) = stream.next().await {
        let Message::Text(t) = msg else { continue };
        let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
        let conn = v["conn"].as_str().unwrap_or("").to_owned();
        match v["type"].as_str() {
            Some("ping") => {
                let _ = tx.send(Message::Text(json!({"type": "pong"}).to_string().into()));
            }
            Some("close") => {
                // Dropping the sender closes the client socket.
                relay.lock().unwrap().conns.remove(&conn);
            }
            Some(_) => {}
            None => {
                if let Some(c) = relay.lock().unwrap().conns.get(&conn) {
                    let _ = c.send(Message::Text(t));
                }
            }
        }
    }
    let mut r = relay.lock().unwrap();
    r.host = None;
    r.conns.clear();
}

/// The RelayHost DO, client side: `open` both ways, stamps `conn`.
async fn relay_client(sock: TcpStream, relay: Arc<Mutex<Relay>>) {
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(sock, check_auth(PHONE_TOKEN)).await else {
        return;
    };
    let (sink, mut stream) = ws.split();
    let (tx, rx) = mpsc::unbounded_channel();
    writer(sink, rx);
    let (conn, host) = {
        let mut r = relay.lock().unwrap();
        r.next += 1;
        let conn = format!("c{}", r.next);
        r.conns.insert(conn.clone(), tx.clone());
        (conn, r.host.clone())
    };
    let Some(host) = host else {
        relay.lock().unwrap().conns.remove(&conn);
        return;
    };
    let _ = tx.send(Message::Text(
        json!({"type": "open", "conn": conn}).to_string().into(),
    ));
    drop(tx);
    let _ = host.send(Message::Text(
        json!({"type": "open", "conn": conn}).to_string().into(),
    ));
    while let Some(Ok(msg)) = stream.next().await {
        let Message::Text(t) = msg else { continue };
        let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
        if v["type"] == "close" {
            break;
        }
        if let Some(d) = v["dataB64"].as_str() {
            let _ = host.send(Message::Text(
                json!({"conn": conn, "dataB64": d}).to_string().into(),
            ));
        }
    }
    if relay.lock().unwrap().conns.remove(&conn).is_some() {
        let _ = host.send(Message::Text(
            json!({"type": "close", "conn": conn}).to_string().into(),
        ));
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

async fn signed_in(fake: &Fake, extra: Vec<(String, String)>) -> TestEnv {
    let mut env_vars = vec![("MULTIPLEX_API_URL".to_owned(), fake.url.clone())];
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

// ---- tests ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn features_are_listed() {
    let env = TestEnv::start().await;
    for f in mx_proto::features::m3::CLOUD {
        assert!(env.hello.features.iter().any(|x| x == f), "{f} listed");
    }
    // Signed out: cloud calls are refused, local ones answer.
    let e = env.call_err("org.create", json!({"name": "Acme"})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::Unauthenticated));
    let e = env.call_err("remote.pairingStart", json!({})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::Unauthenticated));
    let r = env.call("remote.workspaces", json!({})).await;
    assert_eq!(r, json!({"devices": []}));
    assert_eq!(
        env.call("remote.devices", json!({})).await,
        json!({"devices": []})
    );
    let e = env
        .call_err("remote.pairingCancel", json!({"pairingId": "nope"}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn orgs_devices_export_and_shares() {
    let fake = fake_cloud(Vec::new()).await;
    let env = signed_in(&fake, Vec::new()).await;

    let me = env.call("account.me", json!({})).await;
    assert_eq!(me["user"]["email"], "octo@example.com");
    assert_eq!(me["orgs"][0]["plan"], "free");
    assert_eq!(me["orgs"][0]["role"], "owner");

    // Orgs.
    let e = env.call_err("org.create", json!({"name": "  "})).await;
    assert_eq!(e.code, -32602);
    let org = env.call("org.create", json!({"name": " Acme "})).await;
    assert_eq!(org["name"], "Acme");
    assert_eq!(org["kind"], "team");
    let id = org["id"].as_str().unwrap().to_owned();
    let renamed = env
        .call("org.rename", json!({"orgId": id, "name": "Acme Inc"}))
        .await;
    assert_eq!(renamed["name"], "Acme Inc");
    let members = env.call("org.members", json!({"orgId": id})).await;
    assert_eq!(members["members"][0]["role"], "owner");
    let e = env
        .call_err("org.invite", json!({"orgId": id, "role": "owner"}))
        .await;
    assert_eq!(e.code, -32602);
    let inv = env
        .call("org.invite", json!({"orgId": id, "role": "member"}))
        .await;
    let url = inv["url"].as_str().unwrap().to_owned();
    assert!(url.contains("/i/mxi_"));
    let joined = env.call("org.join", json!({"token": url})).await;
    assert_eq!(joined["id"], id);
    let e = env.call_err("org.join", json!({"token": url})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    assert_eq!(e.data.as_ref().unwrap()["kind"], "inviteUsed");
    let e = env.call_err("org.join", json!({"token": "nope"})).await;
    assert_eq!(e.code, -32602);
    let role = env
        .call(
            "org.setRole",
            json!({"orgId": id, "userId": "user-2", "role": "admin"}),
        )
        .await;
    assert_eq!(role["role"], "admin");
    let e = env.call_err("org.leave", json!({"orgId": id})).await;
    assert_eq!(e.data.as_ref().unwrap()["kind"], "lastOwner");
    assert!(fake.seen("DELETE", &format!("/v1/orgs/{id}/members/user-1")));

    // Deleting the active org falls back to the personal one.
    env.call("settings.update", json!({"activeOrgId": id}))
        .await;
    assert_eq!(
        env.state().await.settings.m3.active_org_id.as_deref(),
        Some(id.as_str())
    );
    env.call("org.delete", json!({"orgId": id})).await;
    assert_eq!(env.state().await.settings.m3.active_org_id, None);
    let e = env.call_err("org.members", json!({"orgId": id})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));

    // Devices.
    let e = env
        .call_err(
            "account.revokeDevice",
            json!({"deviceId": "device-session-1"}),
        )
        .await;
    assert_eq!(e.data.as_ref().unwrap()["kind"], "current");
    env.call("account.revokeDevice", json!({"deviceId": "laptop"}))
        .await;
    let me = env.call("account.me", json!({})).await;
    assert_eq!(me["devices"].as_array().unwrap().len(), 1);
    let e = env
        .call_err("account.revokeDevice", json!({"deviceId": "laptop"}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));

    // Export.
    let ex = env.call("account.export", json!({})).await;
    assert_eq!(ex["json"]["user"]["id"], "user-1");

    // Shares.
    let s = env
        .call(
            "share.create",
            json!({"kind": "theme", "data": {"name": "Dusk", "accent": "#a4847f"}}),
        )
        .await;
    let sid = s["id"].as_str().unwrap().to_owned();
    assert!(s["url"].as_str().unwrap().ends_with(&format!("/s/{sid}")));
    let got = env.call("share.get", json!({"id": s["url"]})).await;
    assert_eq!(got["kind"], "theme");
    assert_eq!(got["data"]["name"], "Dusk");
    let e = env
        .call_err(
            "share.create",
            json!({"kind": "loadout", "data": {"x": "a".repeat(33 * 1024)}}),
        )
        .await;
    assert_eq!(e.code, -32602);
    assert_eq!(e.data.as_ref().unwrap()["kind"], "tooLarge");
    let e = env
        .call_err("share.get", json!({"id": "doesnotexist"}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn org_remove_member() {
    let fake = fake_cloud(Vec::new()).await;
    let env = signed_in(&fake, Vec::new()).await;
    let org = env.call("org.create", json!({"name": "Acme"})).await;
    let id = org["id"].as_str().unwrap().to_owned();
    {
        let mut c = fake.cloud.lock().unwrap();
        let members = &mut c.orgs.get_mut(&id).unwrap().1;
        members.push(("user-2".into(), "member".into()));
        members.push(("user-3".into(), "owner".into()));
    }
    let logins = |v: &Value| -> Vec<String> {
        v["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["userId"].as_str().unwrap().to_owned())
            .collect()
    };

    // An owner removes a member.
    env.call("org.removeMember", json!({"orgId": id, "userId": "user-2"}))
        .await;
    let m = env.call("org.members", json!({"orgId": id})).await;
    assert_eq!(logins(&m), ["user-1", "user-3"]);
    // Someone who isn't a member: NOT_FOUND.
    let e = env
        .call_err("org.removeMember", json!({"orgId": id, "userId": "user-2"}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
    // An admin can't remove an owner.
    env.call(
        "org.setRole",
        json!({"orgId": id, "userId": "user-1", "role": "admin"}),
    )
    .await;
    let e = env
        .call_err("org.removeMember", json!({"orgId": id, "userId": "user-3"}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    assert_eq!(e.data.as_ref().unwrap()["kind"], "forbidden");
    // Removing yourself leaves, and the active org falls back to personal.
    env.call("settings.update", json!({"activeOrgId": id}))
        .await;
    env.call("org.removeMember", json!({"orgId": id, "userId": "user-1"}))
        .await;
    assert_eq!(env.state().await.settings.m3.active_org_id, None);
    let m = env.call("org.members", json!({"orgId": id})).await;
    assert_eq!(logins(&m), ["user-3"]);
    // Bad params.
    let e = env.call_err("org.removeMember", json!({"orgId": id})).await;
    assert_eq!(e.code, -32602);
}

fn pulled() -> Vec<Value> {
    vec![
        json!({"entity": "repo", "id": "r9", "revision": 1, "serverRevision": 1, "deviceId": "laptop", "data": {"name": "website"}}),
        json!({"entity": "workspace", "id": "w9", "revision": 1, "serverRevision": 1, "deviceId": "laptop", "data": {
            "repoId": "r9", "title": "Pricing page", "branch": "pricing", "state": "ready", "shortId": 7,
            "status": "inProgress", "prUrl": "https://github.com/o/website/pull/3", "updatedAt": 50}}),
        json!({"entity": "session", "id": "s9", "revision": 1, "serverRevision": 1, "deviceId": "laptop", "data": {
            "workspaceId": "w9", "title": "Chat", "status": "working"}}),
        json!({"entity": "workspace", "id": "mine", "revision": 1, "serverRevision": 1, "deviceId": "device-session-1", "data": {
            "title": "Own", "branch": "own", "state": "ready", "updatedAt": 60}}),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_workspaces_group_other_devices() {
    let fake = fake_cloud(pulled()).await;
    let mut env_vars = vec![("MULTIPLEX_API_URL".to_owned(), fake.url.clone())];
    env_vars.push(("MULTIPLEX_LOG".to_owned(), "info".to_owned()));
    let env = TestEnv::start_with(common::SCRIPT, env_vars).await;
    env.call("subscribe", json!({"topics": ["remote"]})).await;
    let start = env.call("account.signInStart", json!({})).await;
    let state = query_param(start["url"].as_str().unwrap(), "state");
    env.call(
        "account.signInComplete",
        json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
    )
    .await;
    // The pull after sign-in announces itself on the `remote` topic.
    env.until("a remote changed event", || async {
        env.client
            .drain_events()
            .await
            .into_iter()
            .any(|e| {
                e.topic == mx_proto::Topic::Remote && matches!(e.body, mx_proto::EventBody::Changed)
            })
            .then_some(())
    })
    .await;
    let r = env.call("remote.workspaces", json!({})).await;
    let devices = r["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1, "{r}");
    assert_eq!(devices[0]["deviceId"], "laptop");
    assert_eq!(devices[0]["name"], "Studio Laptop");
    assert_eq!(devices[0]["lastSeenAt"], 1_700_000_000_000i64);
    let w = &devices[0]["workspaces"][0];
    assert_eq!(w["id"], "w9");
    assert_eq!(w["repoName"], "website");
    assert_eq!(w["shortId"], 7);
    assert_eq!(w["status"], "inProgress");
    // The laptop was last seen long ago: its "working" session is stale.
    assert!(w["sessionStatus"].is_null(), "{w}");
    // Signing out forgets other devices' workspaces.
    env.call("account.signOut", json!({})).await;
    assert_eq!(
        env.call("remote.workspaces", json!({})).await,
        json!({"devices": []})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_handshake_calls_and_revoke() {
    let fake = fake_cloud(Vec::new()).await;
    let env = signed_in(&fake, Vec::new()).await;
    env.call("subscribe", json!({"topics": ["remote"]})).await;

    // Remote control off: no pairing.
    let e = env.call_err("remote.pairingStart", json!({})).await;
    assert_eq!(e.data.as_ref().unwrap()["kind"], "disabled");
    env.call("settings.update", json!({"remoteControlEnabled": true}))
        .await;
    env.until("the relay host connection", || async {
        fake.relay.lock().unwrap().host.is_some().then_some(())
    })
    .await;

    let p = env.call("remote.pairingStart", json!({})).await;
    let link = PairingLink::parse(p["url"].as_str().unwrap()).unwrap();
    assert_eq!(link.host, "device-session-1");
    assert_eq!(link.code.len(), 10);
    assert!(p["expiresAt"].as_i64().unwrap() > mxd::now_ms() + 9 * 60 * 1000);
    let png = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        p["qrPngB64"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(&png[..4], b"\x89PNG");
    // The host key is in the secret store (service build.multiplex.relay), never in SQLite.
    let secrets = std::fs::read_to_string(env.base().join("secrets.json")).unwrap();
    assert!(secrets.contains("build.multiplex.relay/static-key"));

    let phone = mxd::cloud::relay::generate_keypair();
    let connect = |hello: ClientHello, key: Vec<u8>| {
        let url = fake.url.clone();
        let host = link.host.clone();
        let me = phone.clone();
        async move { RemoteSession::connect(&url, PHONE_TOKEN, &host, &key, &me, hello).await }
    };
    // A wrong host key is caught by the client.
    let e = connect(
        ClientHello::Pair {
            pair: link.code.clone(),
            name: "Phone".into(),
        },
        vec![1u8; 32],
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(e, RemoteError::KeyMismatch), "{e:?}");
    // Not paired yet: a plain hello is refused.
    let e = connect(
        ClientHello::Hello {
            hello: "Phone".into(),
        },
        link.host_key.clone(),
    )
    .await
    .err()
    .unwrap();
    assert!(
        matches!(&e, RemoteError::Refused { error, .. } if error == "unknownDevice"),
        "{e:?}"
    );

    // Pair, then use the local API end to end.
    let mut s = connect(
        ClientHello::Pair {
            pair: link.code.clone(),
            name: "Wilson's Phone".into(),
        },
        link.host_key.clone(),
    )
    .await
    .unwrap();
    let device = s.welcome.device.clone().unwrap();
    assert_eq!(device.name, "Wilson's Phone");
    let st = s.call("state.get", json!({})).await.unwrap();
    assert!(st["repos"].is_array() && st["settings"].is_object());
    // A large answer (several Noise messages) arrives whole.
    let big = s
        .call(
            "workspace.create",
            json!({"repoId": env.repo_id().await, "title": "x".repeat(150)}),
        )
        .await
        .unwrap();
    assert!(big["id"].is_string());
    let err = s.call("no.such.method", json!({})).await.err().unwrap();
    assert!(matches!(err, RemoteError::Rpc(ref o) if o.code == -32601));
    // A paired device can't widen or end remote access, nor reach the account.
    for (method, params) in [
        ("remote.pairingStart", json!({})),
        ("remote.revoke", json!({"id": "x"})),
        ("account.signOut", json!({})),
        ("settings.update", json!({"remoteControlEnabled": false})),
    ] {
        let err = s.call(method, params).await.err().unwrap();
        assert!(
            matches!(&err, RemoteError::Rpc(o) if o.data.as_ref().is_some_and(|d| d["kind"] == "remoteNotAllowed")),
            "{method}: {err:?}"
        );
    }
    assert!(env.state().await.settings.remote_control_enabled);
    assert!(env.state().await.settings.account.is_some());
    // Other settings still change.
    assert!(
        s.call("settings.update", json!({"notifyOnError": false}))
            .await
            .is_ok()
    );
    env.until("a pairing event", || async {
        env.client
            .drain_events()
            .await
            .into_iter()
            .find_map(|e| match e.body {
                mx_proto::EventBody::Pairing {
                    pairing_id,
                    state,
                    device,
                } => {
                    assert_eq!(pairing_id, p["pairingId"].as_str().unwrap());
                    assert_eq!(state, mx_proto::m3::cloud::PairingState::Paired);
                    assert_eq!(device.unwrap().name, "Wilson's Phone");
                    Some(())
                }
                _ => None,
            })
    })
    .await;
    let devices = env.call("remote.devices", json!({})).await;
    assert_eq!(devices["devices"][0]["id"], device.id.as_str());
    assert!(devices["devices"][0]["lastConnectedAt"].is_i64());

    // The code was single use.
    let other = mxd::cloud::relay::generate_keypair();
    let e = RemoteSession::connect(
        &fake.url,
        PHONE_TOKEN,
        &link.host,
        &link.host_key,
        &other,
        ClientHello::Pair {
            pair: link.code.clone(),
            name: "Thief".into(),
        },
    )
    .await
    .err()
    .unwrap();
    assert!(
        matches!(&e, RemoteError::Refused { error, .. } if error == "badCode"),
        "{e:?}"
    );

    // A paired device comes back with hello.
    let mut again = connect(
        ClientHello::Hello {
            hello: "Phone".into(),
        },
        link.host_key.clone(),
    )
    .await
    .unwrap();
    assert!(again.call("state.get", json!({})).await.is_ok());

    // Revoke: live connections close, new ones are refused.
    env.call("remote.revoke", json!({"id": device.id})).await;
    let r = tokio::time::timeout(Duration::from_secs(10), s.call("state.get", json!({}))).await;
    assert!(matches!(r, Ok(Err(_))), "the live connection closed: {r:?}");
    let r = tokio::time::timeout(Duration::from_secs(10), again.call("state.get", json!({}))).await;
    assert!(matches!(r, Ok(Err(_))));
    let e = connect(
        ClientHello::Hello {
            hello: "Phone".into(),
        },
        link.host_key.clone(),
    )
    .await
    .err()
    .unwrap();
    assert!(
        matches!(&e, RemoteError::Refused { error, .. } if error == "revoked"),
        "{e:?}"
    );
    assert_eq!(
        env.call("remote.devices", json!({})).await,
        json!({"devices": []})
    );
    let e = env
        .call_err("remote.revoke", json!({"id": device.id}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));

    // Cancel a pending pairing.
    let p2 = env.call("remote.pairingStart", json!({})).await;
    env.call(
        "remote.pairingCancel",
        json!({"pairingId": p2["pairingId"]}),
    )
    .await;
    let l2 = PairingLink::parse(p2["url"].as_str().unwrap()).unwrap();
    let e = connect(
        ClientHello::Pair {
            pair: l2.code,
            name: "Late".into(),
        },
        link.host_key.clone(),
    )
    .await
    .err()
    .unwrap();
    assert!(matches!(&e, RemoteError::Refused { error, .. } if error == "badCode"));

    // Remote control off: the host socket goes away.
    env.call("settings.update", json!({"remoteControlEnabled": false}))
        .await;
    env.until("the relay host gone", || async {
        fake.relay.lock().unwrap().host.is_none().then_some(())
    })
    .await;
}

fn cli(env: &TestEnv, args: &[&str]) -> (i32, String, String) {
    cli_env(env, args, &[])
}

fn cli_env(env: &TestEnv, args: &[&str], vars: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = std::process::Command::new(common::bin());
    cmd.arg("cli").arg("--data-dir").arg(&env.data).args(args);
    cmd.env_remove("MULTIPLEX_WORKSPACE_ID")
        .env_remove("MULTIPLEX_SESSION_ID")
        .env(
            "MULTIPLEX_INTERNAL_SECRETS_FILE",
            env.base().join("secrets.json"),
        )
        .current_dir("/");
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The reference client in the CLI: pair, call through the relay, refused
/// after revoke.
#[tokio::test(flavor = "multi_thread")]
async fn cli_remote_pair_and_call() {
    let fake = fake_cloud(Vec::new()).await;
    let env = signed_in(&fake, Vec::new()).await;
    env.call("settings.update", json!({"remoteControlEnabled": true}))
        .await;
    env.until("the relay host connection", || async {
        fake.relay.lock().unwrap().host.is_some().then_some(())
    })
    .await;
    let p = env.call("remote.pairingStart", json!({})).await;
    let url = p["url"].as_str().unwrap().to_owned();
    let identity = env.base().join("phone").join("identity.json");
    let id = identity.to_string_lossy().into_owned();
    let api = fake.url.clone();
    let base = ["--api-url", api.as_str(), "--identity", id.as_str()];

    let run = |args: Vec<&str>, token: Option<&str>| {
        let mut vars = Vec::new();
        if let Some(t) = token {
            vars.push(("MULTIPLEX_REMOTE_TOKEN", t));
        }
        cli_env(&env, &args, &vars)
    };
    // No token: usage.
    let (code, _, err) = run(
        [&["remote", "pair", url.as_str()][..], &base].concat(),
        None,
    );
    assert_eq!(code, 2, "{err}");
    let (code, out, err) = run(
        [
            &[
                "--json",
                "remote",
                "pair",
                url.as_str(),
                "--name",
                "CLI phone",
            ][..],
            &base,
        ]
        .concat(),
        Some(PHONE_TOKEN),
    );
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["device"]["name"], "CLI phone");
    assert!(Path::new(&identity).is_file());
    let (code, out, err) = run(
        [&["remote", "call", "state.get"][..], &base].concat(),
        Some(PHONE_TOKEN),
    );
    assert_eq!(code, 0, "{err}");
    let st: Value = serde_json::from_str(&out).unwrap();
    assert!(st["repos"].is_array());
    // The relay refuses a token it doesn't know.
    let (code, _, _) = run(
        [&["remote", "call", "state.get"][..], &base].concat(),
        Some("wrong"),
    );
    assert_eq!(code, 3);
    // Revoked: refused.
    let dev = v["device"]["id"].as_str().unwrap().to_owned();
    env.call("remote.revoke", json!({"id": dev})).await;
    let (code, _, err) = run(
        [&["remote", "call", "state.get"][..], &base].concat(),
        Some(PHONE_TOKEN),
    );
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("revoked"), "{err}");
}

// ---- Linear ---------------------------------------------------------------------------

const ISSUE: &str = r#"{"id": "i1", "identifier": "ENG-7", "title": "Login fails", "url": "https://linear.app/acme/issue/ENG-7",
  "priority": 1, "updatedAt": "2026-01-02T03:04:05.000Z", "state": {"name": "Todo"}, "team": {"key": "ENG", "name": "Engineering"},
  "assignee": {"name": "Octo", "displayName": "octo"}}"#;

/// While set, the fake Linear answers HTTP 403 without an authentication
/// error (a transient refusal, not a bad key).
static LINEAR_FORBIDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A fake Linear GraphQL endpoint: the key `lin_api_good` works.
async fn fake_linear() -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/graphql", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let s = s.clone();
            tokio::spawn(async move {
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
                let auth = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("authorization")
                            .then(|| v.trim().to_owned())
                    })
                    .unwrap_or_default();
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                s.lock().unwrap().push(body.clone());
                let q = body["query"].as_str().unwrap_or("");
                let issue: Value = serde_json::from_str(ISSUE).unwrap();
                let (status, resp) = if LINEAR_FORBIDS.load(std::sync::atomic::Ordering::SeqCst) {
                    (403, json!({"errors": [{"message": "Forbidden"}]}))
                } else if auth != "lin_api_good" {
                    (
                        400,
                        json!({"errors": [{"message": "Authentication required", "extensions": {"code": "AUTHENTICATION_ERROR"}}]}),
                    )
                } else if q.contains("comments") {
                    if body["variables"]["id"] == "ENG-404" {
                        (
                            200,
                            json!({"errors": [{"message": "Entity not found", "extensions": {"code": "ENTITY_NOT_FOUND"}}], "data": null}),
                        )
                    } else {
                        let mut full = issue.clone();
                        full["description"] = json!("It fails.");
                        full["comments"] = json!({"nodes": [{"body": "Seen on staging", "createdAt": "2026-01-03T00:00:00Z", "user": {"name": "Ada"}}]});
                        (200, json!({"data": {"issue": full}}))
                    }
                } else if q.contains("searchIssues") {
                    (200, json!({"data": {"searchIssues": {"nodes": [issue]}}}))
                } else if q.contains("assignedIssues") {
                    (
                        200,
                        json!({"data": {"viewer": {"assignedIssues": {"nodes": [issue]}}}}),
                    )
                } else if q.contains("issue(id") {
                    (200, json!({"data": {"issue": issue}}))
                } else if q.contains("issues(") {
                    (200, json!({"data": {"issues": {"nodes": [issue, issue]}}}))
                } else if q.contains("viewer") {
                    (
                        200,
                        json!({"data": {"viewer": {"name": "Octo Cat", "displayName": "octo", "email": "octo@acme.dev"}, "organization": {"name": "Acme"}}}),
                    )
                } else {
                    (400, json!({"errors": [{"message": "unknown query"}]}))
                };
                let body = resp.to_string();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (url, seen)
}

#[tokio::test(flavor = "multi_thread")]
async fn linear_against_a_fake_server() {
    let (url, seen) = fake_linear().await;
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![("MULTIPLEX_LINEAR_API_URL".to_owned(), url)],
    )
    .await;
    assert_eq!(
        env.call("linear.status", json!({})).await,
        json!({"connected": false})
    );
    let e = env.call_err("linear.issues", json!({})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::Unauthenticated));
    let e = env
        .call_err("linear.connect", json!({"apiKey": "lin_api_bad"}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::Unauthenticated));
    let e = env
        .call_err("linear.connect", json!({"apiKey": "has space"}))
        .await;
    assert_eq!(e.code, -32602);
    let st = env
        .call("linear.connect", json!({"apiKey": " lin_api_good "}))
        .await;
    assert_eq!(
        st,
        json!({"connected": true, "viewer": {"name": "Octo Cat", "email": "octo@acme.dev"}, "organization": "Acme"})
    );
    // The key is in the secret store, not SQLite.
    let secrets = std::fs::read_to_string(env.base().join("secrets.json")).unwrap();
    assert!(secrets.contains("build.multiplex.linear/api-key"));
    let db = std::fs::read(env.data.join("multiplex.db")).unwrap();
    assert!(!String::from_utf8_lossy(&db).contains("lin_api_good"));
    assert_eq!(
        env.call("linear.status", json!({})).await["connected"],
        true
    );
    // A 403 without an authentication error keeps the key (last good status).
    LINEAR_FORBIDS.store(true, std::sync::atomic::Ordering::SeqCst);
    let st = env.call("linear.status", json!({})).await;
    LINEAR_FORBIDS.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(st["connected"], true, "{st}");
    let secrets = std::fs::read_to_string(env.base().join("secrets.json")).unwrap();
    assert!(secrets.contains("lin_api_good"), "the key is kept");

    let search = env.call("linear.issues", json!({"query": "login"})).await;
    assert_eq!(search["issues"][0]["identifier"], "ENG-7");
    assert_eq!(search["issues"][0]["team"], "ENG");
    assert_eq!(search["issues"][0]["priority"], 1);
    assert_eq!(search["issues"][0]["updatedAt"], 1_767_323_045_000i64);
    let mine = env
        .call("linear.issues", json!({"assignedToMe": true}))
        .await;
    assert_eq!(mine["issues"].as_array().unwrap().len(), 1);
    let recent = env.call("linear.issues", json!({"limit": 1})).await;
    assert_eq!(recent["issues"].as_array().unwrap().len(), 1);
    let by_id = env.call("linear.issues", json!({"query": "eng-7"})).await;
    assert_eq!(by_id["issues"][0]["id"], "i1");
    {
        let s = seen.lock().unwrap();
        let q = s.last().unwrap();
        assert_eq!(
            q["variables"]["id"], "ENG-7",
            "identifiers are looked up directly"
        );
    }
    let issue = env.call("linear.issue", json!({"id": "ENG-7"})).await;
    let md = issue["markdown"].as_str().unwrap();
    assert!(md.starts_with("# ENG-7: Login fails"), "{md}");
    assert!(md.contains("- State: Todo"));
    assert!(md.contains("It fails."));
    assert!(md.contains("**Ada** (2026-01-03):\n\nSeen on staging"));
    let e = env.call_err("linear.issue", json!({"id": "ENG-404"})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));

    env.call("linear.disconnect", json!({})).await;
    assert_eq!(
        env.call("linear.status", json!({})).await,
        json!({"connected": false})
    );
    let secrets = std::fs::read_to_string(env.base().join("secrets.json")).unwrap();
    assert!(!secrets.contains("lin_api_good"));
}

// ---- CLI ------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cli_commands() {
    let env = TestEnv::start().await;
    let (code, out, _) = cli(&env, &["repo", "list"]);
    assert!(code == 0 && out.contains("no repositories"), "{out}");
    env.repo_id().await;
    let (code, out, err) = cli(&env, &["repo", "list"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("demo"), "{out}");

    let (code, out, err) = cli(
        &env,
        &[
            "--json",
            "workspace",
            "create",
            "demo",
            "--title",
            "From CLI",
        ],
    );
    assert_eq!(code, 0, "{err}");
    let ws: Value = serde_json::from_str(&out).unwrap();
    let id = ws["id"].as_str().unwrap().to_owned();
    let short = format!("W-{}", ws["shortId"]);
    env.wait_ws_state(&id, mx_proto::WorkspaceState::Ready)
        .await;

    let (code, out, _) = cli(&env, &["workspace", "list"]);
    assert_eq!(code, 0);
    assert!(out.contains("From CLI") && out.contains(&short), "{out}");
    // Preview URLs (`preview open` of a real URL would ask the app, so only
    // its refusals run here).
    let (code, out, err) = cli(&env, &["--json", "preview", "list", "-w", &short]);
    assert_eq!(code, 0, "{err}");
    let ports: Value = serde_json::from_str(&out).unwrap();
    assert!(
        ports["defaultUrl"]
            .as_str()
            .unwrap()
            .starts_with("http://localhost:"),
        "{ports}"
    );
    assert_eq!(ports["count"], 10);
    let (code, out, _) = cli(&env, &["preview", "list", "-w", &short]);
    assert_eq!(code, 0);
    assert!(out.starts_with("default   http://localhost:"), "{out}");
    let (code, _, err) = cli(
        &env,
        &["preview", "open", "ftp://example.com", "-w", &short],
    );
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = cli(&env, &["preview", "open", "not a url", "-w", &short]);
    assert_eq!(code, 2, "{err}");
    let (code, _, _) = cli(&env, &["preview", "list", "-w", "W-999"]);
    assert_ne!(code, 0);
    let (code, out, _) = cli(&env, &["workspace", "get", "-w", &short]);
    assert_eq!(code, 0);
    assert!(out.contains(&id), "{out}");
    let (code, _, _) = cli(&env, &["workspace", "rename", "Renamed", "-w", &id]);
    assert_eq!(code, 0);
    assert_eq!(env.workspace(&id).await.title, "Renamed");
    let (code, _, err) = cli(
        &env,
        &["workspace", "status", "--set", "in-review", "-w", &id],
    );
    assert_eq!(code, 0, "{err}");
    let (code, out, _) = cli(&env, &["--json", "workspace", "status", "-w", &id]);
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["status"],
        "inReview"
    );
    // Inside a workspace, -w is optional.
    let (code, out, _) = cli_env(
        &env,
        &["--json", "workspace", "get"],
        &[("MULTIPLEX_WORKSPACE_ID", &id)],
    );
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["id"],
        id.as_str()
    );
    // Outside one, it is a usage error.
    let (code, _, err) = cli(&env, &["workspace", "get"]);
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = cli(&env, &["workspace", "get", "-w", "nope"]);
    assert_eq!(code, 4, "{err}");

    let (code, _, err) = cli(&env, &["session", "create", "-w", &id, "--title", "Second"]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = cli(&env, &["--json", "session", "list", "-w", &id]);
    assert_eq!(code, 0, "{err}");
    let sessions: Value = serde_json::from_str(&out).unwrap();
    assert!(
        sessions
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["title"] == "Second"),
        "{sessions}"
    );
    let (code, _, err) = cli(&env, &["session", "rename", "Third", "-w", &id]);
    assert_eq!(code, 0, "{err}");
    let (code, _, _) = cli(&env, &["session", "tail", "--no-follow", "-w", &id]);
    assert_eq!(code, 0);

    let (code, _, err) = cli(&env, &["section", "create", "Review"]);
    assert_eq!(code, 0, "{err}");
    let (code, out, _) = cli(&env, &["section", "list"]);
    assert!(code == 0 && out.contains("Review"), "{out}");
    let (code, _, _) = cli(&env, &["section", "delete", "Review"]);
    assert_eq!(code, 0);
    let (code, _, _) = cli(&env, &["section", "delete", "Review"]);
    assert_eq!(code, 4);

    let (code, _, err) = cli(&env, &["env", "set", "API_URL", "http://x"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, _) = cli(
        &env,
        &[
            "env", "set", "TOKEN", "s3cret", "--secret", "--repo", "demo",
        ],
    );
    assert_eq!(code, 0);
    let (code, out, _) = cli(&env, &["env", "get", "API_URL"]);
    assert!(code == 0 && out.contains("API_URL=http://x"), "{out}");
    let (code, out, _) = cli(&env, &["env", "get", "--repo", "demo"]);
    assert!(
        code == 0 && out.contains("TOKEN=********") && !out.contains("s3cret"),
        "{out}"
    );
    let (code, _, _) = cli(&env, &["env", "get", "MISSING"]);
    assert_eq!(code, 4);

    let (code, out, _) = cli(&env, &["auth", "status"]);
    assert_eq!(code, 3);
    assert!(out.contains("signed out"));
    let (code, _, _) = cli(&env, &["call", "state.get", "{nope"]);
    assert_eq!(code, 2);
    let (code, _, _) = cli(&env, &["call", "no.such.method"]);
    assert_eq!(code, 2);

    let (code, _, err) = cli(&env, &["workspace", "archive", "-w", &id]);
    assert_eq!(code, 0, "{err}");
    env.wait_ws_state(&id, mx_proto::WorkspaceState::Archived)
        .await;
    let (code, out, _) = cli(&env, &["workspace", "list"]);
    assert!(code == 0 && !out.contains("Renamed"), "{out}");
    let (code, out, _) = cli(&env, &["workspace", "list", "--all"]);
    assert!(code == 0 && out.contains("Renamed"), "{out}");
}
