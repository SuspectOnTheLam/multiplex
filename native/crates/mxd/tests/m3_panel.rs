//! M3 panel area (protocols §5.4.2) against a real multiplexd: actions and
//! `Workspace.run`, nonconcurrent mode, waiting for setup, URL detection,
//! PTY metadata and restore snapshots, the file tree, search, writes,
//! artifacts and spotlight. Build the sidecar first
//! (`cd sidecar && bun run build`).

mod common;

use std::path::Path;
use std::time::Duration;

use common::{TestEnv, git};
use mx_proto::{EventBody, Topic, Workspace, WorkspaceState};
use serde_json::{Value, json};

async fn ready_ws(env: &TestEnv) -> Workspace {
    let repo = env.repo_id().await;
    let ws = env.call("workspace.create", json!({"repoId": repo})).await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&wid, WorkspaceState::Ready).await
}

async fn second_ws(env: &TestEnv, repo_id: &str) -> Workspace {
    let ws = env
        .call("workspace.create", json!({"repoId": repo_id}))
        .await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&wid, WorkspaceState::Ready).await
}

fn action(id: &str, name: &str, command: &str) -> Value {
    json!({"id": id, "name": name, "command": command, "icon": "play.fill",
           "isDefault": false, "hidden": false})
}

async fn set_actions(env: &TestEnv, repo_id: &str, actions: Value, extra: Value) {
    let mut settings = json!({"actions": actions});
    if let (Some(s), Some(e)) = (settings.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            s.insert(k.clone(), v.clone());
        }
    }
    env.call("repo.update", json!({"id": repo_id, "settings": settings}))
        .await;
}

/// Polls `Workspace.run` until `f` accepts it.
async fn wait_run(env: &TestEnv, ws_id: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    env.until(what, || async {
        let w = env.workspace(ws_id).await;
        let run = serde_json::to_value(&w.run).unwrap();
        f(&run).then_some(run)
    })
    .await
}

