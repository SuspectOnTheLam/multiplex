//! M4 panel (protocols §6.4.4): the agent browser bridge with a fake app
//! client that subscribes to `browser` and answers `browser.respond`, and
//! the hidden agent-login PTY (L8). Against a real multiplexd on a temp
//! data dir.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::TestEnv;
use mx_proto::local::ClientKind;
use mx_proto::m4::panel::BrowserCall;
use mx_proto::{ErrorReason, EventBody};
use mxd::client::{Client, ClientError};
use serde_json::{Value, json};

fn hooks(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut v = vec![(
        "MULTIPLEX_INTERNAL_AGENT_TEST_HOOKS".to_owned(),
        "1".to_owned(),
    )];
    v.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    v
}

/// Runs a tool as the session's agent would (`agent.internalToolCall`).
async fn tool(env: &TestEnv, sid: &str, name: &str, input: Value) -> Value {
    env.call(
        "agent.internalToolCall",
        json!({"sessionId": sid, "tool": name, "input": input}),
    )
    .await
}

fn text_of(r: &Value) -> String {
    r["content"][0]["text"].as_str().unwrap_or("").to_owned()
}

/// A fake Multiplex app: a second connection subscribed to `browser`.
async fn fake_app(env: &TestEnv, name: &str) -> Arc<Client> {
    let (c, _) = Client::connect_hello(&env.data.join("multiplexd.sock"), ClientKind::App, name)
        .await
        .expect("fake app connects");
    c.call_value("subscribe", json!({"topics": ["browser"]}))
        .await
        .expect("subscribe browser");
    Arc::new(c)
}

/// The next browser call the fake app receives.
async fn next_call(app: &Client) -> BrowserCall {
    loop {
        let e = app
            .next_event(Duration::from_secs(15))
            .await
            .expect("a browser call");
        if let EventBody::Call { call } = e.body {
            return call;
        }
    }
}

