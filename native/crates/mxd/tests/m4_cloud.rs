//! M4 cloud area against a local fake cloud (no network, no Keychain):
//! org settings and managed settings (forced values, refusals, the
//! permission-mode clamp, uplink refetch, offline cache), org MCP servers,
//! snippets and templates, and artifact publishing (versions, visibility,
//! comments, every §6.4.7 error kind).

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TestEnv;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

const ORG: &str = "org-1";
const ME: &str = "user-1";

// ---- the fake cloud ------------------------------------------------------------------

#[derive(Default)]
struct Cloud {
    requests: Vec<(String, String, Value)>,
    /// The caller's role in ORG ("owner" | "admin" | "member").
    role: String,
    /// Drop every HTTP connection (the cloud is unreachable).
    offline: bool,
    settings: Value,
    mcp: Vec<Value>,
    snippets: Vec<Value>,
    templates: Vec<(Value, String)>,
    /// id → (artifact, [html per version], comments)
    artifacts: HashMap<String, (Value, Vec<String>, Vec<Value>)>,
    /// Artifacts owned by someone else (setVisibility answers 403).
    foreign: Vec<String>,
    uplinks: Vec<mpsc::UnboundedSender<Message>>,
    next: u64,
}

struct Fake {
    url: String,
    cloud: Arc<Mutex<Cloud>>,
}

impl Fake {
    fn with<T>(&self, f: impl FnOnce(&mut Cloud) -> T) -> T {
        f(&mut self.cloud.lock().unwrap())
    }

    /// Sends a `team` event to every connected uplink.
    fn push_team(&self, data: Value) {
        let c = self.cloud.lock().unwrap();
        for tx in &c.uplinks {
            let _ = tx.send(Message::Text(
                json!({"type": "event", "topic": "team", "offset": 1, "data": data})
                    .to_string()
                    .into(),
            ));
        }
    }

    fn count(&self, method: &str, prefix: &str) -> usize {
        self.with(|c| {
            c.requests
                .iter()
                .filter(|(m, p, _)| m == method && p.starts_with(prefix))
                .count()
        })
    }
}

async fn fake_cloud() -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cloud = Arc::new(Mutex::new(Cloud {
        role: "admin".into(),
        settings: json!({"managed": {}, "prompts": {}, "updatedAt": 0}),
        ..Default::default()
    }));
    let c = cloud.clone();
    let base = url.clone();
    tokio::spawn(async move {
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let mut peek = [0u8; 32];
            let n = sock.peek(&mut peek).await.unwrap_or(0);
            if peek[..n].starts_with(b"GET /v1/uplink") {
                tokio::spawn(uplink(sock, c.clone()));
            } else {
                tokio::spawn(http(sock, c.clone(), base.clone()));
            }
        }
    });
    Fake { url, cloud }
}

async fn http(mut sock: TcpStream, cloud: Arc<Mutex<Cloud>>, base: String) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 65536];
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
    if cloud.lock().unwrap().offline && !head.starts_with("POST /v1/auth") {
        // Unreachable: close without an answer.
        return;
    }
    let first = head.lines().next().unwrap_or("").to_owned();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let (status, resp) = route(&cloud, &base, &method, &path, &body);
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

fn query(path: &str, key: &str) -> Option<String> {
    let q = path.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| v.to_owned())
    })
}

