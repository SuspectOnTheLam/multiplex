//! Sign-in (PKCE), token storage, sync push/pull and sign-out against a
//! small mock of the cloud API (§4). No network, no Keychain.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use common::TestEnv;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct Seen {
    requests: Vec<(String, String, Value)>,
}

/// A tiny HTTP/1.1 server: one request per connection.
async fn mock_cloud() -> (String, Arc<Mutex<Seen>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let s = s.clone();
            // The uplink is a WebSocket on the same origin.
            let mut peek = [0u8; 32];
            let n = sock.peek(&mut peek).await.unwrap_or(0);
            if peek[..n].starts_with(b"GET /v1/uplink") {
                tokio::spawn(uplink(sock, s));
                continue;
            }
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
                let first = head.lines().next().unwrap_or("").to_owned();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let path = parts.next().unwrap_or("").to_owned();
                let auth = head
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("authorization: ")
                            .or_else(|| l.strip_prefix("Authorization: "))
                    })
                    .unwrap_or("")
                    .to_owned();
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                s.lock()
                    .unwrap()
                    .requests
                    .push((method.clone(), path.clone(), body.clone()));
                let route = path.split('?').next().unwrap_or("");
                let (status, resp) = match (method.as_str(), route) {
                    ("POST", "/v1/auth/token") => {
                        if body["code"] == "code-0123456789abcdef" {
                            (
                                200,
                                json!({
                                    "accessToken": "access-1", "refreshToken": "mxr_refresh_token_1", "expiresIn": 900,
                                    "tokenType": "Bearer",
                                    "user": {"id": "user-1", "login": "octo", "name": null, "avatarUrl": "https://avatars.example/octo.png"},
                                    "deviceId": "device-session-1"
                                }),
                            )
                        } else {
                            (
                                400,
                                json!({"error": {"code": "INVALID_CODE", "message": "bad code"}}),
                            )
                        }
                    }
                    ("POST", "/v1/auth/refresh") => (
                        200,
                        json!({
                            "accessToken": "access-2", "refreshToken": "mxr_refresh_token_2", "expiresIn": 900,
                            "tokenType": "Bearer", "user": {"id": "user-1", "login": "octo", "name": null, "avatarUrl": null},
                            "deviceId": "device-session-1"
                        }),
                    ),
                    ("POST", "/v1/sync/push") if auth.starts_with("Bearer access-") => {
                        let changes = body["changes"].as_array().cloned().unwrap_or_default();
                        // Like the Worker's validation: one bad change
                        // refuses the whole request with 400.
                        if changes.iter().any(|c| c["data"]["title"] == "Reject me") {
                            (
                                400,
                                json!({"error": {"code": "INVALID_REQUEST", "message": "data exceeds 16384 bytes"}}),
                            )
                        } else {
                            (200, json!({"accepted": changes.len(), "revision": 10}))
                        }
                    }
                    ("GET", "/v1/sync/pull") if auth.starts_with("Bearer access-") => (
                        200,
                        json!({
                            "changes": [{"entity": "repo", "id": "remote-repo", "revision": 3, "data": {"name": "elsewhere"}, "serverRevision": 4}],
                            "revision": 4, "hasMore": false
                        }),
                    ),
                    ("POST", "/v1/auth/signout") => (200, json!({})),
                    _ => (
                        404,
                        json!({"error": {"code": "NOT_FOUND", "message": "no route"}}),
                    ),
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

/// The UserHub side of the uplink: hello → welcome, subscribe, one sync
/// event, then wait for its ack. Frames are recorded as ("WS", type, frame).
async fn uplink(sock: tokio::net::TcpStream, seen: Arc<Mutex<Seen>>) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let auth = Arc::new(Mutex::new(String::new()));
    let a = auth.clone();
    let cb = move |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                   resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
        if let Some(v) = req.headers().get("authorization") {
            *a.lock().unwrap() = v.to_str().unwrap_or("").to_owned();
        }
        Ok(resp)
    };
    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(sock, cb).await else {
        return;
    };
    seen.lock().unwrap().requests.push((
        "WS".to_owned(),
        "upgrade".to_owned(),
        json!({"authorization": auth.lock().unwrap().clone()}),
    ));
    while let Some(Ok(msg)) = ws.next().await {
        let Message::Text(t) = msg else { continue };
        let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
        let ty = v["type"].as_str().unwrap_or("").to_owned();
        seen.lock()
            .unwrap()
            .requests
            .push(("WS".to_owned(), ty.clone(), v.clone()));
        match ty.as_str() {
            "hello" => {
                let _ = ws
                    .send(Message::Text(
                        json!({"type": "welcome", "revision": 4}).to_string().into(),
                    ))
                    .await;
            }
            "subscribe" => {
                let ev =
                    json!({"type": "event", "topic": "sync", "offset": 1, "data": {"revision": 5}});
                let _ = ws.send(Message::Text(ev.to_string().into())).await;
            }
            "ping" => {
                let _ = ws
                    .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                    .await;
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

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_sync_and_sign_out() {
    let (url, seen) = mock_cloud().await;
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![("MULTIPLEX_API_URL".to_owned(), url.clone())],
    )
    .await;

    let start = env.call("account.signInStart", json!({})).await;
    let link = start["url"].as_str().unwrap().to_owned();
    assert!(
        link.starts_with(&format!("{url}/v1/auth/desktop/start?")),
        "{link}"
    );
    let challenge = query_param(&link, "challenge");
    let state = query_param(&link, "state");
    assert_eq!(challenge.len(), 43);
    assert!(state.len() >= 16);
    assert!(!query_param(&link, "device").is_empty());

    // A callback for another sign-in is refused without any network call.
    let e = env
        .call_err(
            "account.signInComplete",
            json!({"callbackUrl": "multiplex://auth/callback?code=code-0123456789abcdef&state=not-ours"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));

    let settings = env
        .call(
            "account.signInComplete",
            json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
        )
        .await;
    assert_eq!(settings["account"]["login"], "octo");
    assert_eq!(settings["account"]["userId"], "user-1");
    assert_eq!(
        settings["account"]["avatarUrl"],
        "https://avatars.example/octo.png"
    );
    // The verifier matches the challenge (PKCE S256).
    let verifier = {
        let s = seen.lock().unwrap();
        let (_, _, body) = s
            .requests
            .iter()
            .find(|r| r.1 == "/v1/auth/token")
            .unwrap()
            .clone();
        body["verifier"].as_str().unwrap().to_owned()
    };
    let expect = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    assert_eq!(expect, challenge);
    // A state is used once.
    let e = env
        .call_err(
            "account.signInComplete",
            json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));

    // The refresh token is in the secret store, never in SQLite.
    let secrets = std::fs::read_to_string(env.base().join("secrets.json")).unwrap();
    assert!(secrets.contains("mxr_refresh_token_1"));
    let db = std::fs::read(env.data.join("multiplex.db")).unwrap();
    assert!(!String::from_utf8_lossy(&db).contains("mxr_refresh"));
    let state_get = env.state().await;
    assert_eq!(state_get.settings.account.unwrap().login, "octo");

    // Local changes are pushed (metadata only), and pull ran.
    let repo = env.repo_id().await;
    env.until("a push with the repo", || async {
        let s = seen.lock().unwrap();
        s.requests.iter().find_map(|(m, p, b)| {
            (m == "POST" && p == "/v1/sync/push").then_some(())?;
            assert_eq!(b["deviceId"], "device-session-1");
            let c = b["changes"]
                .as_array()?
                .iter()
                .find(|c| c["id"] == json!(repo))?
                .clone();
            assert_eq!(c["entity"], "repo");
            assert_eq!(c["data"]["name"], "demo");
            assert!(c["data"].get("path").is_none(), "paths are not synced");
            Some(())
        })
    })
    .await;
    assert!(
        seen.lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| r.1.starts_with("/v1/sync/pull?after=0"))
    );
    let cloud_state: Value =
        serde_json::from_slice(&std::fs::read(env.data.join("cloud-state.json")).unwrap()).unwrap();
    assert_eq!(cloud_state["pullRevision"], 4);
    assert!(cloud_state["remote"]["repo:remote-repo"].is_object());
    assert!(
        !cloud_state.to_string().contains("mxr_"),
        "no secrets in cloud-state.json"
    );

    // The uplink: authenticated upgrade, hello with the device id, subscribe
    // after the last offset, and an ack for the event; the event pulls again.
    env.until("the uplink ack", || async {
        let s = seen.lock().unwrap();
        let ws: Vec<&(String, String, Value)> = s.requests.iter().filter(|r| r.0 == "WS").collect();
        let upgrade = ws.iter().find(|r| r.1 == "upgrade")?;
        assert_eq!(upgrade.2["authorization"], "Bearer access-1");
        let hello = ws.iter().find(|r| r.1 == "hello")?;
        assert_eq!(hello.2["protocol"], "mx-uplink-v1");
        assert_eq!(hello.2["token"], "access-1");
        assert_eq!(hello.2["deviceId"], "device-session-1");
        let sub = ws.iter().find(|r| r.1 == "subscribe")?;
        assert_eq!(sub.2["topics"], json!(["sync", "relay"]));
        assert_eq!(sub.2["after"], 0);
        let ack = ws.iter().find(|r| r.1 == "ack")?;
        assert_eq!(ack.2["offset"], 1);
        Some(())
    })
    .await;
    env.until("a pull after the sync event", || async {
        let n = seen
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| r.1.starts_with("/v1/sync/pull"))
            .count();
        (n >= 2).then_some(())
    })
    .await;
    env.until("the saved uplink offset", || async {
        let v: Value =
            serde_json::from_slice(&std::fs::read(env.data.join("cloud-state.json")).ok()?).ok()?;
        (v["uplinkOffset"] == 1).then_some(())
    })
    .await;

    // Sign out: the server is told, the token and account are gone.
    env.call("account.signOut", json!({})).await;
    let st = env.state().await;
    assert!(st.settings.account.is_none());
    let secrets = std::fs::read_to_string(env.base().join("secrets.json")).unwrap();
    assert!(!secrets.contains("mxr_"));
    assert!(
        seen.lock()
            .unwrap()
            .requests
            .iter()
            .any(|r| r.1 == "/v1/auth/signout")
    );
    // Signed out: nothing more is pushed.
    let before = seen.lock().unwrap().requests.len();
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"runScript": "x"}}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after: Vec<_> = seen.lock().unwrap().requests[before..]
        .iter()
        .map(|r| r.1.clone())
        .collect();
    assert!(after.iter().all(|p| p != "/v1/sync/push"), "{after:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_errors() {
    let (url, _seen) = mock_cloud().await;
    let env =
        TestEnv::start_with(common::SCRIPT, vec![("MULTIPLEX_API_URL".to_owned(), url)]).await;
    let start = env.call("account.signInStart", json!({})).await;
    let state = query_param(start["url"].as_str().unwrap(), "state");
    // The server refuses the code.
    let e = env
        .call_err(
            "account.signInComplete",
            json!({"callbackUrl": format!("multiplex://auth/callback?code=wrong-code-000000&state={state}")}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::Unauthenticated));
    // The provider reported an error.
    let e = env
        .call_err(
            "account.signInComplete",
            json!({"callbackUrl": "multiplex://auth/callback?error=access_denied&state=x"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::Unauthenticated));
    let e = env
        .call_err(
            "account.signInComplete",
            json!({"callbackUrl": "not a url"}),
        )
        .await;
    assert_eq!(e.code, -32602);
    assert!(env.state().await.settings.account.is_none());
}

async fn signed_in(extra: Vec<(String, String)>) -> (TestEnv, Arc<Mutex<Seen>>) {
    let (url, seen) = mock_cloud().await;
    let mut env_vars = vec![("MULTIPLEX_API_URL".to_owned(), url)];
    env_vars.extend(extra);
    let env = TestEnv::start_with(common::SCRIPT, env_vars).await;
    let start = env.call("account.signInStart", json!({})).await;
    let state = query_param(start["url"].as_str().unwrap(), "state");
    env.call(
        "account.signInComplete",
        json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
    )
    .await;
    (env, seen)
}

/// A change the cloud refuses (400) is skipped; it never signs the user out,
/// and the rest of the batch still syncs.
#[tokio::test(flavor = "multi_thread")]
async fn rejected_sync_change_is_skipped_not_signed_out() {
    let (env, seen) = signed_in(Vec::new()).await;
    let repo = env.repo_id().await;
    let ws = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "title": "Reject me"}),
        )
        .await;
    let ws_id = ws["id"].as_str().unwrap().to_owned();
    // The batch with it is refused, then its changes go one at a time: the
    // refused one is tried alone, and the others get through.
    env.until("the refused change tried on its own", || async {
        let s = seen.lock().unwrap();
        s.requests.iter().find_map(|(m, p, b)| {
            (m == "POST" && p == "/v1/sync/push").then_some(())?;
            let c = b["changes"].as_array()?;
            (c.len() == 1 && c[0]["id"] == json!(ws_id) && c[0]["data"]["title"] == "Reject me")
                .then_some(())
        })
    })
    .await;
    let pushes: Vec<Value> = seen
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|(m, p, _)| m == "POST" && p == "/v1/sync/push")
        .map(|r| r.2.clone())
        .collect();
    let refused_batch = pushes
        .iter()
        .position(|b| {
            b["changes"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["data"]["title"] == "Reject me"))
        })
        .expect("a batch with the bad change");
    let others: Vec<Value> = pushes[refused_batch]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["id"] != json!(ws_id))
        .cloned()
        .collect();
    // (The batch may hold only the bad change, depending on timing.)
    for other in &others {
        assert!(
            pushes[refused_batch + 1..]
                .iter()
                .any(|b| b["changes"] == json!([other])),
            "{other} was pushed on its own"
        );
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let st = env.state().await;
    assert_eq!(
        st.settings.account.map(|a| a.login).as_deref(),
        Some("octo"),
        "a refused change must not sign the user out"
    );
    let secrets = std::fs::read_to_string(env.base().join("secrets.json")).unwrap();
    assert!(secrets.contains("mxr_refresh_token"));
    // Later changes keep syncing.
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"runScript": "make"}}),
    )
    .await;
    let pushes = |s: &Seen| {
        s.requests
            .iter()
            .filter(|(m, p, _)| m == "POST" && p == "/v1/sync/push")
            .count()
    };
    let before = pushes(&seen.lock().unwrap());
    env.until("another push", || async {
        (pushes(&seen.lock().unwrap()) > before).then_some(())
    })
    .await;
}

/// Explicit titles are capped (the cloud refuses change data over 16 KiB).
#[tokio::test(flavor = "multi_thread")]
async fn long_titles_are_capped() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let ws = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "title": format!("Long\n{}", "t".repeat(40_000))}),
        )
        .await;
    let title = ws["title"].as_str().unwrap();
    assert!(title.starts_with("Long t"), "{title}");
    assert!(title.chars().count() <= mxd::naming::MAX_EXPLICIT_TITLE_CHARS);
    let s = env
        .call(
            "session.create",
            json!({"workspaceId": ws["id"], "title": "x".repeat(10_000)}),
        )
        .await;
    assert!(s["title"].as_str().unwrap().chars().count() <= mxd::naming::MAX_EXPLICIT_TITLE_CHARS);
}

// The relay host (Noise E2E, pairing, revoke) is covered in m3_cloud.rs.
