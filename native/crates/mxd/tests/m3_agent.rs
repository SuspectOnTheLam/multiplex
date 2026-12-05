//! Agent area (m3-parity §7.6): the built-in `multiplex` tools, `mcp.*` with
//! a file-backed fake Keychain, OAuth against a local fake authorization
//! server, the import scanner on fixture configs, providers against a fake
//! API, `setup-token` against a fake `claude`, and output styles. A real
//! multiplexd on a temp data dir with the scripted sidecar.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use base64::Engine;
use common::TestEnv;
use mx_proto::{ErrorObject, ErrorReason};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn hooks() -> Vec<(String, String)> {
    vec![(
        "MULTIPLEX_INTERNAL_AGENT_TEST_HOOKS".to_owned(),
        "1".to_owned(),
    )]
}

fn kind(e: &ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn secrets(env: &TestEnv) -> BTreeMap<String, String> {
    std::fs::read(env.base().join("secrets.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn text_of(r: &Value) -> String {
    r["content"][0]["text"].as_str().unwrap_or("").to_owned()
}

async fn tool(env: &TestEnv, sid: &str, name: &str, input: Value) -> (String, bool) {
    let r = env
        .call(
            "agent.internalToolCall",
            json!({"sessionId": sid, "tool": name, "input": input}),
        )
        .await;
    (text_of(&r), r["isError"] == true)
}

// ---- a tiny HTTP server --------------------------------------------------------------

#[derive(Debug, Clone)]
struct Req {
    method: String,
    path: String,
    #[allow(dead_code)]
    query: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    body: String,
}

impl Req {
    fn form(&self) -> BTreeMap<String, String> {
        url::form_urlencoded::parse(self.body.as_bytes())
            .into_owned()
            .collect()
    }
}

type Handler = Arc<dyn Fn(&Req) -> (u16, Vec<(String, String)>, String) + Send + Sync>;

/// Serves `handler` on 127.0.0.1; returns the base URL and the request log.
async fn serve(handler: Handler) -> (String, Arc<Mutex<Vec<Req>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let handler = handler.clone();
            let log = log2.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let head_end = loop {
                    let Ok(n) = s.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let mut lines = head.split("\r\n");
                let first = lines.next().unwrap_or("");
                let mut parts = first.split(' ');
                let method = parts.next().unwrap_or("").to_owned();
                let target = parts.next().unwrap_or("").to_owned();
                let mut headers = BTreeMap::new();
                for l in lines {
                    if let Some((k, v)) = l.split_once(':') {
                        headers.insert(k.trim().to_lowercase(), v.trim().to_owned());
                    }
                }
                let len: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while buf.len() < head_end + len {
                    let Ok(n) = s.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = String::from_utf8_lossy(&buf[head_end..]).into_owned();
                let (path, q) = target.split_once('?').unwrap_or((&target, ""));
                let req = Req {
                    method,
                    path: path.to_owned(),
                    query: url::form_urlencoded::parse(q.as_bytes())
                        .into_owned()
                        .collect(),
                    headers,
                    body,
                };
                log.lock().unwrap().push(req.clone());
                let (status, hdrs, body) = handler(&req);
                let mut out = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n",
                    body.len()
                );
                let has_ct = hdrs
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
                for (k, v) in hdrs {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                if !has_ct {
                    out.push_str("content-type: application/json\r\n");
                }
                out.push_str("\r\n");
                out.push_str(&body);
                let _ = s.write_all(out.as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    (base, log)
}

/// A Streamable-HTTP MCP server with two tools; `token` must be presented
/// as a bearer token when set.
fn mcp_handler(token: Option<String>, metadata: Option<String>) -> Handler {
    Arc::new(move |r: &Req| {
        if r.path != "/mcp" {
            return (404, vec![], "{}".into());
        }
        if let Some(t) = &token {
            let ok = r.headers.get("authorization") == Some(&format!("Bearer {t}"));
            if !ok {
                let www = match &metadata {
                    Some(m) => format!(r#"Bearer resource_metadata="{m}""#),
                    None => "Bearer".to_owned(),
                };
                return (401, vec![("www-authenticate".into(), www)], "{}".into());
            }
        }
        if r.method == "DELETE" {
            return (200, vec![], String::new());
        }
        let msg: Value = serde_json::from_str(&r.body).unwrap_or_default();
        let id = msg.get("id").cloned();
        match msg["method"].as_str() {
            Some("initialize") => (
                200,
                vec![("mcp-session-id".into(), "sess-1".into())],
                json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake", "version": "1"}}}).to_string(),
            ),
            Some("notifications/initialized") => (202, vec![], String::new()),
            Some("tools/list") => {
                // Answer as an event stream, like many servers do.
                let data = json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [{"name": "a", "inputSchema": {"type": "object"}}, {"name": "b", "inputSchema": {"type": "object"}}]}});
                (
                    200,
                    vec![("content-type".into(), "text/event-stream".into())],
                    format!("event: message\ndata: {data}\n\n"),
                )
            }
            _ => (400, vec![], "{}".into()),
        }
    })
}

// ---- tests ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn features_are_listed() {
    let env = TestEnv::start().await;
    for f in [
        "mcpTools",
        "mcpServers",
        "mcpStatus",
        "providers",
        "agentLogin",
        "skills",
        "outputStyles",
    ] {
        assert!(env.hello.features.iter().any(|x| x == f), "{f}");
    }
    // Hidden without the test hook.
    let e = env
        .call_err(
            "agent.internalToolCall",
            json!({"sessionId": "x", "tool": "NotifyUser", "input": {}}),
        )
        .await;
    assert_eq!(e.code, -32601);
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_crud_keeps_secrets_in_the_keychain() {
    let env = TestEnv::start().await;
    assert_eq!(env.call("mcp.list", json!({})).await["servers"], json!([]));

    // Validation.
    for bad in [
        json!({"name": "has space", "url": "https://x.example/mcp", "auth": "none"}),
        json!({"name": "multiplex", "url": "https://x.example/mcp", "auth": "none"}),
        json!({"name": "a", "url": "http://x.example/mcp", "auth": "none"}),
        json!({"name": "a", "url": "https://x.example/mcp", "auth": "bearer"}),
        json!({"name": "a", "url": "https://x.example/mcp", "auth": "headers", "headers": {}}),
        json!({"name": "a", "url": "https://x.example/mcp", "auth": "none", "scope": "repo"}),
    ] {
        let e = env.call_err("mcp.add", bad.clone()).await;
        assert_eq!(e.code, -32602, "{bad}: {e:?}");
    }

    let s = env
        .call(
            "mcp.add",
            json!({"name": "linear", "url": "https://mcp.linear.example/mcp", "auth": "bearer", "bearerToken": "tok-secret-1"}),
        )
        .await;
    let id = s["id"].as_str().unwrap().to_owned();
    assert_eq!(s["auth"], "bearer");
    assert_eq!(s["enabled"], true);
    assert_eq!(s["source"], "manual");
    assert!(!s.to_string().contains("tok-secret-1"));
    assert_eq!(
        secrets(&env)
            .get(&format!("build.multiplex.mcp/{id}/bearer"))
            .map(String::as_str),
        Some("tok-secret-1")
    );
    // Nothing secret in the database.
    let db = std::fs::read(env.data.join("multiplex.db")).unwrap();
    assert!(!String::from_utf8_lossy(&db).contains("tok-secret-1"));

    let e = env
        .call_err(
            "mcp.add",
            json!({"name": "linear", "url": "https://other.example/mcp", "auth": "none"}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::InvalidState), "{e:?}");

    // Headers auth: names are public, values secret.
    let h = env
        .call(
            "mcp.update",
            json!({"id": id, "auth": "headers", "headers": {"X-Api-Key": "hv-secret"}}),
        )
        .await;
    assert_eq!(h["headerNames"], json!(["X-Api-Key"]));
    let sec = secrets(&env);
    assert!(!sec.contains_key(&format!("build.multiplex.mcp/{id}/bearer")));
    assert!(sec[&format!("build.multiplex.mcp/{id}/headers")].contains("hv-secret"));

    let repo_id = env.repo_id().await;
    let r = env
        .call(
            "mcp.update",
            json!({"id": id, "name": "linear-2", "scope": "repo", "repoId": repo_id, "enabled": false}),
        )
        .await;
    assert_eq!(r["name"], "linear-2");
    assert_eq!(r["scope"], "repo");
    assert_eq!(r["repoId"], repo_id);
    assert_eq!(r["enabled"], false);

    env.call("mcp.remove", json!({"id": id})).await;
    assert!(
        secrets(&env)
            .keys()
            .all(|k| !k.starts_with(&format!("build.multiplex.mcp/{id}"))),
        "{:?}",
        secrets(&env)
    );
    let e = env.call_err("mcp.remove", json!({"id": id})).await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));

    // No live agent: status is INVALID_STATE; an unknown session NOT_FOUND.
    let (_ws, sid) = env.ready_session().await;
    let e = env
        .call_err("session.mcpStatus", json!({"sessionId": sid}))
        .await;
    assert!(
        matches!(e.reason(), Some(ErrorReason::InvalidState)),
        "{e:?}"
    );
    let e = env
        .call_err("session.mcpStatus", json!({"sessionId": "nope"}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_test_counts_tools() {
    let env = TestEnv::start().await;
    let (base, _log) = serve(mcp_handler(Some("good".into()), None)).await;
    let url = format!("{base}/mcp");
    let s = env
        .call(
            "mcp.add",
            json!({"name": "fake", "url": url, "auth": "bearer", "bearerToken": "good"}),
        )
        .await;
    let id = s["id"].as_str().unwrap().to_owned();
    let r = env.call("mcp.test", json!({"id": id})).await;
    assert_eq!(r, json!({"ok": true, "toolCount": 2}));
    let list = env.call("mcp.list", json!({})).await;
    assert_eq!(list["servers"][0]["status"], "connected");
    assert_eq!(list["servers"][0]["toolCount"], 2);

    env.call("mcp.update", json!({"id": id, "bearerToken": "bad"}))
        .await;
    let r = env.call("mcp.test", json!({"id": id})).await;
    assert_eq!(r["ok"], false);
    assert!(r["error"].as_str().unwrap().contains("rejected"), "{r}");
    let list = env.call("mcp.list", json!({})).await;
    assert_eq!(list["servers"][0]["status"], "error");

    // Unreachable.
    let s = env
        .call(
            "mcp.add",
            json!({"name": "gone", "url": "http://127.0.0.1:9/mcp", "auth": "none"}),
        )
        .await;
    let r = env.call("mcp.test", json!({"id": s["id"]})).await;
    assert_eq!(r["ok"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn oauth_discovery_registration_pkce_and_refresh() {
    let env = TestEnv::start().await;
    #[derive(Default)]
    struct As {
        challenge: Option<String>,
        issued: u32,
        refreshed: u32,
    }
    let st = Arc::new(Mutex::new(As::default()));
    let base_cell: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let (st2, bc) = (st.clone(), base_cell.clone());
    let handler: Handler = Arc::new(move |r: &Req| {
        let base = bc.lock().unwrap().clone();
        let mut s = st2.lock().unwrap();
        let current = format!("at-{}", s.issued);
        match r.path.as_str() {
            "/.well-known/oauth-protected-resource/mcp" => (
                200,
                vec![],
                json!({"resource": format!("{base}/mcp"), "authorization_servers": [format!("{base}/auth")], "scopes_supported": ["tools"]}).to_string(),
            ),
            "/.well-known/oauth-authorization-server/auth" => (
                200,
                vec![],
                json!({"issuer": format!("{base}/auth"), "authorization_endpoint": format!("{base}/auth/authorize"),
                       "token_endpoint": format!("{base}/auth/token"), "registration_endpoint": format!("{base}/auth/register")}).to_string(),
            ),
            "/auth/register" => {
                let b: Value = serde_json::from_str(&r.body).unwrap_or_default();
                assert_eq!(b["redirect_uris"][0], "multiplex://mcp-oauth/callback");
                (201, vec![], json!({"client_id": "dcr-client"}).to_string())
            }
            "/auth/token" => {
                let f = r.form();
                match f.get("grant_type").map(String::as_str) {
                    Some("authorization_code") => {
                        let v = f.get("code_verifier").cloned().unwrap_or_default();
                        let ch = base64::engine::general_purpose::URL_SAFE_NO_PAD
                            .encode(Sha256::digest(v.as_bytes()));
                        if Some(ch) != s.challenge || f.get("code").map(String::as_str) != Some("the-code") || f.get("client_id").map(String::as_str) != Some("dcr-client") {
                            return (400, vec![], json!({"error": "invalid_grant"}).to_string());
                        }
                        s.issued += 1;
                        // Expires inside the refresh margin: the next use refreshes.
                        (200, vec![], json!({"access_token": format!("at-{}", s.issued), "refresh_token": "rt-1", "expires_in": 30, "token_type": "Bearer"}).to_string())
                    }
                    Some("refresh_token") => {
                        if f.get("refresh_token").map(String::as_str) != Some("rt-1") {
                            return (400, vec![], json!({"error": "invalid_grant"}).to_string());
                        }
                        s.issued += 1;
                        s.refreshed += 1;
                        (200, vec![], json!({"access_token": format!("at-{}", s.issued), "expires_in": 3600}).to_string())
                    }
                    _ => (400, vec![], "{}".into()),
                }
            }
            "/mcp" => {
                let expected = format!("Bearer {current}");
                if s.issued == 0 || r.headers.get("authorization") != Some(&expected) {
                    return (
                        401,
                        vec![("www-authenticate".into(), format!(r#"Bearer resource_metadata="{base}/.well-known/oauth-protected-resource/mcp""#))],
                        "{}".into(),
                    );
                }
                drop(s);
                (mcp_handler(None, None))(r)
            }
            _ => (404, vec![], "{}".into()),
        }
    });
    let (base, _log) = serve(handler).await;
    *base_cell.lock().unwrap() = base.clone();

    let s = env
        .call(
            "mcp.add",
            json!({"name": "oauthy", "url": format!("{base}/mcp"), "auth": "oauth"}),
        )
        .await;
    assert_eq!(s["status"], "needsAuth");
    let id = s["id"].as_str().unwrap().to_owned();
    let r = env.call("mcp.connect", json!({"id": id})).await;
    let auth = url::Url::parse(r["authUrl"].as_str().unwrap()).unwrap();
    assert!(auth.as_str().starts_with(&format!("{base}/auth/authorize")));
    let q: BTreeMap<String, String> = auth.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], "dcr-client");
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["redirect_uri"], "multiplex://mcp-oauth/callback");
    assert_eq!(q["resource"], format!("{base}/mcp"));
    assert_eq!(q["scope"], "tools");
    st.lock().unwrap().challenge = Some(q["code_challenge"].clone());

    let e = env
        .call_err(
            "mcp.oauthComplete",
            json!({"callbackUrl": "multiplex://mcp-oauth/callback?code=x&state=forged"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("unknownState"), "{e:?}");

    let done = env
        .call(
            "mcp.oauthComplete",
            json!({"callbackUrl": format!("multiplex://mcp-oauth/callback?code=the-code&state={}", q["state"])}),
        )
        .await;
    assert_eq!(done["status"], "connected", "{done}");
    assert_eq!(done["toolCount"], 2, "{done}");
    // The 30 s token was refreshed before use (60 s margin).
    assert!(st.lock().unwrap().refreshed >= 1);
    let sec = secrets(&env);
    let tokens = &sec[&format!("build.multiplex.mcp/{id}/oauth")];
    assert!(tokens.contains("rt-1"));
    assert!(
        !env.call("mcp.list", json!({}))
            .await
            .to_string()
            .contains("rt-1")
    );

    // The same state can't be used twice.
    let e = env
        .call_err(
            "mcp.oauthComplete",
            json!({"callbackUrl": format!("multiplex://mcp-oauth/callback?code=the-code&state={}", q["state"])}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("unknownState"));

    // A non-OAuth server can't connect.
    let plain = env
        .call(
            "mcp.add",
            json!({"name": "plain", "url": "https://x.example/mcp", "auth": "none"}),
        )
        .await;
    let e = env
        .call_err("mcp.connect", json!({"id": plain["id"]}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("notOauth"));
}

fn write(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn import_and_output_styles_read_the_home_folder() {
    let home = tempfile::tempdir().unwrap();
    let h = std::fs::canonicalize(home.path()).unwrap();
    write(
        &h.join(".cursor/mcp.json"),
        r#"{"mcpServers": {"cur": {"url": "https://cur.example/mcp", "headers": {"Authorization": "Bearer ${CUR_TOKEN}"}}, "local": {"command": "npx"}}}"#,
    );
    write(
        &h.join(".claude.json"),
        r#"{"mcpServers": {"cc": {"type": "http", "url": "https://cc.example/mcp"}}}"#,
    );
    write(
        &h.join(".claude/output-styles/terse.md"),
        "---\nname: Terse\ndescription: Short\n---\n",
    );
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![
            ("HOME".into(), h.to_string_lossy().into_owned()),
            ("CUR_TOKEN".into(), "from-env".into()),
        ],
    )
    .await;
    let c = env.call("mcp.importCandidates", json!({})).await;
    let cands = c["candidates"].as_array().unwrap();
    let by = |n: &str| cands.iter().find(|x| x["name"] == n).unwrap().clone();
    assert_eq!(by("cur")["supported"], true);
    assert_eq!(by("cur")["sourceKind"], "cursor");
    assert_eq!(by("local")["supported"], false);
    assert_eq!(
        by("local")["reason"],
        "Only remote HTTPS servers are supported"
    );
    assert_eq!(by("cc")["alreadyLoaded"], true);

    let e = env
        .call_err("mcp.import", json!({"keys": [by("local")["key"]]}))
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err("mcp.import", json!({"keys": [by("cc")["key"]]}))
        .await;
    assert_eq!(e.code, -32602);
    let r = env
        .call("mcp.import", json!({"keys": [by("cur")["key"]]}))
        .await;
    let s = &r["servers"][0];
    assert_eq!(s["name"], "cur");
    assert_eq!(s["source"], "imported");
    assert_eq!(s["auth"], "bearer");
    let id = s["id"].as_str().unwrap();
    assert_eq!(
        secrets(&env)[&format!("build.multiplex.mcp/{id}/bearer")],
        "from-env"
    );
    // Importing again adds nothing (same URL).
    let r = env
        .call("mcp.import", json!({"keys": [by("cur")["key"]]}))
        .await;
    assert_eq!(r["servers"], json!([]));

    let st = env.call("agent.outputStyles", json!({})).await;
    let names: Vec<&str> = st["styles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["default", "Explanatory", "Learning", "Terse"]);
    let repo_id = env.repo_id().await;
    write(
        &env.repo.join(".claude/output-styles/team.md"),
        "---\nname: Team\n---\n",
    );
    let st = env
        .call("agent.outputStyles", json!({"repoId": repo_id}))
        .await;
    assert!(st.to_string().contains("\"Team\""), "{st}");
    assert!(st.to_string().contains("\"project\""), "{st}");
}

#[tokio::test(flavor = "multi_thread")]
async fn providers_test_store_and_overlay_status() {
    let handler: Handler = Arc::new(|r: &Req| {
        if r.path != "/v1/models" {
            return (404, vec![], "{}".into());
        }
        let ok = r.headers.get("x-api-key").map(String::as_str) == Some("sk-ant-good")
            || r.headers.get("authorization").map(String::as_str)
                == Some("Bearer sk-ant-oat01-goodgoodgoodgoodgood");
        if ok {
            (
                200,
                vec![],
                json!({"data": [{"id": "claude-test-1"}]}).to_string(),
            )
        } else {
            (
                401,
                vec![],
                json!({"error": {"type": "authentication_error"}}).to_string(),
            )
        }
    });
    let (base, log) = serve(handler).await;
    let mut extra = hooks();
    extra.push(("MULTIPLEX_INTERNAL_ANTHROPIC_API_URL".into(), base.clone()));
    let env = TestEnv::start_with(common::SCRIPT, extra).await;

    let p = env.call("agent.providers", json!({})).await;
    assert_eq!(p["active"], "subscription");
    assert_eq!(p["providers"].as_array().unwrap().len(), 7);

    let r = env
        .call(
            "agent.testProvider",
            json!({"kind": "apiKey", "apiKey": "sk-ant-bad"}),
        )
        .await;
    assert_eq!(r["ok"], false);
    let r = env
        .call(
            "agent.testProvider",
            json!({"kind": "apiKey", "apiKey": "sk-ant-good"}),
        )
        .await;
    assert_eq!(r, json!({"ok": true, "model": "claude-test-1"}));
    let e = env
        .call_err(
            "agent.setProvider",
            json!({"kind": "apiKey", "apiKey": "sk-ant-bad"}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::AgentUnavailable));
    assert_eq!(kind(&e).as_deref(), Some("providerTest"));
    let e = env
        .call_err(
            "agent.setProvider",
            json!({"kind": "apiKey", "apiKey": "  "}),
        )
        .await;
    assert_eq!(e.code, -32602);

    let st = env
        .call(
            "agent.setProvider",
            json!({"kind": "apiKey", "apiKey": "sk-ant-good"}),
        )
        .await;
    assert_eq!(st["auth"]["loggedIn"], true);
    assert_eq!(st["auth"]["method"], "apiKey");
    let p = env.call("agent.providers", json!({})).await;
    assert_eq!(p["active"], "apiKey");
    assert!(!p.to_string().contains("sk-ant-good"), "{p}");
    assert!(secrets(&env)["build.multiplex.provider/config"].contains("sk-ant-good"));
    // agent.status carries the overlay too.
    let st = env.call("agent.status", json!({})).await;
    assert_eq!(st["auth"]["method"], "apiKey");

    // Bedrock with a profile is checked locally (no network).
    let e = env
        .call_err(
            "agent.setProvider",
            json!({"kind": "bedrock", "region": "us-east-1", "auth": {"kind": "profile", "profile": "no-such-profile-xyz"}}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("providerTest"));

    // Back to the subscription: nothing to test.
    let st = env
        .call("agent.setProvider", json!({"kind": "subscription"}))
        .await;
    assert_ne!(st["auth"]["method"], "apiKey");
    let p = env.call("agent.providers", json!({})).await;
    assert_eq!(p["active"], "subscription");
    // The API key stays configured for later.
    let api = p["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["kind"] == "apiKey")
        .unwrap()
        .clone();
    assert_eq!(api["configured"], true);
    assert!(log.lock().unwrap().iter().all(|r| r.path == "/v1/models"));
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_token_login_with_a_fake_claude() {
    let env = TestEnv::start_with(common::SCRIPT, hooks()).await;
    let script = env.base().join("fake-claude");
    std::fs::write(
        &script,
        r#"#!/bin/sh
if [ "$1" != "setup-token" ]; then echo "unexpected $1"; exit 2; fi
echo "Browser didn't open? Use the url below to sign in:"
echo
echo "https://claude.ai/oauth/authorize?code=true&client_id=fake&state=abc"
echo
printf "Paste code here if prompted > "
read code
if [ "$code" = "good-code" ]; then
  echo
  echo "Long-lived authentication token created successfully!"
  echo
  echo "sk-ant-oat01-FakeTokenForTests_1234567890-abcdef"
  echo
  echo "Store this token securely."
else
  echo
  echo "Error: invalid code"
  exit 1
fi
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.call(
        "settings.update",
        json!({"claudeExecutablePath": script.to_string_lossy()}),
    )
    .await;

    // A wrong code fails and closes the login.
    let s = env.call("agent.loginStart", json!({})).await;
    assert_eq!(
        s["url"],
        "https://claude.ai/oauth/authorize?code=true&client_id=fake&state=abc"
    );
    let e = env
        .call_err(
            "agent.loginComplete",
            json!({"loginId": s["loginId"], "code": "bad-code"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("loginFailed"), "{e:?}");
    let e = env
        .call_err(
            "agent.loginComplete",
            json!({"loginId": s["loginId"], "code": "bad-code"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("unknownLogin"));

    // Cancel.
    let s = env.call("agent.loginStart", json!({})).await;
    env.call("agent.loginCancel", json!({"loginId": s["loginId"]}))
        .await;

    // The right code stores the token as the active provider.
    let s = env.call("agent.loginStart", json!({})).await;
    let st = env
        .call(
            "agent.loginComplete",
            json!({"loginId": s["loginId"], "code": "good-code"}),
        )
        .await;
    assert_eq!(st["auth"]["loggedIn"], true, "{st}");
    assert_eq!(st["auth"]["method"], "oauthToken");
    let p = env.call("agent.providers", json!({})).await;
    assert_eq!(p["active"], "oauthToken");
    assert!(
        secrets(&env)["build.multiplex.provider/config"]
            .contains("sk-ant-oat01-FakeTokenForTests_1234567890-abcdef")
    );
    assert!(!p.to_string().contains("FakeTokenForTests"));

    // A program that prints no link fails clearly.
    env.call(
        "settings.update",
        json!({"claudeExecutablePath": "/usr/bin/false"}),
    )
    .await;
    let e = env.call_err("agent.loginStart", json!({})).await;
    assert_eq!(e.reason(), Some(ErrorReason::AgentUnavailable));
    assert_eq!(kind(&e).as_deref(), Some("loginUnavailable"));
}

/// A `gh` that knows one pull request (#12) of `o/r`.
fn fake_gh(dir: &Path) -> std::path::PathBuf {
    let gh = dir.join("gh");
    std::fs::write(
        &gh,
        r#"#!/bin/sh
case "$1 $2" in
  "repo view") echo '{"nameWithOwner":"o/r"}' ;;
  "pr view")
    if [ "$3" = "12" ]; then
      echo '{"number":12,"url":"https://github.com/o/r/pull/12","title":"Agent PR","state":"OPEN","isDraft":false,"baseRefName":"main","headRefName":"x","headRefOid":"abc","mergeable":"MERGEABLE"}'; exit 0
    fi
    echo "no pull requests found" >&2; exit 1 ;;
  *) echo "unexpected: gh $*" >&2; exit 2 ;;
esac
"#,
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    gh
}

#[tokio::test(flavor = "multi_thread")]
async fn builtin_tools() {
    let fake = tempfile::tempdir().unwrap();
    let gh = fake_gh(fake.path());
    let mut vars = hooks();
    vars.push((
        "MULTIPLEX_GH_PATH".to_owned(),
        gh.to_string_lossy().into_owned(),
    ));
    let env = TestEnv::start_with(common::SCRIPT, vars).await;
    let (ws, sid) = env.ready_session().await;

    let (t, err) = tool(&env, &sid, "NoSuchTool", json!({})).await;
    assert!(err && t.contains("Unknown tool"), "{t}");
    let (t, err) = tool(&env, "missing-session", "NotifyUser", json!({"title": "x"})).await;
    assert!(err, "{t}");

    // NotifyUser.
    let (t, err) = tool(
        &env,
        &sid,
        "NotifyUser",
        json!({"title": "Done", "body": "All tests pass"}),
    )
    .await;
    assert!(!err, "{t}");
    let (_, err) = tool(&env, &sid, "NotifyUser", json!({"title": "  "})).await;
    assert!(err);
    let (t, err) = tool(&env, &sid, "NotifyUser", json!({"nope": 1})).await;
    assert!(err && t.contains("Invalid input"), "{t}");

    // DiffComment → GetDiffComments.
    std::fs::write(Path::new(&ws.path).join("notes.txt"), "first\nsecond\n").unwrap();
    let (t, err) = tool(
        &env,
        &sid,
        "DiffComment",
        json!({"comments": [{"path": "notes.txt", "line": 2, "body": "Rename this."}]}),
    )
    .await;
    assert!(!err, "{t}");
    assert!(t.contains("Added 1 review comment"), "{t}");
    let (t, err) = tool(&env, &sid, "GetDiffComments", json!({"state": "draft"})).await;
    assert!(!err, "{t}");
    let list: Value = serde_json::from_str(&t).unwrap();
    assert_eq!(list[0]["path"], "notes.txt");
    assert_eq!(list[0]["line"], 2);
    assert_eq!(list[0]["author"], "agent");
    let (t, err) = tool(
        &env,
        &sid,
        "DiffComment",
        json!({"comments": [{"path": "../etc/passwd", "line": 1, "body": "x"}]}),
    )
    .await;
    assert!(err, "{t}");

    // GetWorkspaceDiff: the staged notes.txt is in the uncommitted diff.
    common::git(Path::new(&ws.path), &["add", "notes.txt"]);
    let (t, err) = tool(
        &env,
        &sid,
        "GetWorkspaceDiff",
        json!({"scope": "uncommitted"}),
    )
    .await;
    assert!(
        !err && t.contains("notes.txt") && t.contains("+second"),
        "{t}"
    );
    let (t, err) = tool(&env, &sid, "GetWorkspaceDiff", json!({"scope": "sideways"})).await;
    assert!(err && t.contains("Unknown scope"), "{t}");

    // GetTerminalOutput: nothing ran yet, then the run's output.
    let (t, err) = tool(&env, &sid, "GetTerminalOutput", json!({"source": "run"})).await;
    assert!(err && t.contains("nothing has run"), "{t}");
    let (t, err) = tool(
        &env,
        &sid,
        "GetTerminalOutput",
        json!({"source": "terminal", "terminal": 3}),
    )
    .await;
    assert!(err && t.contains("Terminal 3 is not open"), "{t}");
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"actions": [{"id": "a-hi", "name": "Hi",
            "command": "echo agent-tool-output-ok", "icon": "play.fill", "isDefault": true, "hidden": false}]}}),
    )
    .await;
    env.call(
        "action.start",
        json!({"workspaceId": ws.id, "actionId": "a-hi"}),
    )
    .await;
    let t = env
        .until("run output", || async {
            let (t, err) = tool(&env, &sid, "GetTerminalOutput", json!({"source": "run"})).await;
            (!err && t.contains("agent-tool-output-ok")).then_some(t)
        })
        .await;
    assert!(t.contains("agent-tool-output-ok"), "{t}");

    // SetTargetBranch changes the workspace's target.
    common::git(&env.repo, &["branch", "release"]);
    let (t, err) = tool(&env, &sid, "SetTargetBranch", json!({"branch": "release"})).await;
    assert!(!err && t.contains("release"), "{t}");
    assert_eq!(env.workspace(&ws.id).await.target_branch, "release");
    let (t, err) = tool(&env, &sid, "SetTargetBranch", json!({"branch": " "})).await;
    assert!(err, "{t}");

    // LinkPullRequest links #12 (through the fake gh).
    let (t, err) = tool(&env, &sid, "LinkPullRequest", json!({"pr": "#12"})).await;
    assert!(!err && t.contains("https://github.com/o/r/pull/12"), "{t}");
    let (t, err) = tool(&env, &sid, "LinkPullRequest", json!({"pr": true})).await;
    assert!(err && t.contains("number or a URL"), "{t}");

    // The workspace tools are gated by the setting, read on every call.
    let (t, err) = tool(&env, &sid, "ListWorkspaces", json!({})).await;
    assert!(err && t.contains("Settings"), "{t}");
    env.call(
        "settings.update",
        json!({"allowAgentsEditWorkspaces": true}),
    )
    .await;
    let (t, err) = tool(&env, &sid, "ListWorkspaces", json!({})).await;
    assert!(!err, "{t}");
    let list: Value = serde_json::from_str(&t).unwrap();
    let me = list
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == ws.id)
        .unwrap();
    assert_eq!(me["current"], true);
    let (t, err) = tool(&env, &sid, "ListRepositories", json!({})).await;
    assert!(!err && t.contains(&ws.repo_id), "{t}");
    let (t, err) = tool(&env, &sid, "ListSessions", json!({})).await;
    assert!(!err, "{t}");
    let sessions: Value = serde_json::from_str(&t).unwrap();
    assert!(
        sessions
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == sid && s["current"] == true)
    );
    let (t, err) = tool(
        &env,
        &sid,
        "RenameWorkspace",
        json!({"id": ws.id, "title": "Agent named"}),
    )
    .await;
    assert!(!err, "{t}");
    assert_eq!(env.workspace(&ws.id).await.title, "Agent named");
    let (t, err) = tool(
        &env,
        &sid,
        "SetWorkspaceStatus",
        json!({"id": ws.id, "status": "inReview"}),
    )
    .await;
    assert!(!err, "{t}");
    assert_eq!(
        serde_json::to_value(env.workspace(&ws.id).await.status).unwrap(),
        json!("inReview")
    );
    let (_, err) = tool(
        &env,
        &sid,
        "SetWorkspaceStatus",
        json!({"id": ws.id, "status": null}),
    )
    .await;
    assert!(!err);
    assert!(env.workspace(&ws.id).await.status.is_none());

    // MoveWorkspaceToSection, into a real section and out again.
    let section = env.call("section.create", json!({"name": "Agents"})).await;
    let section_id = section["id"].as_str().unwrap().to_owned();
    let (t, err) = tool(
        &env,
        &sid,
        "MoveWorkspaceToSection",
        json!({"id": ws.id, "sectionId": section_id}),
    )
    .await;
    assert!(!err, "{t}");
    assert_eq!(
        env.workspace(&ws.id).await.section_id.as_deref(),
        Some(section_id.as_str())
    );
    let (_, err) = tool(
        &env,
        &sid,
        "MoveWorkspaceToSection",
        json!({"id": ws.id, "sectionId": null}),
    )
    .await;
    assert!(!err);
    assert!(env.workspace(&ws.id).await.section_id.is_none());

    // CreateSession: a new chat whose first message came from the tool.
    let (t, err) = tool(
        &env,
        &sid,
        "CreateSession",
        json!({"prompt": "Write the changelog"}),
    )
    .await;
    assert!(!err, "{t}");
    let created: Value = serde_json::from_str(&t).unwrap();
    let new_sid = created["sessionId"].as_str().unwrap().to_owned();
    assert_ne!(new_sid, sid);
    assert_eq!(created["workspaceId"], ws.id);
    let first = env
        .until("the tool's message", || async {
            let v = env
                .call("session.items", json!({"sessionId": new_sid, "limit": 50}))
                .await;
            v["items"]
                .as_array()
                .and_then(|i| i.iter().find(|i| i["kind"] == "user").cloned())
        })
        .await;
    assert_eq!(first["text"], "Write the changelog");
    assert_eq!(first["origin"], "agentTool");
    let (t, err) = tool(&env, &sid, "CreateSession", json!({"prompt": "  "})).await;
    assert!(err, "{t}");

    // CreateWorkspace makes a workspace in the repository.
    let before = env.state().await.workspaces.len();
    let (t, err) = tool(
        &env,
        &sid,
        "CreateWorkspace",
        json!({"repoId": ws.repo_id, "task": "Try the other approach"}),
    )
    .await;
    assert!(!err, "{t}");
    let made: Value = serde_json::from_str(&t).unwrap();
    let made_id = made["id"].as_str().unwrap().to_owned();
    assert_eq!(env.state().await.workspaces.len(), before + 1);
    assert_eq!(env.workspace(&made_id).await.repo_id, ws.repo_id);
    let (t, err) = tool(
        &env,
        &sid,
        "CreateWorkspace",
        json!({"repoId": ws.repo_id, "task": ""}),
    )
    .await;
    assert!(err && t.contains("task"), "{t}");

    let (t, err) = tool(&env, &sid, "ArchiveWorkspaces", json!({"ids": [ws.id]})).await;
    assert!(err && t.contains("running in"), "{t}");
    let (t, err) = tool(&env, &sid, "GetRepositorySettings", json!({})).await;
    assert!(!err && t.contains("setupScript"), "{t}");
    let (t, err) = tool(
        &env,
        &sid,
        "UpdateRepositorySettings",
        json!({"settings": {"branchPrefix": "agent/"}}),
    )
    .await;
    assert!(!err, "{t}");
    let (t, _) = tool(&env, &sid, "GetRepositorySettings", json!({})).await;
    assert!(t.contains("agent/"), "{t}");

    // Plan mode: only Get*/List* run.
    env.call(
        "session.setConfig",
        json!({"sessionId": sid, "permissionMode": "plan"}),
    )
    .await;
    let (t, err) = tool(&env, &sid, "NotifyUser", json!({"title": "x"})).await;
    assert!(err && t == "Not allowed in plan mode.", "{t}");
    let (t, err) = tool(
        &env,
        &sid,
        "DiffComment",
        json!({"comments": [{"path": "notes.txt", "line": 1, "body": "x"}]}),
    )
    .await;
    assert!(err && t == "Not allowed in plan mode.", "{t}");
    let (t, err) = tool(&env, &sid, "GetDiffComments", json!({})).await;
    assert!(!err, "{t}");
    let (_, err) = tool(&env, &sid, "ListWorkspaces", json!({})).await;
    assert!(!err);

    // Turning the setting off applies to the next call.
    env.call(
        "settings.update",
        json!({"allowAgentsEditWorkspaces": false}),
    )
    .await;
    let (t, err) = tool(&env, &sid, "ListWorkspaces", json!({})).await;
    assert!(err && t.contains("Settings"), "{t}");
}