fn route(cloud: &Mutex<Cloud>, base: &str, method: &str, path: &str, body: &Value) -> (u16, Value) {
    let mut c = cloud.lock().unwrap();
    c.requests
        .push((method.to_owned(), path.to_owned(), body.clone()));
    let route = path.split('?').next().unwrap_or("").to_owned();
    let segs: Vec<&str> = route.split('/').collect();
    let tokens = json!({
        "accessToken": "access-1", "refreshToken": "mxr_refresh_token_1", "expiresIn": 900, "tokenType": "Bearer",
        "user": {"id": ME, "login": "octo", "name": "Octo Cat", "avatarUrl": null},
        "deviceId": "device-session-1"
    });
    let admin = c.role != "member";
    let forbidden = || {
        err(
            403,
            "INSUFFICIENT_ROLE",
            "Only an owner or admin can do this.",
        )
    };
    c.next += 1;
    let n = c.next;
    match (method, segs.as_slice()) {
        ("POST", ["", "v1", "auth", "token" | "refresh"]) => (200, tokens),
        ("POST", ["", "v1", "auth", "signout"]) => (200, json!({})),
        ("POST", ["", "v1", "sync", "push"]) => (200, json!({"accepted": 0, "revision": 1})),
        ("GET", ["", "v1", "sync", "pull"]) => {
            (200, json!({"changes": [], "revision": 0, "hasMore": false}))
        }
        ("GET", ["", "v1", "me"]) => (
            200,
            json!({"user": {"id": ME, "login": "octo", "name": "Octo Cat", "avatarUrl": null},
                   "orgs": [{"id": ME, "name": "octo", "kind": "personal", "plan": "free", "role": "owner"},
                            {"id": ORG, "name": "Acme", "kind": "team", "plan": "team", "role": c.role}],
                   "devices": []}),
        ),
        // ---- org settings and content
        (_, ["", "v1", "orgs", org, ..]) if *org != ORG => {
            err(404, "ORG_NOT_FOUND", "No such organization.")
        }
        ("GET", ["", "v1", "orgs", _, "settings"]) => (200, c.settings.clone()),
        ("PATCH", ["", "v1", "orgs", _, "settings"]) => {
            if !admin {
                return forbidden();
            }
            if let Some(m) = body.get("managed") {
                c.settings["managed"] = m.clone();
            }
            if let Some(p) = body.get("prompts") {
                c.settings["prompts"] = p.clone();
            }
            c.settings["updatedAt"] = json!(n);
            c.settings["updatedBy"] = json!("octo");
            (200, c.settings.clone())
        }
        ("GET", ["", "v1", "orgs", _, "mcp-servers"]) => (200, json!({"servers": c.mcp})),
        ("POST", ["", "v1", "orgs", _, "mcp-servers"]) => {
            if !admin {
                return forbidden();
            }
            if c.mcp.iter().any(|s| s["name"] == body["name"]) {
                return err(
                    409,
                    "DUPLICATE_NAME",
                    "An MCP server with this name already exists.",
                );
            }
            let s = json!({"id": format!("mcp-{n}"), "orgId": ORG, "name": body["name"], "url": body["url"],
                           "transport": body["transport"], "auth": body["auth"], "updatedAt": n});
            c.mcp.push(s.clone());
            (201, s)
        }
        ("DELETE", ["", "v1", "orgs", _, "mcp-servers", id]) => {
            if !admin {
                return forbidden();
            }
            let before = c.mcp.len();
            c.mcp.retain(|s| s["id"] != *id);
            if c.mcp.len() == before {
                return err(404, "MCP_SERVER_NOT_FOUND", "No such MCP server.");
            }
            (200, json!({}))
        }
        ("GET", ["", "v1", "orgs", _, "snippets"]) => (200, json!({"snippets": c.snippets})),
        ("POST", ["", "v1", "orgs", _, "snippets"]) => {
            if !admin {
                return forbidden();
            }
            let mut s = json!({"id": format!("os-{n}"), "name": body["name"], "body": body["body"],
                               "createdAt": n, "updatedAt": n, "source": "org", "orgId": ORG});
            if body["keyword"].is_string() {
                s["keyword"] = body["keyword"].clone();
            }
            c.snippets.push(s.clone());
            (201, s)
        }
        ("PATCH", ["", "v1", "orgs", _, "snippets", id]) => {
            if !admin {
                return forbidden();
            }
            let Some(s) = c.snippets.iter_mut().find(|s| s["id"] == *id) else {
                return err(404, "SNIPPET_NOT_FOUND", "No such snippet.");
            };
            s["name"] = body["name"].clone();
            s["body"] = body["body"].clone();
            (200, s.clone())
        }
        ("DELETE", ["", "v1", "orgs", _, "snippets", id]) => {
            if !admin {
                return forbidden();
            }
            c.snippets.retain(|s| s["id"] != *id);
            (200, json!({}))
        }
        ("GET", ["", "v1", "orgs", _, "templates"]) => (
            200,
            json!({"templates": c.templates.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>()}),
        ),
        ("GET", ["", "v1", "orgs", _, "templates", id]) => {
            match c.templates.iter().find(|(t, _)| t["id"] == *id) {
                Some((t, html)) => {
                    let mut t = t.clone();
                    t["html"] = json!(html);
                    (200, t)
                }
                None => err(404, "TEMPLATE_NOT_FOUND", "No such template."),
            }
        }
        ("POST", ["", "v1", "orgs", _, "templates"]) => {
            if !admin {
                return forbidden();
            }
            let t = json!({"id": format!("tpl-{n}"), "orgId": ORG, "name": body["name"], "updatedAt": n});
            c.templates
                .push((t.clone(), body["html"].as_str().unwrap_or("").to_owned()));
            (201, t)
        }
        ("PATCH", ["", "v1", "orgs", _, "templates", id]) => {
            if !admin {
                return forbidden();
            }
            let Some((t, html)) = c.templates.iter_mut().find(|(t, _)| t["id"] == *id) else {
                return err(404, "TEMPLATE_NOT_FOUND", "No such template.");
            };
            t["name"] = body["name"].clone();
            if let Some(h) = body["html"].as_str() {
                *html = h.to_owned();
            }
            (200, t.clone())
        }
        ("DELETE", ["", "v1", "orgs", _, "templates", id]) => {
            if !admin {
                return forbidden();
            }
            c.templates.retain(|(t, _)| t["id"] != *id);
            (200, json!({}))
        }
        // ---- artifacts
        ("POST", ["", "v1", "artifacts"]) => {
            let org = body["orgId"].as_str().unwrap_or("");
            if org != ORG && org != ME {
                return err(404, "ORG_NOT_FOUND", "No such organization.");
            }
            if org == ME && body["visibility"] == "org" {
                return err(
                    409,
                    "PERSONAL_ORG",
                    "A personal organization has no members.",
                );
            }
            let id = format!("0190f0a0-0000-7000-8000-{n:012}");
            let a = json!({"id": id, "orgId": org, "ownerId": ME, "ownerLogin": "octo", "title": body["title"],
                           "visibility": body["visibility"], "version": 1, "url": format!("{base}/a/{id}"),
                           "comments": 0, "createdAt": n, "updatedAt": n});
            c.artifacts.insert(
                id,
                (
                    a.clone(),
                    vec![body["html"].as_str().unwrap_or("").to_owned()],
                    vec![],
                ),
            );
            (201, a)
        }
        ("GET", ["", "v1", "artifacts"]) => {
            let scope = query(path, "scope").unwrap_or_else(|| "mine".into());
            let list: Vec<Value> = c
                .artifacts
                .values()
                .map(|(a, _, _)| a.clone())
                .filter(|a| scope == "mine" || a["visibility"] != "private")
                .collect();
            (200, json!({"artifacts": list}))
        }
        (_, ["", "v1", "artifacts", id, rest @ ..]) => {
            let id = (*id).to_owned();
            let foreign = c.foreign.contains(&id);
            let Some((a, versions, comments)) = c.artifacts.get_mut(&id) else {
                return err(404, "ARTIFACT_NOT_FOUND", "No such artifact.");
            };
            let not_owner = || {
                err(
                    403,
                    "NOT_OWNER",
                    "Only the person who published this artifact can do this.",
                )
            };
            match (method, rest) {
                ("POST", ["versions"]) => {
                    if foreign {
                        return not_owner();
                    }
                    versions.push(body["html"].as_str().unwrap_or("").to_owned());
                    a["version"] = json!(versions.len());
                    a["updatedAt"] = json!(n);
                    (200, a.clone())
                }
                ("GET", ["versions"]) => (
                    200,
                    json!({"versions": (1..=versions.len()).rev().map(|v| json!({"version": v, "size": versions[v - 1].len(), "sha256": "x", "createdAt": v, "createdBy": "octo"})).collect::<Vec<_>>()}),
                ),
                ("GET", ["content"]) => {
                    let v: usize = query(path, "version")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(versions.len());
                    match versions.get(v.wrapping_sub(1)) {
                        Some(h) => (200, json!({"html": h, "version": v, "sha256": "x"})),
                        None => err(404, "VERSION_NOT_FOUND", "No such version."),
                    }
                }
                ("PATCH", []) => {
                    if foreign {
                        return not_owner();
                    }
                    for k in ["visibility", "title"] {
                        if let Some(v) = body.get(k) {
                            a[k] = v.clone();
                        }
                    }
                    (200, a.clone())
                }
                ("DELETE", []) => {
                    if foreign {
                        return not_owner();
                    }
                    c.artifacts.remove(&id);
                    (200, json!({}))
                }
                ("GET", ["comments"]) => (200, json!({"comments": comments})),
                ("POST", ["comments"]) => {
                    let cm = json!({"id": format!("c-{n}"), "artifactId": id, "version": body["version"], "userId": ME,
                                    "login": "octo", "body": body["body"], "createdAt": n});
                    comments.push(cm.clone());
                    a["comments"] = json!(comments.len());
                    (201, cm)
                }
                ("PATCH", ["comments", cid]) => {
                    let Some(cm) = comments.iter_mut().find(|x| x["id"] == *cid) else {
                        return err(404, "COMMENT_NOT_FOUND", "No such comment.");
                    };
                    if body["resolved"] == true {
                        cm["resolvedAt"] = json!(n);
                    } else {
                        cm.as_object_mut().unwrap().remove("resolvedAt");
                    }
                    (200, cm.clone())
                }
                _ => err(404, "NOT_FOUND", "No such route."),
            }
        }
        _ => err(404, "NOT_FOUND", "No such route."),
    }
}