async fn enable(env: &TestEnv) {
    env.call("settings.update", json!({"allowAgentsUsePreviews": true}))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_is_listed_and_refuses_without_an_app_or_the_setting() {
    let env = TestEnv::start_with(common::SCRIPT, hooks(&[])).await;
    assert!(
        env.hello.features.iter().any(|f| f == "browserBridge"),
        "{:?}",
        env.hello.features
    );
    let (_ws, sid) = env.ready_session().await;

    // The setting is off by default.
    let _app = fake_app(&env, "app").await;
    let r = tool(&env, &sid, "BrowserSnapshot", json!({})).await;
    assert_eq!(r["isError"], true, "{r}");
    assert!(text_of(&r).contains("Allow agents to use previews"), "{r}");

    // On, but no app subscribed: refused at once.
    enable(&env).await;
    drop(_app);
    let started = std::time::Instant::now();
    let r = env
        .until("the app is gone", || async {
            let r = tool(&env, &sid, "BrowserSnapshot", json!({})).await;
            text_of(&r).contains("No Multiplex window").then_some(r)
        })
        .await;
    assert_eq!(r["isError"], true);
    assert!(started.elapsed() < Duration::from_secs(10));

    // Unknown and malformed answers.
    let e = env
        .call_err(
            "browser.respond",
            json!({"callId": "nope", "ok": true, "text": "x"}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{e:?}");
    let e = env.call_err("browser.respond", json!({"ok": true})).await;
    assert_eq!(e.code, -32602, "{e:?}");
    let e = env
        .call_err(
            "browser.respond",
            json!({"callId": "c", "ok": true, "imageB64": "x", "mimeType": "image/gif"}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_reach_the_app_and_answers_reach_the_agent() {
    let env = TestEnv::start_with(common::SCRIPT, hooks(&[])).await;
    let (ws, sid) = env.ready_session().await;
    enable(&env).await;
    let app = fake_app(&env, "app").await;

    // Success: the call carries the workspace, session, action and params.
    let a = app.clone();
    let answer = tokio::spawn(async move {
        let call = next_call(&a).await;
        a.call_value(
            "browser.respond",
            json!({"callId": call.call_id, "ok": true,
                   "text": "URL: http://localhost:3000/\n- button \"Sign in\" [ref=e1]"}),
        )
        .await
        .unwrap();
        call
    });
    let r = tool(&env, &sid, "BrowserClick", json!({"ref": "e1"})).await;
    let call = answer.await.unwrap();
    assert_eq!(call.workspace_id, ws.id);
    assert_eq!(call.session_id, sid);
    assert_eq!(call.action.as_str(), "click");
    assert_eq!(call.params, json!({"ref": "e1"}));
    assert!(call.deadline > mxd::now_ms());
    assert!(r["isError"].is_null() || r["isError"] == false, "{r}");
    assert!(text_of(&r).contains("[ref=e1]"), "{r}");

    // The app's error passes through with its message.
    let a = app.clone();
    let answer = tokio::spawn(async move {
        let call = next_call(&a).await;
        a.call_value(
            "browser.respond",
            json!({"callId": call.call_id, "ok": false,
                   "error": {"kind": "staleRef", "message": "Ref e9 is no longer on the page. Take a new snapshot."}}),
        )
        .await
        .unwrap();
    });
    let r = tool(&env, &sid, "BrowserClick", json!({"ref": "e9"})).await;
    answer.await.unwrap();
    assert_eq!(r["isError"], true);
    assert!(text_of(&r).contains("Take a new snapshot"), "{r}");

    // An image answer becomes image content.
    let a = app.clone();
    let answer = tokio::spawn(async move {
        let call = next_call(&a).await;
        assert_eq!(call.action.as_str(), "screenshot");
        a.call_value(
            "browser.respond",
            json!({"callId": call.call_id, "ok": true, "imageB64": "iVBORw0KGgo=", "mimeType": "image/png"}),
        )
        .await
        .unwrap();
        // A second answer to the same call is refused.
        let e = a
            .call_value(
                "browser.respond",
                json!({"callId": call.call_id, "ok": true}),
            )
            .await
            .unwrap_err();
        match e {
            ClientError::Rpc(e) => assert_eq!(e.reason(), Some(ErrorReason::NotFound)),
            e => panic!("{e:?}"),
        }
    });
    let r = tool(&env, &sid, "BrowserScreenshot", json!({})).await;
    answer.await.unwrap();
    let content = r["content"].as_array().unwrap();
    assert_eq!(content.len(), 1, "{r}");
    assert_eq!(content[0]["type"], "image");
    assert_eq!(content[0]["data"], "iVBORw0KGgo=");
    assert_eq!(content[0]["mimeType"], "image/png");

    // A refused payload fails the agent's call at once (no 30 s timeout).
    let a = app.clone();
    let answer = tokio::spawn(async move {
        let call = next_call(&a).await;
        let e = a
            .call_value(
                "browser.respond",
                json!({"callId": call.call_id, "ok": true, "imageB64": "R0lG", "mimeType": "image/gif"}),
            )
            .await
            .unwrap_err();
        match e {
            ClientError::Rpc(e) => assert_eq!(e.code, -32602, "{e:?}"),
            e => panic!("{e:?}"),
        }
    });
    let started = std::time::Instant::now();
    let r = tool(&env, &sid, "BrowserScreenshot", json!({})).await;
    answer.await.unwrap();
    assert_eq!(r["isError"], true, "{r}");
    assert!(text_of(&r).contains("unsupported type"), "{r}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_most_recent_subscriber_gets_calls_and_late_answers_expire() {
    let env = TestEnv::start_with(
        common::SCRIPT,
        hooks(&[("MULTIPLEX_INTERNAL_BROWSER_TIMEOUT_MS", "1500")]),
    )
    .await;
    let (_ws, sid) = env.ready_session().await;
    enable(&env).await;
    let first = fake_app(&env, "first").await;
    let second = fake_app(&env, "second").await;

    // The second window subscribed last: it gets the call; nobody answers,
    // so the call times out.
    let started = std::time::Instant::now();
    let r = tool(&env, &sid, "BrowserTabs", json!({})).await;
    assert_eq!(r["isError"], true);
    assert!(text_of(&r).contains("didn't answer"), "{r}");
    assert!(started.elapsed() < Duration::from_secs(10));
    let call = next_call(&second).await;
    assert_eq!(call.action.as_str(), "tabs");
    assert!(first.drain_events().await.is_empty());
    // Its late answer is refused.
    match second
        .call_value(
            "browser.respond",
            json!({"callId": call.call_id, "ok": true, "text": "late"}),
        )
        .await
    {
        Err(ClientError::Rpc(e)) => assert_eq!(e.reason(), Some(ErrorReason::NotFound)),
        other => panic!("{other:?}"),
    }

    // The first window becomes active again (subscribes again): it wins.
    first
        .call_value("subscribe", json!({"topics": ["browser"]}))
        .await
        .unwrap();
    let a = first.clone();
    let other = second.clone();
    let answer = tokio::spawn(async move {
        let call = next_call(&a).await;
        // Another client can't answer (or forge) a call it wasn't sent.
        match other
            .call_value(
                "browser.respond",
                json!({"callId": call.call_id, "ok": true, "text": "forged"}),
            )
            .await
        {
            Err(ClientError::Rpc(e)) => assert_eq!(e.reason(), Some(ErrorReason::NotFound)),
            r => panic!("{r:?}"),
        }
        a.call_value(
            "browser.respond",
            json!({"callId": call.call_id, "ok": true, "text": "tab-1 http://localhost:3000/ (active)"}),
        )
        .await
        .unwrap();
    });
    let r = tool(&env, &sid, "BrowserTabs", json!({})).await;
    answer.await.unwrap();
    assert!(text_of(&r).contains("tab-1"), "{r}");
    assert!(second.drain_events().await.is_empty());

    // A window that goes away fails its open call at once with noApp.
    let s2 = second.clone();
    second
        .call_value("unsubscribe", json!({"topics": ["browser"]}))
        .await
        .unwrap();
    drop(s2);
    let a = first.clone();
    let closer = tokio::spawn(async move {
        let _call = next_call(&a).await;
        a.call_value("unsubscribe", json!({"topics": ["browser"]}))
            .await
            .unwrap();
    });
    let r = tool(&env, &sid, "BrowserSnapshot", json!({})).await;
    closer.await.unwrap();
    assert_eq!(r["isError"], true);
    assert!(text_of(&r).contains("closed"), "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn at_most_four_calls_per_workspace_run_at_once() {
    let env = TestEnv::start_with(
        common::SCRIPT,
        hooks(&[("MULTIPLEX_INTERNAL_BROWSER_TIMEOUT_MS", "3000")]),
    )
    .await;
    let (_ws, sid) = env.ready_session().await;
    enable(&env).await;
    let app = fake_app(&env, "app").await;
    let env = Arc::new(env);
    let mut calls = Vec::new();
    for _ in 0..6 {
        let (env, sid) = (env.clone(), sid.clone());
        calls.push(tokio::spawn(async move {
            tool(&env, &sid, "BrowserConsole", json!({})).await
        }));
    }
    // Four calls arrive; the other two wait for a slot.
    let mut got = Vec::new();
    for _ in 0..4 {
        got.push(next_call(&app).await);
    }
    assert!(app.next_event(Duration::from_millis(600)).await.is_none());
    // Answering one lets the next one through.
    app.call_value(
        "browser.respond",
        json!({"callId": got[0].call_id, "ok": true, "text": "no messages"}),
    )
    .await
    .unwrap();
    let fifth = next_call(&app).await;
    for c in got.iter().skip(1).chain(std::iter::once(&fifth)) {
        let _ = app
            .call_value(
                "browser.respond",
                json!({"callId": c.call_id, "ok": true, "text": "no messages"}),
            )
            .await;
    }
    let sixth = next_call(&app).await;
    let _ = app
        .call_value(
            "browser.respond",
            json!({"callId": sixth.call_id, "ok": true, "text": "no messages"}),
        )
        .await;
    for c in calls {
        let r = c.await.unwrap();
        assert!(text_of(&r).contains("no messages"), "{r}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_login_pty_is_hidden() {
    let env = TestEnv::start_with(common::SCRIPT, hooks(&[])).await;
    let script = env.base().join("fake-claude");
    std::fs::write(
        &script,
        "#!/bin/sh\necho 'Use the url below to sign in:'\necho 'https://claude.ai/oauth/authorize?code=true&client_id=fake'\nprintf 'Paste code here if prompted > '\nread code\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.call(
        "settings.update",
        json!({"claudeExecutablePath": script.to_string_lossy()}),
    )
    .await;
    let login = env.call("agent.loginStart", json!({})).await;
    assert!(login["url"].as_str().unwrap().starts_with("https://"));
    let pty_id = env
        .until("the login PTY in the log", || async {
            let log = env.daemon_log();
            log.lines().find_map(|l| {
                l.split("agent-login PTY ")
                    .nth(1)
                    .and_then(|r| r.split_whitespace().next())
                    .map(str::to_owned)
            })
        })
        .await;

    // Never listed, attached, streamed or read.
    let l = env
        .call("pty.list", json!({"workspaceId": "multiplex-agent-login"}))
        .await;
    assert_eq!(l["ptys"], json!([]));
    let e = env.call_err("pty.attach", json!({"ptyId": pty_id})).await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{e:?}");
    let e = env.call_err("pty.output", json!({"ptyId": pty_id})).await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{e:?}");
    let e = env
        .call_err("pty.write", json!({"ptyId": pty_id, "dataB64": "aGkK"}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{e:?}");
    let e = env
        .call_err("subscribe", json!({"topics": [format!("pty:{pty_id}")]}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{e:?}");
    // Not counted in resources.
    let r = env.call("workspace.resources", json!({})).await;
    let ids: Vec<&str> = r["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["workspaceId"].as_str().or(w["id"].as_str()))
        .collect();
    assert!(!ids.contains(&"multiplex-agent-login"), "{r}");
    assert!(!r.to_string().contains("multiplex-agent-login"), "{r}");

    // Never restored.
    let mut env = env;
    env.restart_graceful().await;
    let dir = env.data.join("pty");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            assert!(
                !text.contains("multiplex-agent-login"),
                "{}",
                e.path().display()
            );
        }
    }
    let l = env
        .call("pty.list", json!({"workspaceId": "multiplex-agent-login"}))
        .await;
    assert_eq!(l["ptys"], json!([]));
}

// ---- browser targets are app clients only ---------------------------------------------

/// A CLI, relay or test client that subscribes to `browser` after the app
/// never takes the agent's calls (and alone is no app).
#[tokio::test(flavor = "multi_thread")]
async fn only_app_clients_become_browser_targets() {
    let env = TestEnv::start_with(common::SCRIPT, hooks(&[])).await;
    let (_ws, sid) = env.ready_session().await;
    enable(&env).await;
    let app = fake_app(&env, "app").await;
    let mut others = Vec::new();
    for kind in [ClientKind::Cli, ClientKind::Relay, ClientKind::Test] {
        let (c, _) = Client::connect_hello(&env.data.join("multiplexd.sock"), kind, "other")
            .await
            .expect("connects");
        c.call_value("subscribe", json!({"topics": ["browser"]}))
            .await
            .expect("subscribe is accepted");
        others.push(c);
    }
    let a = app.clone();
    let answer = tokio::spawn(async move {
        let call = next_call(&a).await;
        a.call_value(
            "browser.respond",
            json!({"callId": call.call_id, "ok": true, "text": "tab-1 http://localhost:3000/ (active)"}),
        )
        .await
        .unwrap();
    });
    let r = tool(&env, &sid, "BrowserTabs", json!({})).await;
    answer.await.unwrap();
    assert!(text_of(&r).contains("tab-1"), "{r}");
    for c in &others {
        assert!(c.drain_events().await.is_empty());
    }

    // Without the app the others don't count: noApp at once.
    app.call_value("unsubscribe", json!({"topics": ["browser"]}))
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let r = tool(&env, &sid, "BrowserSnapshot", json!({})).await;
    assert_eq!(r["isError"], true);
    assert!(text_of(&r).contains("No Multiplex window"), "{r}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

// ---- actions in project workspaces (protocols §5.4.2) ---------------------------------

fn action(id: &str, command: &str, default: bool) -> Value {
    json!({"id": id, "name": id, "command": command, "icon": "play.fill",
           "isDefault": default, "hidden": false})
}

/// Waits for `Workspace.run` to satisfy `f`.
async fn wait_run(env: &TestEnv, ws_id: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    env.until(what, || async {
        let w = env.workspace(ws_id).await;
        let run = serde_json::to_value(&w.run).unwrap();
        f(&run).then_some(run)
    })
    .await
}

/// A project workspace offers every member's actions keyed `<dir> <id>`
/// and runs each in its member's worktree.
#[tokio::test(flavor = "multi_thread")]
async fn project_workspace_actions_run_in_their_member() {
    let env = TestEnv::start().await;
    let api = env.repo_id().await;
    env.call("repo.update", json!({"id": api, "name": "api"}))
        .await;
    let web_path = env.base().join("repos").join("web");
    common::make_repo(&web_path);
    let web = env
        .call("repo.add", json!({"path": web_path.to_string_lossy()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let pid = env
        .call(
            "project.create",
            json!({"name": "Shop", "repoIds": [api, web]}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let wid = env
        .call(
            "workspace.create",
            json!({"projectId": pid, "fetch": false}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ready = env
        .wait_ws_state(&wid, mx_proto::WorkspaceState::Ready)
        .await;
    let members = ready.members.clone().unwrap();
    let (api_dir, api_wt) = (
        members[0].dir.clone(),
        std::path::PathBuf::from(&members[0].path),
    );
    let (web_dir, web_wt) = (
        members[1].dir.clone(),
        std::path::PathBuf::from(&members[1].path),
    );

    // No member has actions yet.
    let e = env
        .call_err("action.start", json!({"workspaceId": wid}))
        .await;
    assert_eq!(e.data.as_ref().unwrap()["kind"], "noActions", "{e:?}");

    let script = "echo \"$MULTIPLEX_MEMBER_DIR\" > ran.txt";
    env.call(
        "repo.update",
        json!({"id": api, "settings": {"actions": [action("build", script, false)]}}),
    )
    .await;
    env.call(
        "repo.update",
        json!({"id": web, "settings": {"actions": [action("dev", script, true)]}}),
    )
    .await;

    // The default: the first member with a default action (web).
    let r = env.call("action.start", json!({"workspaceId": wid})).await;
    assert_eq!(r["actionId"], format!("{web_dir} dev"));
    wait_run(&env, &wid, "web run exits", |r| r["state"] == "exited").await;
    let ran = std::fs::read_to_string(web_wt.join("ran.txt")).expect("ran in the web worktree");
    assert_eq!(ran.trim(), web_dir);
    assert!(!ready_path(&ready).join("ran.txt").exists());

    // A keyed id picks the member.
    let r = env
        .call(
            "action.start",
            json!({"workspaceId": wid, "actionId": format!("{api_dir} build")}),
        )
        .await;
    assert_eq!(r["actionId"], format!("{api_dir} build"));
    let run = wait_run(&env, &wid, "api run exits", |r| r["state"] == "exited").await;
    assert_eq!(run["exitCode"], 0);
    let ran = std::fs::read_to_string(api_wt.join("ran.txt")).expect("ran in the api worktree");
    assert_eq!(ran.trim(), api_dir);

    // An action of the wrong member is unknown.
    let e = env
        .call_err(
            "action.start",
            json!({"workspaceId": wid, "actionId": format!("{api_dir} dev")}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{e:?}");

    // Spotlight is for single-repository workspaces.
    let e = env
        .call_err("spotlight.start", json!({"workspaceId": wid}))
        .await;
    assert_eq!(
        e.data.as_ref().unwrap()["kind"],
        "projectWorkspace",
        "{e:?}"
    );
}

fn ready_path(ws: &mx_proto::Workspace) -> std::path::PathBuf {
    std::path::PathBuf::from(&ws.path)
}