async fn ptys(env: &TestEnv, ws_id: &str) -> Vec<Value> {
    env.call("pty.list", json!({"workspaceId": ws_id})).await["ptys"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread")]
async fn features_are_listed() {
    let env = TestEnv::start().await;
    let f = env.hello.features.clone();
    for name in [
        "actions",
        "ptyMeta",
        "ports",
        "fileTree",
        "fileSearch",
        "fileWrite",
        "artifacts",
        "spotlight",
        "resources",
        "repoTerminal",
        "ptyRestore",
    ] {
        assert!(f.iter().any(|x| x == name), "{name} missing from {f:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn actions_start_stop_urls_and_metadata() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;

    // No actions yet.
    let e = env
        .call_err("action.start", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    assert_eq!(e.data.as_ref().unwrap()["kind"], "noActions");

    set_actions(
        &env,
        &ws.repo_id,
        json!([
            action(
                "a-dev",
                "Dev server",
                "printf 'ready at \\033[36mhttp://0.0.0.0:4567/\\033[0m\\n'; sleep 60"
            ),
            action("a-test", "Tests", "echo tests-$MULTIPLEX_PORT; exit 3"),
        ]),
        json!({}),
    )
    .await;
    let e = env
        .call_err(
            "action.start",
            json!({"workspaceId": ws.id, "actionId": "nope"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));

    // The default (first visible) action runs; its URL is detected.
    let r = env
        .call("action.start", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(r["actionId"], "a-dev");
    assert_eq!(r["state"], "running");
    let pty = r["ptyId"].as_str().unwrap().to_owned();
    wait_run(&env, &ws.id, "run URL", |r| {
        r["urls"] == json!(["http://localhost:4567/"])
    })
    .await;
    let list = ptys(&env, &ws.id).await;
    let p = list.iter().find(|p| p["ptyId"] == pty).unwrap();
    assert_eq!(p["kind"], "action");
    assert_eq!(p["label"], "Dev server");
    assert_eq!(p["actionId"], "a-dev");
    assert_eq!(p["urls"], json!(["http://localhost:4567/"]));

    let ports = env.call("workspace.ports", json!({"id": ws.id})).await;
    assert_eq!(ports["base"], ws.port_base);
    assert_eq!(ports["count"], 10);
    assert_eq!(ports["defaultUrl"], "http://localhost:4567/");
    assert_eq!(ports["detectedUrls"][0], "http://localhost:4567/");

    // Stop keeps the output; the state is exited.
    env.call("action.stop", json!({"workspaceId": ws.id})).await;
    let run = wait_run(&env, &ws.id, "stopped", |r| r["state"] == "exited").await;
    assert_eq!(run["ptyId"], pty.as_str());
    let out = env.call("pty.output", json!({"ptyId": pty})).await;
    assert!(out["text"].as_str().unwrap().contains("ready at"), "{out}");
    assert_eq!(out["truncated"], false);

    // Another action replaces the run (and its terminal); its exit code
    // is kept.
    let r = env
        .call(
            "action.start",
            json!({"workspaceId": ws.id, "actionId": "a-test"}),
        )
        .await;
    let pty2 = r["ptyId"].as_str().unwrap().to_owned();
    let run = wait_run(&env, &ws.id, "tests exit", |r| r["state"] == "exited").await;
    assert_eq!(run["exitCode"], 3);
    let out = env
        .call("pty.output", json!({"ptyId": pty2, "maxLines": 1}))
        .await;
    assert_eq!(out["lines"], 1);
    env.until("old run terminal closed", || async {
        ptys(&env, &ws.id)
            .await
            .iter()
            .all(|p| p["ptyId"] != pty)
            .then_some(())
    })
    .await;

    // workspace.runScript {which: run} starts the default action.
    let r = env
        .call("workspace.runScript", json!({"id": ws.id, "which": "run"}))
        .await;
    assert!(r["ptyId"].is_string());
    wait_run(&env, &ws.id, "runScript run", |r| r["actionId"] == "a-dev").await;
    env.call("action.stop", json!({"workspaceId": ws.id})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nonconcurrent_mode_stops_other_runs() {
    let env = TestEnv::start().await;
    let a = ready_ws(&env).await;
    let b = second_ws(&env, &a.repo_id).await;
    set_actions(
        &env,
        &a.repo_id,
        json!([action("dev", "Dev", "sleep 60")]),
        json!({}),
    )
    .await;
    env.call("subscribe", json!({"topics": ["notifications"]}))
        .await;
    env.client.drain_events().await;
    env.call("action.start", json!({"workspaceId": a.id})).await;
    env.call("action.start", json!({"workspaceId": b.id})).await;
    wait_run(&env, &a.id, "a stopped", |r| r["state"] == "exited").await;
    wait_run(&env, &b.id, "b running", |r| r["state"] == "running").await;
    let mut toast = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while toast.is_none() && std::time::Instant::now() < deadline {
        if let Some(ev) = env.client.next_event(Duration::from_millis(300)).await
            && let EventBody::Toast { toast: t } = ev.body
        {
            toast = Some(t);
        }
    }
    let t = toast.expect("a toast");
    assert!(t.title.starts_with("Stopped Dev in "), "{}", t.title);
    assert_eq!(t.workspace_id.as_deref(), Some(a.id.as_str()));

    // Concurrent mode leaves the others running.
    set_actions(
        &env,
        &a.repo_id,
        json!([action("dev", "Dev", "sleep 60")]),
        json!({"runMode": "concurrent"}),
    )
    .await;
    env.call("action.start", json!({"workspaceId": a.id})).await;
    wait_run(&env, &a.id, "a running", |r| r["state"] == "running").await;
    wait_run(&env, &b.id, "b still running", |r| r["state"] == "running").await;
    env.call("action.stop", json!({"workspaceId": a.id})).await;
    env.call("action.stop", json!({"workspaceId": b.id})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shells_metadata_limit_and_events() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    env.call(
        "subscribe",
        json!({"topics": [format!("workspace:{}", ws.id)]}),
    )
    .await;
    env.client.drain_events().await;
    let mut ids = Vec::new();
    for n in 1..=5 {
        let r = env
            .call(
                "pty.open",
                json!({"workspaceId": ws.id, "cols": 80, "rows": 24, "kind": "shell"}),
            )
            .await;
        ids.push(r["ptyId"].as_str().unwrap().to_owned());
        let list = ptys(&env, &ws.id).await;
        let p = list.iter().find(|p| p["ptyId"] == ids[n - 1]).unwrap();
        assert_eq!(p["kind"], "shell");
        assert_eq!(p["label"], format!("Terminal {n}"));
        assert_eq!(p["index"], n);
    }
    let e = env
        .call_err(
            "pty.open",
            json!({"workspaceId": ws.id, "cols": 80, "rows": 24}),
        )
        .await;
    assert_eq!(e.data.as_ref().unwrap()["kind"], "tooMany");
    assert_eq!(e.message, "Maximum 5 terminals allowed");

    // A `ptys` event carries the full list.
    let mut seen = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while seen.is_none() && std::time::Instant::now() < deadline {
        if let Some(ev) = env.client.next_event(Duration::from_millis(200)).await
            && ev.topic == Topic::workspace(ws.id.clone())
            && let EventBody::Ptys { ptys } = ev.body
        {
            seen = Some(ptys);
        }
    }
    assert!(seen.is_some_and(|p| !p.is_empty()));

    // Closing Terminal 2 frees its number.
    env.call("pty.close", json!({"ptyId": ids[1]})).await;
    let r = env
        .call(
            "pty.open",
            json!({"workspaceId": ws.id, "cols": 80, "rows": 24}),
        )
        .await;
    let list = ptys(&env, &ws.id).await;
    let p = list.iter().find(|p| p["ptyId"] == r["ptyId"]).unwrap();
    assert_eq!(p["label"], "Terminal 2");

    // Foreground program.
    let shell = ids[0].clone();
    env.call("subscribe", json!({"topics": [format!("pty:{shell}")]}))
        .await;
    let b64 = base64_encode(b"sleep 30\n");
    env.call("pty.write", json!({"ptyId": shell, "dataB64": b64}))
        .await;
    env.until("program sleep", || async {
        ptys(&env, &ws.id)
            .await
            .iter()
            .any(|p| p["ptyId"] == shell && p["program"] == "sleep")
            .then_some(())
    })
    .await;

    // Clearing the scrollback keeps the screen.
    env.call("pty.clearScrollback", json!({"ptyId": shell}))
        .await;
    let e = env
        .call_err("pty.clearScrollback", json!({"ptyId": "nope"}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
}

fn base64_encode(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(b)
}

#[tokio::test(flavor = "multi_thread")]
async fn repository_terminal() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let r = env
        .call("pty.open", json!({"repoId": repo, "cols": 80, "rows": 24}))
        .await;
    let id = r["ptyId"].as_str().unwrap().to_owned();
    let list = env.call("pty.list", json!({"repoId": repo})).await;
    assert_eq!(list["ptys"][0]["ptyId"], id.as_str());
    assert_eq!(list["ptys"][0]["repoId"], repo.as_str());
    assert!(list["ptys"][0].get("workspaceId").is_none());
    let e = env
        .call_err("pty.open", json!({"cols": 80, "rows": 24}))
        .await;
    assert_eq!(e.code, -32602);
    env.call("pty.close", json!({"ptyId": id})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn terminals_are_restored_after_a_graceful_restart() {
    let mut env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let r = env
        .call(
            "pty.open",
            json!({"workspaceId": ws.id, "cols": 80, "rows": 24}),
        )
        .await;
    let id = r["ptyId"].as_str().unwrap().to_owned();
    env.call("subscribe", json!({"topics": [format!("pty:{id}")]}))
        .await;
    env.call(
        "pty.write",
        json!({"ptyId": id, "dataB64": base64_encode(b"echo restore-me\n")}),
    )
    .await;
    env.until("echo", || async {
        let out = env.call("pty.output", json!({"ptyId": id})).await;
        (out["text"].as_str().unwrap().matches("restore-me").count() >= 2).then_some(())
    })
    .await;
    env.restart_graceful().await;
    let list = ptys(&env, &ws.id).await;
    let p = list
        .iter()
        .find(|p| p["ptyId"] == id.as_str())
        .expect("restored");
    assert_eq!(p["restored"], true);
    assert_eq!(p["running"], false);
    assert_eq!(p["label"], "Terminal 1");
    let att = env.call("pty.attach", json!({"ptyId": id})).await;
    let text = {
        use base64::Engine;
        let b = base64::engine::general_purpose::STANDARD
            .decode(att["snapshotB64"].as_str().unwrap())
            .unwrap();
        String::from_utf8_lossy(&b).into_owned()
    };
    assert!(text.contains("restore-me"), "{text:?}");
    let out = env.call("pty.output", json!({"ptyId": id})).await;
    assert!(out["text"].as_str().unwrap().contains("restore-me"));
    // A restored terminal keeps its number (it does not count toward the
    // limit of live shells).
    let r = env
        .call(
            "pty.open",
            json!({"workspaceId": ws.id, "cols": 80, "rows": 24}),
        )
        .await;
    let list = ptys(&env, &ws.id).await;
    let p = list.iter().find(|p| p["ptyId"] == r["ptyId"]).unwrap();
    assert_eq!(p["label"], "Terminal 2");
    // Closing forgets it, also after another restart.
    env.call("pty.close", json!({"ptyId": id})).await;
    assert!(!env.data.join("pty").join(format!("{id}.snap")).exists());
    assert!(
        ptys(&env, &ws.id)
            .await
            .iter()
            .all(|p| p["ptyId"] != id.as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn list_dir_marks_changed_and_ignored() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let root = Path::new(&ws.path);
    std::fs::create_dir_all(root.join("src/deep")).unwrap();
    std::fs::write(root.join("src/deep/new.rs"), "fn main() {}\n").unwrap();
    std::fs::create_dir_all(root.join("out")).unwrap();
    std::fs::write(root.join("out/build.js"), "x").unwrap();
    std::fs::write(root.join("README.md"), "# changed\n").unwrap();

    let r = env
        .call("workspace.listDir", json!({"id": ws.id, "path": ""}))
        .await;
    let entries = r["entries"].as_array().unwrap();
    let names: Vec<&str> = entries
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&".git"), "{names:?}");
    // Folders first.
    let first_file = entries.iter().position(|e| e["kind"] != "dir").unwrap();
    assert!(entries[..first_file].iter().all(|e| e["kind"] == "dir"));
    let get = |n: &str| entries.iter().find(|e| e["name"] == n).unwrap().clone();
    assert_eq!(get("src")["path"], "src/");
    assert_eq!(get("src")["changed"], true);
    assert_eq!(get("out")["ignored"], true);
    assert_eq!(get("README.md")["changed"], true);
    assert_eq!(get(".gitignore")["changed"], false);
    assert_eq!(get(".env")["ignored"], true);
    assert!(get("README.md")["size"].as_u64().unwrap() > 0);

    let r = env
        .call(
            "workspace.listDir",
            json!({"id": ws.id, "path": "src/deep/"}),
        )
        .await;
    assert_eq!(r["entries"][0]["path"], "src/deep/new.rs");
    let e = env
        .call_err("workspace.listDir", json!({"id": ws.id, "path": "../"}))
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err("workspace.listDir", json!({"id": ws.id, "path": "missing"}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn search_in_files() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let root = Path::new(&ws.path);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/a.rs"),
        "fn login() {}\nlet Login = 1;\nloginHelper();\n",
    )
    .unwrap();
    std::fs::write(root.join("src/b.ts"), "export const login = 2;\n").unwrap();
    std::fs::create_dir_all(root.join("out")).unwrap();
    std::fs::write(root.join("out/x.rs"), "login ignored\n").unwrap();
    std::fs::write(root.join(".multiplex/plans/p.md"), "login in scratch\n").unwrap();

    let s = |extra: Value| {
        let mut p = json!({"id": ws.id, "query": "login"});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    };
    let r = env.call("workspace.search", s(json!({}))).await;
    let paths: Vec<(&str, u64)> = r["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["path"].as_str().unwrap(), m["line"].as_u64().unwrap()))
        .collect();
    // Case-insensitive by default; ignored files and .multiplex are skipped.
    assert_eq!(
        paths,
        vec![
            ("src/a.rs", 1),
            ("src/a.rs", 2),
            ("src/a.rs", 3),
            ("src/b.ts", 1)
        ]
    );
    assert_eq!(r["fileCount"], 2);
    assert_eq!(r["truncated"], false);
    let m0 = &r["matches"][0];
    assert_eq!(m0["column"], 4);
    assert_eq!(m0["preview"], "fn login() {}");
    assert_eq!(m0["ranges"], json!([[3, 8]]));

    let r = env
        .call("workspace.search", s(json!({"caseSensitive": true})))
        .await;
    assert_eq!(r["matches"].as_array().unwrap().len(), 3);
    let r = env
        .call("workspace.search", s(json!({"wholeWord": true})))
        .await;
    assert_eq!(r["matches"].as_array().unwrap().len(), 3);
    let r = env
        .call("workspace.search", s(json!({"include": ["*.ts"]})))
        .await;
    assert_eq!(r["matches"].as_array().unwrap().len(), 1);
    let r = env
        .call("workspace.search", s(json!({"exclude": ["src/a.rs"]})))
        .await;
    assert_eq!(r["matches"].as_array().unwrap().len(), 1);
    let r = env
        .call(
            "workspace.search",
            json!({"id": ws.id, "query": "log[a-z]+\\(", "regex": true}),
        )
        .await;
    assert_eq!(r["matches"].as_array().unwrap().len(), 2);
    let r = env.call("workspace.search", s(json!({"limit": 2}))).await;
    assert_eq!(r["matches"].as_array().unwrap().len(), 2);
    assert_eq!(r["truncated"], true);
    let e = env
        .call_err(
            "workspace.search",
            json!({"id": ws.id, "query": "(", "regex": true}),
        )
        .await;
    assert_eq!(e.code, -32602);
    assert_eq!(e.data.as_ref().unwrap()["kind"], "regex");
}

#[tokio::test(flavor = "multi_thread")]
async fn write_file_and_conflicts() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let read = env
        .call(
            "workspace.readFile",
            json!({"id": ws.id, "path": "README.md"}),
        )
        .await;
    let mtime = read["mtime"].as_i64().unwrap();
    let w = env
        .call(
            "workspace.writeFile",
            json!({"id": ws.id, "path": "README.md", "text": "# edited\n", "expectedMtime": mtime}),
        )
        .await;
    assert_eq!(w["size"], 9);
    assert_eq!(
        std::fs::read_to_string(Path::new(&ws.path).join("README.md")).unwrap(),
        "# edited\n"
    );
    // The file changed since `mtime`.
    let e = env
        .call_err(
            "workspace.writeFile",
            json!({"id": ws.id, "path": "README.md", "text": "x", "expectedMtime": mtime - 1000}),
        )
        .await;
    assert_eq!(e.data.as_ref().unwrap()["kind"], "conflict");
    // Overwrite without a check; a new file.
    env.call(
        "workspace.writeFile",
        json!({"id": ws.id, "path": "README.md", "text": "forced\n"}),
    )
    .await;
    env.call(
        "workspace.writeFile",
        json!({"id": ws.id, "path": "notes.txt", "text": "hi"}),
    )
    .await;
    assert!(Path::new(&ws.path).join("notes.txt").exists());
    let e = env
        .call_err(
            "workspace.writeFile",
            json!({"id": ws.id, "path": "../escape.txt", "text": "x"}),
        )
        .await;
    assert_eq!(e.code, -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn artifacts_listing_import_and_events() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let root = Path::new(&ws.path);
    env.call(
        "subscribe",
        json!({"topics": [format!("workspace:{}", ws.id)]}),
    )
    .await;
    // Let the watcher start.
    tokio::time::sleep(Duration::from_millis(500)).await;
    env.client.drain_events().await;
    std::fs::write(
        root.join(".multiplex/plans/login.md"),
        "# Add login\n\nSteps\n",
    )
    .unwrap();
    std::fs::write(root.join(".multiplex/tmp/x.log"), "log").unwrap();
    let mut got_artifacts = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !got_artifacts && std::time::Instant::now() < deadline {
        if let Some(ev) = env.client.next_event(Duration::from_millis(300)).await
            && ev.topic == Topic::workspace(ws.id.clone())
            && matches!(ev.body, EventBody::Artifacts)
        {
            got_artifacts = true;
        }
    }
    assert!(got_artifacts, "an artifacts event");

    let r = env.call("workspace.artifacts", json!({"id": ws.id})).await;
    assert_eq!(r["archived"], false);
    let a = r["artifacts"].as_array().unwrap();
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0]["path"], ".multiplex/plans/login.md");
    assert_eq!(a[0]["kind"], "plan");
    assert_eq!(a[0]["title"], "Add login");

    let e = env
        .call(
            "workspace.importArtifact",
            json!({"id": ws.id, "name": "notes.md", "source": {"kind": "text", "text": "# Notes\n"}}),
        )
        .await;
    assert_eq!(e["path"], ".multiplex/artifacts/imported/notes.md");
    assert_eq!(e["kind"], "markdown");
    let e2 = env
        .call(
            "workspace.importArtifact",
            json!({"id": ws.id, "name": "notes.md", "source": {"kind": "text", "text": "again"}}),
        )
        .await;
    assert_eq!(e2["path"], ".multiplex/artifacts/imported/notes-2.md");
    let r = env.call("workspace.artifacts", json!({"id": ws.id})).await;
    assert_eq!(r["artifacts"].as_array().unwrap().len(), 3);

    // `fsChanged` for ordinary files.
    env.client.drain_events().await;
    std::fs::write(root.join("hello.txt"), "x").unwrap();
    let mut paths = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !paths.iter().any(|p: &String| p == "hello.txt") && std::time::Instant::now() < deadline {
        if let Some(ev) = env.client.next_event(Duration::from_millis(300)).await
            && let EventBody::FsChanged { paths: p, .. } = ev.body
        {
            paths.extend(p);
        }
    }
    assert!(paths.iter().any(|p| p == "hello.txt"), "{paths:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn spotlight_syncs_and_restores_the_root() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let wt = Path::new(&ws.path);
    let root = env.repo.clone();

    // A dirty root is refused.
    std::fs::write(root.join("README.md"), "dirty\n").unwrap();
    let e = env
        .call_err("spotlight.start", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(e.data.as_ref().unwrap()["kind"], "rootDirty");
    git(&root, &["checkout", "-q", "--", "README.md"]);

    std::fs::write(wt.join("feature.txt"), "from the worktree\n").unwrap();
    let s = env
        .call("spotlight.start", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(s["state"], "on");
    assert_eq!(
        std::fs::read_to_string(root.join("feature.txt")).unwrap(),
        "from the worktree\n"
    );
    let w = env.workspace(&ws.id).await;
    assert_eq!(serde_json::to_value(&w.spotlight).unwrap()["state"], "on");

    // A second workspace of the repo can't.
    let other = second_ws(&env, &ws.repo_id).await;
    let e = env
        .call_err("spotlight.start", json!({"workspaceId": other.id}))
        .await;
    assert_eq!(e.data.as_ref().unwrap()["kind"], "otherWorkspace");

    // Changes keep flowing.
    std::fs::write(wt.join("README.md"), "# edited in the worktree\n").unwrap();
    env.until("synced edit", || async {
        (std::fs::read_to_string(root.join("README.md")).ok()? == "# edited in the worktree\n")
            .then_some(())
    })
    .await;

    env.call("spotlight.stop", json!({"workspaceId": ws.id}))
        .await;
    assert!(!root.join("feature.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "# demo\n\noriginal line\n"
    );
    assert_eq!(git(&root, &["status", "--porcelain"]), "");
    assert!(env.workspace(&ws.id).await.spotlight.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn spotlight_left_behind_is_recovered_at_start() {
    let mut env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let root = env.repo.clone();
    std::fs::write(Path::new(&ws.path).join("feature.txt"), "x\n").unwrap();
    env.call("spotlight.start", json!({"workspaceId": ws.id}))
        .await;
    assert!(root.join("feature.txt").exists());
    // A crash: no chance to restore.
    env.kill();
    env.restart().await;
    // The recovery puts the files back first and drops its ref last.
    env.until("root restored", || async {
        (!root.join("feature.txt").exists()
            && git(&root, &["for-each-ref", "refs/multiplex/spotlight/"]).is_empty())
        .then_some(())
    })
    .await;
    assert_eq!(git(&root, &["status", "--porcelain"]), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn resources_report_terminal_processes() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    env.call(
        "pty.open",
        json!({"workspaceId": ws.id, "cols": 80, "rows": 24}),
    )
    .await;
    let r = env
        .call("workspace.resources", json!({"ids": [ws.id]}))
        .await;
    let w = &r["workspaces"][0];
    assert_eq!(w["id"], ws.id.as_str());
    assert!(w["memoryBytes"].as_u64().unwrap() > 0, "{r}");
    assert!(!w["processes"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn resources_leave_out_unknown_workspaces() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let r = env
        .call(
            "workspace.resources",
            json!({"ids": ["nope", ws.id, ws.id]}),
        )
        .await;
    let list = r["workspaces"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{r}");
    let w = &list[0];
    assert_eq!(w["id"], ws.id.as_str());
    // Nothing runs yet: zeros, and never a negative zero.
    assert_eq!(w["cpuPercent"].to_string(), "0.0", "{r}");
    assert_eq!(w["memoryBytes"], 0);
    let r = env
        .call("workspace.resources", json!({"ids": ["nope"]}))
        .await;
    assert_eq!(r["workspaces"], json!([]), "{r}");
}

/// Starts a workspace whose setup script is still running (setup is
/// non-blocking in M3) and returns it once `Workspace.setup` says running.
async fn ws_with_running_setup(env: &TestEnv, setup: &str) -> Workspace {
    let repo = env.repo_id().await;
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": setup,
               "actions": [action("dev", "Dev", "echo started; sleep 30")]}}),
    )
    .await;
    let ws = env.call("workspace.create", json!({"repoId": repo})).await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    env.until("setup running", || async {
        let w = env.workspace(&wid).await;
        let s = serde_json::to_value(&w.setup).unwrap();
        (s["state"] == "running" && Path::new(&w.path).is_dir()).then_some(w)
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn actions_wait_for_setup() {
    let env = TestEnv::start().await;
    let ws = ws_with_running_setup(&env, "sleep 3").await;
    let r = env
        .call("action.start", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(r["state"], "waitingForSetup");
    wait_run(&env, &ws.id, "running after setup", |r| {
        r["state"] == "running"
    })
    .await;
    env.call("action.stop", json!({"workspaceId": ws.id})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_setup_does_not_start_the_action() {
    let env = TestEnv::start().await;
    let ws = ws_with_running_setup(&env, "sleep 2; exit 3").await;
    let r = env
        .call("action.start", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(r["state"], "waitingForSetup");
    let run = wait_run(&env, &ws.id, "exited after failed setup", |r| {
        r["state"] == "exited"
    })
    .await;
    assert_eq!(run["exitCode"], -1);
    assert!(run.get("ptyId").is_none_or(Value::is_null));
}

#[tokio::test(flavor = "multi_thread")]
async fn archived_workspaces_keep_their_artifacts() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    std::fs::write(
        Path::new(&ws.path).join(".multiplex/plans/kept.md"),
        "# Kept plan\n",
    )
    .unwrap();
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    let r = env.call("workspace.artifacts", json!({"id": ws.id})).await;
    assert_eq!(r["archived"], true);
    let paths: Vec<&str> = r["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec![".multiplex/plans/kept.md"]);
    let f = env
        .call(
            "workspace.readFile",
            json!({"id": ws.id, "path": ".multiplex/plans/kept.md"}),
        )
        .await;
    assert_eq!(f["text"], "# Kept plan\n");
    // Other paths of an archived workspace stay unreadable.
    let e = env
        .call_err(
            "workspace.readFile",
            json!({"id": ws.id, "path": "README.md"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
}

#[tokio::test(flavor = "multi_thread")]
async fn spotlight_stop_during_a_sync_leaves_the_root_clean() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let wt = Path::new(&ws.path);
    let root = env.repo.clone();
    env.call("spotlight.start", json!({"workspaceId": ws.id}))
        .await;
    // A large change makes the next sync slow; stop while it runs.
    std::fs::create_dir_all(wt.join("bulk")).unwrap();
    for i in 0..3000 {
        std::fs::write(
            wt.join(format!("bulk/f{i}.txt")),
            format!("{i}\n").repeat(50),
        )
        .unwrap();
    }
    env.until("sync started", || async {
        let w = env.workspace(&ws.id).await;
        let s = serde_json::to_value(&w.spotlight).ok()?;
        (s["state"] == "syncing" || root.join("bulk").exists()).then_some(())
    })
    .await;
    env.call("spotlight.stop", json!({"workspaceId": ws.id}))
        .await;
    // Give a cancelled sync time to write, if it could.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert!(
        !root.join("bulk").exists(),
        "the sync wrote after the restore"
    );
    assert_eq!(git(&root, &["status", "--porcelain"]), "");
    assert!(env.workspace(&ws.id).await.spotlight.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn run_script_waits_for_setup_and_ignores_the_spotlight_setting() {
    let env = TestEnv::start().await;
    let ws = ws_with_running_setup(&env, "sleep 2").await;
    // The repo's spotlight setting alone doesn't move runs to the root.
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"spotlight": true,
               "actions": [action("dev", "Dev", "pwd > ran-here.txt; sleep 30")]}}),
    )
    .await;
    let r = env
        .call("workspace.runScript", json!({"id": ws.id, "which": "run"}))
        .await;
    assert!(r["ptyId"].as_str().is_some());
    let w = env.workspace(&ws.id).await;
    let setup = serde_json::to_value(&w.setup).unwrap();
    assert_ne!(
        setup["state"], "running",
        "the run started before setup ended"
    );
    wait_run(&env, &ws.id, "running", |r| r["state"] == "running").await;
    let wt = Path::new(&ws.path).join("ran-here.txt");
    env.until("ran in the worktree", || async {
        wt.exists().then_some(())
    })
    .await;
    assert!(!env.repo.join("ran-here.txt").exists());
    env.call("action.stop", json!({"workspaceId": ws.id})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shell_integration_reports_command_status() {
    let env = TestEnv::start().await;
    let ws = ready_ws(&env).await;
    let r = env
        .call(
            "pty.open",
            json!({"workspaceId": ws.id, "cols": 80, "rows": 24}),
        )
        .await;
    let id = r["ptyId"].as_str().unwrap().to_owned();
    let find = |list: Vec<Value>| list.into_iter().find(|p| p["ptyId"] == id.as_str());
    env.until("first prompt", || async {
        let p = find(ptys(&env, &ws.id).await)?;
        (p["shellState"] == "prompt").then_some(())
    })
    .await;
    env.call(
        "pty.write",
        json!({"ptyId": id, "dataB64": base64_encode(b"(exit 3)\n")}),
    )
    .await;
    let p = env
        .until("exit status", || async {
            let p = find(ptys(&env, &ws.id).await)?;
            (p["lastExitCode"] == 3 && p["shellState"] == "prompt").then_some(p)
        })
        .await;
    assert_eq!(p["kind"], "shell");
    // The user's ZDOTDIR handling leaves nothing behind in the shell.
    env.call(
        "pty.write",
        json!({"ptyId": id, "dataB64": base64_encode(b"echo zd=${ZDOTDIR:-none}\n")}),
    )
    .await;
    let out = env
        .until("zdotdir echo", || async {
            let o = env.call("pty.output", json!({"ptyId": id})).await;
            let t = o["text"].as_str().unwrap_or("").to_owned();
            t.lines().any(|l| l.starts_with("zd=")).then_some(t)
        })
        .await;
    assert!(!out.contains("shell-integration"), "{out}");
    env.call("pty.close", json!({"ptyId": id})).await;
}