/// The UserHub: welcome, then events pushed by the test.
async fn uplink(sock: TcpStream, cloud: Arc<Mutex<Cloud>>) {
    let Ok(ws) = tokio_tungstenite::accept_async(sock).await else {
        return;
    };
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
    cloud.lock().unwrap().uplinks.push(tx.clone());
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if sink.send(m).await.is_err() {
                return;
            }
        }
    });
    while let Some(Ok(msg)) = stream.next().await {
        let Message::Text(t) = msg else { continue };
        let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
        match v["type"].as_str() {
            Some("hello") => {
                let _ = tx.send(Message::Text(
                    json!({"type": "welcome", "revision": 0}).to_string().into(),
                ));
            }
            Some("subscribe") => {
                let _ = tx.send(Message::Text(
                    json!({"type": "subscribed", "topics": v["topics"]})
                        .to_string()
                        .into(),
                ));
            }
            Some("ping") => {
                let _ = tx.send(Message::Text(json!({"type": "pong"}).to_string().into()));
            }
            _ => {}
        }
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

async fn sign_in(env: &TestEnv) {
    let start = env.call("account.signInStart", json!({})).await;
    let state = query_param(start["url"].as_str().unwrap(), "state");
    env.call(
        "account.signInComplete",
        json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
    )
    .await;
}

async fn signed_in(fake: &Fake) -> TestEnv {
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![("MULTIPLEX_API_URL".to_owned(), fake.url.clone())],
    )
    .await;
    sign_in(&env).await;
    env
}

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn reason(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

async fn settings(env: &TestEnv) -> Value {
    env.call("state.get", json!({})).await["settings"].clone()
}

/// Makes ORG the active org and waits until its settings are cached.
async fn activate_org(env: &TestEnv, fake: &Fake) {
    let before = fake.count("GET", "/v1/orgs/org-1/settings");
    env.call("settings.update", json!({"activeOrgId": ORG}))
        .await;
    env.until("org settings fetched", || async {
        (fake.count("GET", "/v1/orgs/org-1/settings") > before).then_some(())
    })
    .await;
    // The fetch's cache write lands right after the response.
    tokio::time::sleep(Duration::from_millis(200)).await;
}

// ---- tests ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn features_and_signed_out_errors() {
    let fake = fake_cloud().await;
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![("MULTIPLEX_API_URL".to_owned(), fake.url.clone())],
    )
    .await;
    for f in [
        "orgSettings",
        "managedSettings",
        "orgContent",
        "artifactPublishing",
    ] {
        assert!(env.hello.features.iter().any(|x| x == f), "{f}");
    }
    for (m, p) in [
        ("org.settings", json!({"orgId": ORG})),
        (
            "org.saveSnippet",
            json!({"orgId": ORG, "name": "x", "body": "y"}),
        ),
        ("artifact.published", json!({"scope": "mine"})),
        (
            "artifact.publish",
            json!({"workspaceId": "w", "path": ".multiplex/a.html", "visibility": "private"}),
        ),
    ] {
        let e = env.call_err(m, p).await;
        assert_eq!(reason(&e).as_deref(), Some("UNAUTHENTICATED"), "{m}: {e:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_settings_apply_lock_and_clamp() {
    let fake = fake_cloud().await;
    fake.with(|c| {
        c.settings = json!({"managed": {"maxPermissionMode": "acceptEdits", "enterprisePrivacy": true,
                                        "defaultModel": "opus", "allowAgentsUsePreviews": false},
                            "prompts": {"general": "Org rule."}, "updatedAt": 5});
    });
    let env = signed_in(&fake).await;
    env.call(
        "settings.update",
        json!({"defaultPermissionMode": "bypassPermissions", "enterprisePrivacy": false}),
    )
    .await;
    activate_org(&env, &fake).await;

    let s = env
        .until("managed settings", || async {
            let s = settings(&env).await;
            s.get("managed").is_some().then_some(s)
        })
        .await;
    assert_eq!(s["managed"]["orgId"], ORG);
    assert_eq!(s["managed"]["orgName"], "Acme");
    assert_eq!(s["managed"]["maxPermissionMode"], "acceptEdits");
    let keys: Vec<&str> = s["managed"]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k.as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "defaultPermissionMode",
            "enterprisePrivacy",
            "allowAgentsUsePreviews",
            "defaultModel"
        ]
    );
    // Forced values override the stored ones.
    assert_eq!(s["defaultPermissionMode"], "acceptEdits");
    assert_eq!(s["enterprisePrivacy"], true);
    assert_eq!(s["defaultModel"], "opus");

    // Locked keys refuse changes; allowed values pass.
    let e = env
        .call_err(
            "settings.update",
            json!({"defaultPermissionMode": "bypassPermissions"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("managed"), "{e:?}");
    assert!(e.message.contains("Acme"), "{}", e.message);
    let e = env
        .call_err("settings.update", json!({"enterprisePrivacy": false}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("managed"));
    let e = env
        .call_err("settings.update", json!({"defaultModel": "haiku"}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("managed"));
    let ok = env
        .call("settings.update", json!({"defaultPermissionMode": "plan"}))
        .await;
    assert_eq!(ok["defaultPermissionMode"], "plan");
    assert!(ok.get("managed").is_some(), "{ok}");

    // Sessions are clamped to the org's limit.
    let (_ws, sid) = env.ready_session().await;
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": sid, "permissionMode": "bypassPermissions"}),
        )
        .await;
    assert_eq!(s["permissionMode"], "acceptEdits", "{s}");

    // Switching to the personal org lifts every lock.
    env.call("settings.update", json!({"activeOrgId": ME}))
        .await;
    let s = settings(&env).await;
    assert!(s.get("managed").is_none(), "{s}");
    env.call(
        "settings.update",
        json!({"defaultPermissionMode": "bypassPermissions"}),
    )
    .await;
}

/// The forced values bind the daemon itself, not only what clients see:
/// privacy drops MCP servers, the agent workspace gate refuses, the model
/// list and new sessions follow the org's defaults.
#[tokio::test(flavor = "multi_thread")]
async fn managed_settings_are_enforced_by_the_daemon() {
    let fake = fake_cloud().await;
    fake.with(|c| {
        c.settings = json!({"managed": {"enterprisePrivacy": true, "allowAgentsEditWorkspaces": false,
                                        "defaultModel": "scripted-fast", "defaultPermissionMode": "plan"},
                            "prompts": {}, "updatedAt": 3});
    });
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![
            ("MULTIPLEX_API_URL".to_owned(), fake.url.clone()),
            (
                "MULTIPLEX_INTERNAL_AGENT_TEST_HOOKS".to_owned(),
                "1".to_owned(),
            ),
        ],
    )
    .await;
    sign_in(&env).await;
    // The stored values are the opposite of the org's.
    env.call(
        "settings.update",
        json!({"enterprisePrivacy": false, "allowAgentsEditWorkspaces": true,
               "defaultModel": "default", "defaultPermissionMode": "bypassPermissions"}),
    )
    .await;
    env.call(
        "mcp.add",
        json!({"name": "docs", "url": "https://docs.example/mcp", "auth": "none"}),
    )
    .await;
    let repo = env.repo_id().await;
    let ws = env.call("workspace.create", json!({"repoId": repo})).await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&wid, mx_proto::WorkspaceState::Ready)
        .await;
    let s = env
        .call(
            "session.create",
            json!({"workspaceId": wid, "permissionMode": "bypassPermissions"}),
        )
        .await;
    let sid = s["id"].as_str().unwrap().to_owned();
    let extras = |sid: String| {
        let env = &env;
        async move {
            env.call("agent.internalSessionExtras", json!({"sessionId": sid}))
                .await
        }
    };
    // Unmanaged (personal org): the stored values apply.
    assert_eq!(extras(sid.clone()).await["mcpServers"], json!(["docs"]));
    let m = env.call("models.list", json!({})).await;
    assert_eq!(m["defaultModelId"], "default", "{m}");

    activate_org(&env, &fake).await;
    env.until("managed settings", || async {
        settings(&env).await.get("managed").is_some().then_some(())
    })
    .await;

    // Enterprise privacy: no MCP servers reach the session.
    assert_eq!(extras(sid.clone()).await["mcpServers"], json!([]));
    // Agents may not create, rename or archive workspaces.
    let r = env
        .call(
            "agent.internalToolCall",
            json!({"sessionId": sid, "tool": "CreateWorkspace",
                   "input": {"repoId": repo, "task": "Try another approach"}}),
        )
        .await;
    assert_eq!(r["isError"], true, "{r}");
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("doesn't let agents manage workspaces"),
        "{r}"
    );
    // The org's default model and permission mode.
    let m = env.call("models.list", json!({})).await;
    assert_eq!(m["defaultModelId"], "scripted-fast", "{m}");
    // (A new tab inherits the active chat's mode, so use a fresh workspace.)
    let ws2 = env.call("workspace.create", json!({"repoId": repo})).await;
    let wid2 = ws2["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&wid2, mx_proto::WorkspaceState::Ready)
        .await;
    let s = env
        .call("session.create", json!({"workspaceId": wid2}))
        .await;
    assert_eq!(s["permissionMode"], "plan", "{s}");
    // The stored values are untouched (leaving the org restores them).
    env.call("settings.update", json!({"activeOrgId": ME}))
        .await;
    let s = settings(&env).await;
    assert_eq!(s["enterprisePrivacy"], false);
    assert_eq!(s["allowAgentsEditWorkspaces"], true);
    assert_eq!(s["defaultModel"], "default");
    assert_eq!(extras(sid).await["mcpServers"], json!(["docs"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn uplink_event_refetches_settings() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake).await;
    activate_org(&env, &fake).await;
    assert!(settings(&env).await.get("managed").is_none());
    // An admin elsewhere locks privacy; the uplink tells this daemon.
    fake.with(|c| {
        c.settings = json!({"managed": {"enterprisePrivacy": true}, "prompts": {}, "updatedAt": 9});
    });
    env.until("uplink connected", || async {
        (!fake.with(|c| c.uplinks.is_empty())).then_some(())
    })
    .await;
    fake.push_team(json!({"kind": "org.settings", "orgId": ORG}));
    let s = env
        .until("refetched settings", || async {
            let s = settings(&env).await;
            s.get("managed").is_some().then_some(s)
        })
        .await;
    assert_eq!(s["managed"]["keys"], json!(["enterprisePrivacy"]));
    assert_eq!(s["enterprisePrivacy"], true);
    // Content events refetch that content.
    fake.with(|c| {
        c.snippets.push(
            json!({"id": "os-9", "name": "Pushed", "body": "b", "createdAt": 1, "updatedAt": 1}),
        );
    });
    fake.push_team(json!({"kind": "org.snippets", "orgId": ORG}));
    env.until("pushed snippet", || async {
        let l = env.call("snippets.list", json!({})).await;
        l["snippets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "os-9" && s["source"] == "org")
            .then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn org_settings_roles_personal_and_offline() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake).await;
    activate_org(&env, &fake).await;

    // Admin writes; the result and the cache follow.
    let r = env
        .call(
            "org.updateSettings",
            json!({"orgId": ORG, "managed": {"maxPermissionMode": "default"}, "prompts": {"general": "Be kind."}}),
        )
        .await;
    assert_eq!(r["managed"]["maxPermissionMode"], "default");
    assert_eq!(r["prompts"]["general"], "Be kind.");
    assert_eq!(
        settings(&env).await["managed"]["maxPermissionMode"],
        "default"
    );
    let read = env.call("org.settings", json!({"orgId": ORG})).await;
    assert_eq!(read["updatedBy"], "octo");
    assert!(read.get("stale").is_none());

    // Members may not write.
    fake.with(|c| c.role = "member".into());
    let e = env
        .call_err("org.updateSettings", json!({"orgId": ORG, "prompts": {}}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("insufficientRole"), "{e:?}");
    let e = env
        .call_err(
            "org.saveMcpServer",
            json!({"orgId": ORG, "name": "x", "url": "https://x.example", "transport": "http", "auth": "none"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("insufficientRole"));

    // Personal org: empty reads, refused writes; unknown org: NOT_FOUND.
    let p = env.call("org.settings", json!({"orgId": ME})).await;
    assert_eq!(p["managed"], json!({}));
    let e = env
        .call_err("org.updateSettings", json!({"orgId": ME, "prompts": {}}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("personalOrg"));
    let e = env
        .call_err(
            "org.saveSnippet",
            json!({"orgId": ME, "name": "x", "body": "y"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("personalOrg"));
    let e = env
        .call_err("org.settings", json!({"orgId": "org-x"}))
        .await;
    assert_eq!(reason(&e).as_deref(), Some("NOT_FOUND"), "{e:?}");

    // Offline: reads answer from the cache, marked stale; writes refuse.
    fake.with(|c| c.offline = true);
    let s = env.call("org.settings", json!({"orgId": ORG})).await;
    assert_eq!(s["stale"], true);
    assert_eq!(s["managed"]["maxPermissionMode"], "default");
    let sn = env.call("org.snippets", json!({"orgId": ORG})).await;
    assert_eq!(sn["stale"], true);
    let e = env
        .call_err("org.updateSettings", json!({"orgId": ORG, "prompts": {}}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("offline"));
    // Managed settings still apply from the cache.
    assert_eq!(
        settings(&env).await["managed"]["maxPermissionMode"],
        "default"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn org_content_crud_and_validation() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake).await;
    activate_org(&env, &fake).await;

    // Snippets reach snippets.list as read-only org snippets.
    let s = env
        .call(
            "org.saveSnippet",
            json!({"orgId": ORG, "name": "Review", "keyword": "review", "body": "Review it."}),
        )
        .await;
    assert_eq!(s["source"], "org");
    let list = env.call("snippets.list", json!({})).await;
    let org_snips: Vec<&Value> = list["snippets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["source"] == "org")
        .collect();
    assert_eq!(org_snips.len(), 1, "{list}");
    assert_eq!(org_snips[0]["orgId"], ORG);
    let e = env
        .call_err("snippets.delete", json!({"id": s["id"]}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("orgSnippet"));
    let e = env
        .call_err(
            "org.saveSnippet",
            json!({"orgId": ORG, "name": "x", "keyword": "Bad Key", "body": "y"}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let renamed = env
        .call(
            "org.saveSnippet",
            json!({"orgId": ORG, "id": s["id"], "name": "Review 2", "body": "Again."}),
        )
        .await;
    assert_eq!(renamed["name"], "Review 2");
    env.call("org.deleteSnippet", json!({"orgId": ORG, "id": s["id"]}))
        .await;
    assert!(
        env.call("org.snippets", json!({"orgId": ORG})).await["snippets"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // MCP servers: https only, unique names.
    let e = env
        .call_err(
            "org.saveMcpServer",
            json!({"orgId": ORG, "name": "linear", "url": "http://mcp.linear.app", "transport": "sse", "auth": "oauth"}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let m = env
        .call(
            "org.saveMcpServer",
            json!({"orgId": ORG, "name": "linear", "url": "https://mcp.linear.app/sse", "transport": "sse", "auth": "oauth"}),
        )
        .await;
    assert_eq!(m["orgId"], ORG);
    let e = env
        .call_err(
            "org.saveMcpServer",
            json!({"orgId": ORG, "name": "linear", "url": "https://other.example", "transport": "http", "auth": "none"}),
        )
        .await;
    assert_eq!(e.code, -32602, "{e:?}");
    assert_eq!(kind(&e).as_deref(), Some("duplicateName"));
    let servers = env.call("org.mcpServers", json!({"orgId": ORG})).await;
    assert_eq!(servers["servers"].as_array().unwrap().len(), 1);
    let e = env
        .call_err("org.deleteMcpServer", json!({"orgId": ORG, "id": "nope"}))
        .await;
    assert_eq!(reason(&e).as_deref(), Some("NOT_FOUND"));
    env.call("org.deleteMcpServer", json!({"orgId": ORG, "id": m["id"]}))
        .await;

    // Templates: ≤ 512 KiB; the daemon serves their HTML to the agent.
    let e = env
        .call_err(
            "org.saveTemplate",
            json!({"orgId": ORG, "name": "Big", "html": "x".repeat(512 * 1024 + 1)}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("tooLarge"));
    let t = env
        .call(
            "org.saveTemplate",
            json!({"orgId": ORG, "name": "Report", "description": "Weekly", "html": "<h1>{{title}}</h1>"}),
        )
        .await;
    let list = env.call("org.templates", json!({"orgId": ORG})).await;
    assert_eq!(list["templates"][0]["id"], t["id"]);
    // Renaming without HTML keeps the HTML.
    let renamed = env
        .call(
            "org.saveTemplate",
            json!({"orgId": ORG, "id": t["id"], "name": "Weekly report", "html": ""}),
        )
        .await;
    assert_eq!(renamed["name"], "Weekly report");
    let patch = fake.with(|c| {
        c.requests
            .iter()
            .rev()
            .find(|(m, p, _)| m == "PATCH" && p.contains("/templates/"))
            .map(|(_, _, b)| b.clone())
            .unwrap()
    });
    assert!(patch.get("html").is_none(), "{patch}");
    assert_eq!(
        fake.with(|c| c.templates[0].1.clone()),
        "<h1>{{title}}</h1>"
    );
    // One template with its HTML (the editor's prefill).
    let one = env
        .call("org.template", json!({"orgId": ORG, "id": t["id"]}))
        .await;
    assert_eq!(one["id"], t["id"]);
    assert_eq!(one["name"], "Weekly report");
    assert_eq!(one["html"], "<h1>{{title}}</h1>");
    let e = env
        .call_err("org.template", json!({"orgId": ORG, "id": "nope"}))
        .await;
    assert_eq!(reason(&e).as_deref(), Some("NOT_FOUND"), "{e:?}");
    env.call("org.deleteTemplate", json!({"orgId": ORG, "id": t["id"]}))
        .await;
    assert!(
        env.call("org.templates", json!({"orgId": ORG})).await["templates"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn artifact_publishing() {
    let fake = fake_cloud().await;
    let env = signed_in(&fake).await;
    let (ws, _sid) = env.ready_session().await;
    let dir = std::path::Path::new(&ws.path).join(".multiplex/artifacts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("report.html"),
        "<title>Q3 Report</title><h1>v1</h1>",
    )
    .unwrap();
    std::fs::write(dir.join("notes.md"), "# Notes\n\n- one\n- **two**\n").unwrap();
    std::fs::write(dir.join("pic.png"), "png").unwrap();
    std::fs::write(dir.join("big.html"), "x".repeat(2 * 1024 * 1024 + 1)).unwrap();
    std::fs::write(std::path::Path::new(&ws.path).join("index.html"), "<p>").unwrap();
    let publish =
        |path: &str, vis: &str| json!({"workspaceId": ws.id, "path": path, "visibility": vis});

    // Errors first.
    let e = env
        .call_err("artifact.publish", publish("index.html", "private"))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("path"));
    let e = env
        .call_err(
            "artifact.publish",
            publish(".multiplex/../index.html", "private"),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("path"));
    let e = env
        .call_err(
            "artifact.publish",
            publish(".multiplex/artifacts/pic.png", "private"),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("fileType"));
    let e = env
        .call_err(
            "artifact.publish",
            publish(".multiplex/artifacts/big.html", "private"),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("tooLarge"));
    let e = env
        .call_err(
            "artifact.publish",
            publish(".multiplex/artifacts/missing.html", "private"),
        )
        .await;
    assert_eq!(reason(&e).as_deref(), Some("NOT_FOUND"));
    // No team org active: "org" visibility has no one to share with.
    let e = env
        .call_err(
            "artifact.publish",
            publish(".multiplex/artifacts/report.html", "org"),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("personalOrg"));

    // Publish, then publish again: version 2 of the same artifact.
    let a1 = env
        .call(
            "artifact.publish",
            publish(".multiplex/artifacts/report.html", "private"),
        )
        .await;
    assert_eq!(a1["version"], 1);
    assert_eq!(a1["title"], "Q3 Report");
    assert_eq!(a1["workspaceId"], ws.id.as_str());
    assert_eq!(a1["path"], ".multiplex/artifacts/report.html");
    assert_eq!(a1["orgId"], ME);
    std::fs::write(
        dir.join("report.html"),
        "<title>Q3 Report</title><h1>v2</h1>",
    )
    .unwrap();
    let a2 = env
        .call(
            "artifact.publish",
            publish(".multiplex/artifacts/report.html", "public"),
        )
        .await;
    assert_eq!(a2["id"], a1["id"]);
    assert_eq!(a2["version"], 2);
    assert_eq!(a2["visibility"], "public");
    let id = a1["id"].as_str().unwrap().to_owned();
    // It ran as a job.
    let jobs = env
        .call(
            "job.list",
            json!({"kind": "artifactPublish", "includeFinished": true}),
        )
        .await;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2, "{jobs}");

    // Markdown is rendered to a page.
    let md = env
        .call(
            "artifact.publish",
            publish(".multiplex/artifacts/notes.md", "private"),
        )
        .await;
    assert_eq!(md["title"], "Notes");
    let html = fake.with(|c| c.artifacts[md["id"].as_str().unwrap()].1[0].clone());
    assert!(html.starts_with("<!doctype html>"), "{html}");
    assert!(html.contains("<li><strong>two</strong></li>"), "{html}");

    // Listing knows which workspace file each one came from.
    let mine = env
        .call("artifact.published", json!({"scope": "mine"}))
        .await;
    let mine = mine["artifacts"].as_array().unwrap();
    assert_eq!(mine.len(), 2);
    let report = mine.iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert_eq!(report["path"], ".multiplex/artifacts/report.html");

    let versions = env.call("artifact.versions", json!({"id": id})).await;
    assert_eq!(
        versions["versions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["version"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![2, 1]
    );
    let c1 = env
        .call("artifact.content", json!({"id": id, "version": 1}))
        .await;
    assert!(c1["html"].as_str().unwrap().contains("v1"));
    let latest = env.call("artifact.content", json!({"id": id})).await;
    assert_eq!(latest["version"], 2);

    // Comments.
    let c = env
        .call(
            "artifact.comment",
            json!({"id": id, "version": 2, "body": "Looks good", "anchor": {"selector": "h1"}}),
        )
        .await;
    assert_eq!(c["body"], "Looks good");
    let e = env
        .call_err(
            "artifact.comment",
            json!({"id": id, "version": 2, "body": "  "}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let r = env
        .call(
            "artifact.resolveComment",
            json!({"id": id, "commentId": c["id"], "resolved": true}),
        )
        .await;
    assert!(r["resolvedAt"].as_i64().is_some());
    let list = env.call("artifact.comments", json!({"id": id})).await;
    assert_eq!(list["comments"].as_array().unwrap().len(), 1);
    let e = env
        .call_err(
            "artifact.resolveComment",
            json!({"id": id, "commentId": "c-nope", "resolved": true}),
        )
        .await;
    assert_eq!(reason(&e).as_deref(), Some("NOT_FOUND"));

    // Visibility; a non-owner is refused.
    let v = env
        .call(
            "artifact.setVisibility",
            json!({"id": id, "visibility": "private"}),
        )
        .await;
    assert_eq!(v["visibility"], "private");
    assert_eq!(v["path"], ".multiplex/artifacts/report.html");
    fake.with(|c| c.foreign.push(id.clone()));
    let e = env
        .call_err(
            "artifact.setVisibility",
            json!({"id": id, "visibility": "public"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("notOwner"));
    let e = env.call_err("artifact.unpublish", json!({"id": id})).await;
    assert_eq!(kind(&e).as_deref(), Some("notOwner"));
    fake.with(|c| c.foreign.clear());

    // Unpublish; publishing the file again starts a new artifact.
    env.call("artifact.unpublish", json!({"id": id})).await;
    let e = env.call_err("artifact.versions", json!({"id": id})).await;
    assert_eq!(reason(&e).as_deref(), Some("NOT_FOUND"));
    let again = env
        .call(
            "artifact.publish",
            publish(".multiplex/artifacts/report.html", "private"),
        )
        .await;
    assert_ne!(again["id"], a1["id"]);
    assert_eq!(again["version"], 1);

    // Org visibility works with a team org active; offline listing uses the cache.
    activate_org(&env, &fake).await;
    let o = env
        .call(
            "artifact.publish",
            publish(".multiplex/artifacts/notes.md", "org"),
        )
        .await;
    assert_eq!(o["visibility"], "org");
    let org_list = env
        .call("artifact.published", json!({"scope": "org"}))
        .await;
    assert!(!org_list["artifacts"].as_array().unwrap().is_empty());
    fake.with(|c| c.offline = true);
    let stale = env
        .call("artifact.published", json!({"scope": "org"}))
        .await;
    assert_eq!(stale["stale"], true);
    let e = env
        .call_err(
            "artifact.publish",
            publish(".multiplex/artifacts/notes.md", "org"),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("offline"), "{e:?}");
}
