//! M4 shell (protocols §6.4.8; owner: shell): `feedback.send` and
//! `feedback.preview` against a fake cloud (no network, no Keychain):
//! anonymous and signed-in delivery, the exact `meta` uploaded, validation,
//! the Worker's 429 and an unreachable cloud.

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
    /// `POST /v1/feedback` requests: (authorization header, body).
    feedback: Vec<(String, Value)>,
    /// Answer feedback with 429 after this many.
    limit: Option<usize>,
}

struct Fake {
    url: String,
    cloud: Arc<Mutex<Cloud>>,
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
    let route = path.split_once('?').map_or(path, |(r, _)| r);
    let segs: Vec<&str> = route.split('/').collect();
    match (method, segs.as_slice()) {
        ("POST", ["", "v1", "auth", "token" | "refresh"]) => (
            200,
            json!({
                "accessToken": "access-1", "refreshToken": "mxr_refresh_token_1", "expiresIn": 900,
                "tokenType": "Bearer",
                "user": {"id": "user-1", "login": "octo", "name": "Octo Cat", "avatarUrl": null},
                "deviceId": "device-session-1"
            }),
        ),
        ("POST", ["", "v1", "feedback"]) => {
            if !auth.is_empty() && auth != "Bearer access-1" {
                return err(401, "UNAUTHENTICATED", "Authentication required.");
            }
            if c.limit.is_some_and(|l| c.feedback.len() >= l) {
                return err(429, "RATE_LIMITED", "Too much feedback.");
            }
            if body["body"].as_str().is_none_or(|b| b.trim().is_empty()) {
                return err(400, "INVALID_REQUEST", "body: must not be empty");
            }
            c.feedback.push((auth.to_owned(), body.clone()));
            (201, json!({"id": format!("fb-{}", c.feedback.len())}))
        }
        _ if auth != "Bearer access-1" => err(401, "UNAUTHENTICATED", "Authentication required."),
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
        _ => err(404, "NOT_FOUND", "No such route."),
    }
}

async fn with_fake(fake: &Fake) -> TestEnv {
    TestEnv::start_with(
        common::SCRIPT,
        vec![("MULTIPLEX_API_URL".to_owned(), fake.url.clone())],
    )
    .await
}

async fn sign_in(env: &TestEnv) {
    let start = env.call("account.signInStart", json!({})).await;
    let url = url::Url::parse(start["url"].as_str().unwrap()).unwrap();
    let state = url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    env.call(
        "account.signInComplete",
        json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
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

// ---- tests ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn feature_is_listed_and_preview_shows_exactly_what_is_sent() {
    let fake = fake_cloud().await;
    let env = with_fake(&fake).await;
    assert!(env.hello.features.iter().any(|f| f == "feedback"));

    // Without diagnostics nothing about the machine is sent.
    let off = env
        .call("feedback.preview", json!({"includeDiagnostics": false}))
        .await;
    assert_eq!(off["meta"], json!({}));

    let on = env
        .call("feedback.preview", json!({"includeDiagnostics": true}))
        .await;
    let meta = on["meta"].as_object().expect("meta is an object");
    assert_eq!(meta["daemonVersion"], mxd::VERSION);
    assert!(meta.contains_key("arch"));
    assert!(meta["signedIn"].is_boolean());
    // No paths, user names or environment.
    let text = on["meta"].to_string();
    let home = std::env::var("HOME").unwrap();
    let user = std::env::var("USER").unwrap_or_default();
    assert!(!text.contains(&home), "{text}");
    assert!(!text.contains(env.data.to_str().unwrap()), "{text}");
    assert!(!text.contains('/'), "{text}");
    if user.len() > 3 {
        assert!(!text.contains(&user), "{text}");
    }

    // send uploads the same meta.
    let r = env
        .call(
            "feedback.send",
            json!({"kind": "feedback", "body": "Great app", "includeDiagnostics": true}),
        )
        .await;
    assert_eq!(r["id"], "fb-1");
    let (auth, body) = fake.cloud.lock().unwrap().feedback[0].clone();
    assert_eq!(auth, "", "signed out: no bearer");
    assert_eq!(body["kind"], "feedback");
    assert_eq!(body["body"], "Great app");
    let mut sent = body["meta"].clone();
    let mut shown = on["meta"].clone();
    // The live flags may change between the two calls; versions may not.
    for m in [&mut sent, &mut shown] {
        for k in ["sidecarRunning", "claudeSignedIn", "loginEnvironment"] {
            m.as_object_mut().unwrap().remove(k);
        }
    }
    assert_eq!(sent, shown);
    assert!(body.get("email").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn anonymous_with_email_and_signed_in_with_bearer() {
    let fake = fake_cloud().await;
    let env = with_fake(&fake).await;
    let r = env
        .call(
            "feedback.send",
            json!({"kind": "prompt", "body": "Summarize my PRs", "includeDiagnostics": false,
                   "email": " me@example.com "}),
        )
        .await;
    assert_eq!(r["id"], "fb-1");
    sign_in(&env).await;
    let r = env
        .call(
            "feedback.send",
            json!({"kind": "feedback", "body": "Signed in now", "includeDiagnostics": false}),
        )
        .await;
    assert_eq!(r["id"], "fb-2");
    let sent = fake.cloud.lock().unwrap().feedback.clone();
    assert_eq!(sent[0].0, "");
    assert_eq!(sent[0].1["kind"], "prompt");
    assert_eq!(sent[0].1["email"], "me@example.com");
    assert_eq!(sent[0].1["meta"], json!({}));
    assert_eq!(sent[1].0, "Bearer access-1");
}

#[tokio::test(flavor = "multi_thread")]
async fn validates_before_sending() {
    let fake = fake_cloud().await;
    let env = with_fake(&fake).await;
    let long = "a".repeat(10_001);
    for p in [
        json!({"kind": "feedback", "body": "", "includeDiagnostics": false}),
        json!({"kind": "feedback", "body": "  \n", "includeDiagnostics": false}),
        json!({"kind": "feedback", "body": long, "includeDiagnostics": false}),
        json!({"kind": "feedback", "body": "x", "includeDiagnostics": false, "email": "nope"}),
        json!({"kind": "bug", "body": "x", "includeDiagnostics": false}),
        json!({"body": "x"}),
    ] {
        let e = env.call_err("feedback.send", p.clone()).await;
        assert_eq!(e.code, -32602, "{p}: {e:?}");
    }
    let ok = "é".repeat(10_000);
    env.call(
        "feedback.send",
        json!({"kind": "feedback", "body": ok, "includeDiagnostics": false}),
    )
    .await;
    assert_eq!(fake.cloud.lock().unwrap().feedback.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn rate_limited_by_the_worker() {
    let fake = fake_cloud().await;
    fake.cloud.lock().unwrap().limit = Some(1);
    let env = with_fake(&fake).await;
    let p = json!({"kind": "feedback", "body": "one", "includeDiagnostics": false});
    env.call("feedback.send", p.clone()).await;
    let e = env.call_err("feedback.send", p).await;
    assert_eq!(e.reason(), Some(ErrorReason::InvalidState), "{e:?}");
    assert_eq!(kind(&e).as_deref(), Some("rateLimited"));
}

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_cloud_is_offline() {
    // The default test environment points the cloud at a closed port.
    let env = TestEnv::start().await;
    let e = env
        .call_err(
            "feedback.send",
            json!({"kind": "feedback", "body": "hello", "includeDiagnostics": false}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::InvalidState), "{e:?}");
    assert_eq!(kind(&e).as_deref(), Some("offline"));
}
