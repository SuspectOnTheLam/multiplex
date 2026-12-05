//! M4 agent (protocols §6.4.5): the Codex harness end to end with the fake
//! `codex` (sidecar/test/fixtures/codex) and the real sidecar run from its
//! sources, config sync on a fixture home, org MCP servers from a seeded
//! org cache, artifact templates in the guidance, and the browser tools'
//! gating with a fake app client. A real multiplexd on a temp data dir.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::TestEnv;
use mx_proto::chat::ChatItem;
use mx_proto::local::ClientKind;
use mx_proto::m4::panel::BrowserCall;
use mx_proto::{ErrorObject, EventBody, SessionStatus};
use mxd::client::Client;
use serde_json::{Value, json};

const FAKE_CODEX: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../sidecar/test/fixtures/codex/fake-codex"
);
const SIDECAR_MAIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sidecar/src/main.ts");

fn kind(e: &ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn bun() -> String {
    for c in ["/opt/homebrew/bin/bun", "/usr/local/bin/bun"] {
        if Path::new(c).is_file() {
            return c.to_owned();
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    format!("{home}/.bun/bin/bun")
}

/// A launcher that runs the sidecar from its sources (so the Codex harness
/// under test is the one in the tree, not an older compiled build).
struct Sidecar {
    dir: tempfile::TempDir,
}

impl Sidecar {
    fn new() -> Sidecar {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("mx-agent");
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\nexec \"{}\" run \"{}\" \"$@\"\n",
                bun(),
                SIDECAR_MAIN
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        Sidecar { dir }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("mx-agent")
    }
}

fn env_vars(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut v = vec![(
        "MULTIPLEX_INTERNAL_AGENT_TEST_HOOKS".to_owned(),
        "1".to_owned(),
    )];
    v.extend(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    v
}

fn texts(items: &[ChatItem]) -> Vec<String> {
    TestEnv::assistant_texts(items)
}

fn tool_names(items: &[ChatItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match serde_json::to_value(i).ok()? {
            v if v["kind"] == "tool" => v["name"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect()
}

fn fake_runs(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn argv_of(run: &Value) -> Vec<String> {
    run["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect()
}

fn flag(argv: &[String], name: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == name)
        .and_then(|i| argv.get(i + 1).cloned())
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_chat_end_to_end() {
    let sidecar = Sidecar::new();
    let log = sidecar.dir.path().join("fake-codex.log");
    let mut env = TestEnv::start_with(
        common::SCRIPT,
        env_vars(&[
            ("MX_AGENT_PATH", sidecar.path().to_str().unwrap()),
            ("MX_FAKE_CODEX_LOG", log.to_str().unwrap()),
        ]),
    )
    .await;
    for f in [
        "harnesses",
        "orgMcp",
        "agentConfigSync",
        "artifactTemplateTool",
    ] {
        assert!(
            env.hello.features.iter().any(|x| x == f),
            "{f}: {:?}",
            env.hello.features
        );
    }
    env.call(
        "settings.update",
        json!({"codexExecutablePath": FAKE_CODEX}),
    )
    .await;

    // Flag off: listed with its version, but unavailable.
    let h = env.call("agent.harnesses", json!({})).await;
    let codex = &h["harnesses"][1];
    assert_eq!(h["harnesses"][0]["id"], "claude");
    assert_eq!(codex["id"], "codex");
    assert_eq!(codex["available"], false, "{h}");
    assert_eq!(codex["version"], "0.0.0-fake", "{h}");
    assert_eq!(codex["experimental"], true);
    assert!(
        codex["reason"].as_str().unwrap().contains("Experimental"),
        "{h}"
    );
    assert_eq!(codex["models"][0]["id"], "default");

    let (ws, claude) = env.ready_session().await;
    let e = env
        .call_err(
            "session.create",
            json!({"workspaceId": ws.id, "agent": "codex"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("harnessUnavailable"), "{e:?}");

    env.call("settings.update", json!({"experimental": ["codexAgent"]}))
        .await;
    // A Claude default model and a Claude chat on "sonnet" must never reach
    // Codex as `-m`.
    env.call("settings.update", json!({"defaultModel": "opus"}))
        .await;
    env.call(
        "session.setConfig",
        json!({"sessionId": claude, "model": "sonnet"}),
    )
    .await;
    let h = env.call("agent.harnesses", json!({})).await;
    assert_eq!(h["harnesses"][1]["available"], true, "{h}");
    assert_eq!(h["harnesses"][1]["path"], FAKE_CODEX);

    // A Codex chat next to the Claude one.
    let s = env
        .call(
            "session.create",
            json!({"workspaceId": ws.id, "agent": "codex"}),
        )
        .await;
    assert_eq!(s["agent"], "codex", "{s}");
    let sid = s["id"].as_str().unwrap().to_owned();
    env.send(&sid, "hello codex", None).await;
    env.wait_turns(&sid, 1).await;
    let items = env.items(&sid).await;
    assert!(
        texts(&items)
            .iter()
            // The first message carries Multiplex's worktree instructions.
            .any(|t| t.starts_with("Codex heard: ") && t.ends_with("\n\nhello codex")),
        "{:?}",
        texts(&items)
    );
    let thread = env
        .session(&sid)
        .await
        .sdk_session_id
        .expect("the thread id");
    let first = argv_of(&fake_runs(&log)[0]);
    assert_eq!(
        flag(&first, "--sandbox").as_deref(),
        Some("workspace-write")
    );
    assert_eq!(flag(&first, "--cd").as_deref(), Some(ws.path.as_str()));
    assert_eq!(first.last().map(String::as_str), Some("-"));
    assert_eq!(s["model"], Value::Null, "no Claude model inherited: {s}");
    assert!(!first.contains(&"-m".to_owned()), "{first:?}");
    // Codex has no `multiplex` server or skills: its guidance names none.
    let dev = first
        .iter()
        .find(|a| a.starts_with("developer_instructions="))
        .expect("developer instructions");
    assert!(dev.contains("MULTIPLEX_PORT"), "{dev}");
    for absent in [
        "multiplex` MCP server",
        "GetWorkspaceDiff",
        "skill",
        "Browser",
    ] {
        assert!(!dev.contains(absent), "{absent}: {dev}");
    }
    let extras = env
        .call("agent.internalSessionExtras", json!({"sessionId": sid}))
        .await;
    assert_eq!(extras["tools"], json!([]), "{extras}");

    // Codex can't drop later turns: rewind and fork-at-turn are refused.
    let turns = env.turns(&sid).await;
    let ChatItem::Turn { id: turn1, .. } = turns[0].clone() else {
        panic!("a turn row")
    };
    let e = env
        .call_err(
            "session.rollback",
            json!({"sessionId": sid, "turnId": turn1, "restoreFiles": false}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("harnessCantRollback"), "{e:?}");
    let e = env
        .call_err(
            "session.fork",
            json!({"sessionId": sid, "turnId": turn1, "target": "tab"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("harnessCantRollback"), "{e:?}");
    let h = env.call("agent.harnesses", json!({})).await;
    assert_eq!(h["harnesses"][0]["supportsRollback"], true, "{h}");
    assert_eq!(h["harnesses"][1]["supportsRollback"], false, "{h}");

    // A tighter sandbox reaches the open chat from its next turn.
    env.call("settings.update", json!({"codexSandbox": "readOnly"}))
        .await;
    tokio::time::sleep(Duration::from_millis(4500)).await;
    env.send(&sid, "sandboxed now?", None).await;
    env.wait_turns(&sid, 2).await;
    let runs = fake_runs(&log);
    let last = argv_of(runs.last().unwrap());
    assert_eq!(
        flag(&last, "--sandbox").as_deref(),
        Some("read-only"),
        "{last:?}"
    );
    assert!(
        last.windows(2).any(|w| w[0] == "resume" && w[1] == thread),
        "{last:?}"
    );
    env.call("settings.update", json!({"codexSandbox": "workspaceWrite"}))
        .await;
    tokio::time::sleep(Duration::from_millis(4500)).await;

    // Tools become ordinary tool rows.
    env.send(&sid, "[scenario:command] list files", None).await;
    env.wait_turns(&sid, 3).await;
    assert!(
        tool_names(&env.items(&sid).await)
            .iter()
            .any(|n| n == "Bash")
    );

    // Interrupt a long command.
    env.send(&sid, "[scenario:slow] wait", None).await;
    env.wait_status(&sid, SessionStatus::Working).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    env.call("session.interrupt", json!({"sessionId": sid}))
        .await;
    env.wait_turns(&sid, 4).await;
    assert_eq!(env.session(&sid).await.status, SessionStatus::Idle);

    // Plan mode runs the next turn read-only, on the same thread.
    env.call(
        "session.setConfig",
        json!({"sessionId": sid, "permissionMode": "plan"}),
    )
    .await;
    env.send(&sid, "[scenario:resume] again", None).await;
    env.wait_turns(&sid, 5).await;
    let want = format!("Resumed {thread} (resume): [scenario:resume] again");
    assert!(
        texts(&env.items(&sid).await).contains(&want),
        "{:?}",
        texts(&env.items(&sid).await)
    );
    let last = argv_of(fake_runs(&log).last().unwrap());
    assert_eq!(flag(&last, "--sandbox").as_deref(), Some("read-only"));
    assert!(
        last.windows(2).any(|w| w[0] == "resume" && w[1] == thread),
        "{last:?}"
    );

    // After a daemon restart the chat resumes the same thread.
    env.restart_graceful().await;
    env.send(&sid, "[scenario:resume] after restart", None)
        .await;
    env.wait_turns(&sid, 6).await;
    let want = format!("Resumed {thread} (resume): [scenario:resume] after restart");
    assert!(texts(&env.items(&sid).await).contains(&want));

    // workspace.create {agent} starts its first chat on Codex.
    let repo = env.repo_id().await;
    let w2 = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "agent": "codex", "task": "start here"}),
        )
        .await;
    let wid = w2["id"].as_str().unwrap().to_owned();
    let first = env
        .until("the first chat", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    assert_eq!(env.session(&first).await.agent.as_str(), "codex");
    env.wait_turns(&first, 1).await;
    // defaultModel "opus" is Claude's: no `-m` for the new Codex chat.
    let run = argv_of(fake_runs(&log).last().unwrap());
    assert!(!run.contains(&"-m".to_owned()), "{run:?}");
    assert!(
        texts(&env.items(&first).await)
            .iter()
            .any(|t| t.starts_with("Codex heard: ") && t.ends_with("start here"))
    );

    // A Codex path that can't run: refused everywhere.
    env.call(
        "settings.update",
        json!({"codexExecutablePath": "/nonexistent/multiplex-test/codex"}),
    )
    .await;
    let e = env
        .call_err(
            "session.create",
            json!({"workspaceId": ws.id, "agent": "codex"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("harnessUnavailable"));
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "agent": "codex"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("harnessUnavailable"));
    let h = env.call("agent.harnesses", json!({})).await;
    assert_eq!(h["harnesses"][1]["available"], false);
    assert!(
        h["harnesses"][1]["reason"]
            .as_str()
            .unwrap()
            .contains("can't be run")
    );
}

// ---- Codex images and personality --------------------------------------------------------

/// A 1×1 PNG.
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

#[tokio::test(flavor = "multi_thread")]
async fn codex_images_and_personality() {
    let sidecar = Sidecar::new();
    let log = sidecar.dir.path().join("fake-codex.log");
    let env = TestEnv::start_with(
        common::SCRIPT,
        env_vars(&[
            ("MX_AGENT_PATH", sidecar.path().to_str().unwrap()),
            ("MX_FAKE_CODEX_LOG", log.to_str().unwrap()),
        ]),
    )
    .await;
    env.call(
        "settings.update",
        json!({"codexExecutablePath": FAKE_CODEX, "experimental": ["codexAgent"]}),
    )
    .await;
    // The personality of new Codex chats: none until chosen.
    let h = env.call("agent.harnesses", json!({})).await;
    assert_eq!(h["harnesses"][1].get("personality"), None, "{h}");
    env.call(
        "agent.setCodexPersonality",
        json!({"personality": "friendly"}),
    )
    .await;
    let h = env.call("agent.harnesses", json!({})).await;
    assert_eq!(h["harnesses"][1]["personality"], "friendly", "{h}");
    let e = env
        .call_err(
            "agent.setCodexPersonality",
            json!({"personality": "grumpy"}),
        )
        .await;
    assert_eq!(e.code, -32602, "{e:?}");

    let (ws, _claude) = env.ready_session().await;
    let s = env
        .call(
            "session.create",
            json!({"workspaceId": ws.id, "agent": "codex"}),
        )
        .await;
    let sid = s["id"].as_str().unwrap().to_owned();

    // A pasted image reaches Codex as an --image file.
    let a = env
        .call(
            "workspace.addAttachment",
            json!({"id": ws.id, "name": "shot.png", "source": {"kind": "data", "dataB64": PNG_B64, "mime": "image/png"}}),
        )
        .await;
    let rel = a["path"].as_str().unwrap().to_owned();
    env.call(
        "session.send",
        json!({"sessionId": sid, "text": "what is this?", "clientMessageId": mxd::new_id(), "attachments": [rel]}),
    )
    .await;
    env.wait_turns(&sid, 1).await;
    let runs = fake_runs(&log);
    let run = runs.last().unwrap();
    let abs = Path::new(&ws.path).join(&rel);
    let argv = argv_of(run);
    assert!(
        argv.contains(&format!("--image={}", abs.display())),
        "{argv:?}"
    );
    assert!(run["images"][0]["size"].as_i64().unwrap() > 0, "{run}");
    assert!(
        argv.contains(&"personality=\"friendly\"".to_owned()),
        "{argv:?}"
    );
    let n_runs = runs.len();

    // `/personality` is answered without a Codex run and saved for new chats.
    env.send(&sid, "/personality pragmatic", None).await;
    env.wait_turns(&sid, 2).await;
    assert_eq!(fake_runs(&log).len(), n_runs);
    assert!(
        texts(&env.items(&sid).await)
            .iter()
            .any(|t| t.starts_with("Personality set to Pragmatic") && t.contains("new Codex chats")),
        "{:?}",
        texts(&env.items(&sid).await)
    );
    let h = env.call("agent.harnesses", json!({})).await;
    assert_eq!(h["harnesses"][1]["personality"], "pragmatic", "{h}");
    env.send(&sid, "and now?", None).await;
    env.wait_turns(&sid, 3).await;
    let argv = argv_of(fake_runs(&log).last().unwrap());
    assert!(
        argv.contains(&"personality=\"pragmatic\"".to_owned()),
        "{argv:?}"
    );
    assert!(!argv.iter().any(|a| a.starts_with("--image")), "{argv:?}");
    let cmds = env.call("workspace.commands", json!({"id": ws.id})).await;
    assert!(
        cmds["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "personality"),
        "{cmds}"
    );

    // `null` goes back to Codex's default.
    env.call("agent.setCodexPersonality", json!({"personality": null}))
        .await;
    let h = env.call("agent.harnesses", json!({})).await;
    assert_eq!(h["harnesses"][1].get("personality"), None, "{h}");
}

// ---- config sync ---------------------------------------------------------------------

fn write(p: &Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

async fn wait_job(env: &TestEnv, id: &str) -> Value {
    env.until("the sync job", || async {
        let jobs = env.call("job.list", json!({"includeFinished": true})).await;
        jobs["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == id && j["state"] != "running")
            .cloned()
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_configs_on_a_fixture_home() {
    let home = tempfile::tempdir().unwrap();
    let h = std::fs::canonicalize(home.path()).unwrap();
    write(
        &h.join(".claude.json"),
        r#"{"numStartups": 3, "mcpServers": {
            "linear": {"type": "http", "url": "https://mcp.linear.app/mcp", "headers": {"Authorization": "Bearer ${LINEAR_TOKEN}"}},
            "local": {"command": "npx", "args": ["-y", "tool"], "env": {"MODE": "x"}},
            "old": {"type": "sse", "url": "https://old.example/sse"}
        }, "projects": {"/x": {"allowedTools": []}}}"#,
    );
    write(
        &h.join(".codex/config.toml"),
        "# my codex config\nmodel = \"gpt-x\"\n\n[mcp_servers.docs]\nurl = \"https://docs.example/mcp\" # keep me\n\n[mcp_servers.local]\ncommand = \"npx\"\nargs = [\"-y\", \"old-tool\"]\n",
    );
    write(
        &h.join(".claude/skills/review/SKILL.md"),
        "---\nname: review\n---\nReview it.\n",
    );
    write(&h.join(".claude/skills/review/notes/extra.md"), "more\n");
    write(&h.join(".claude/commands/ship.md"), "Ship it.\n");
    let env = TestEnv::start_with(
        common::SCRIPT,
        env_vars(&[("HOME", h.to_str().unwrap()), ("CODEX_HOME", "")]),
    )
    .await;

    // Dry run: nothing is written.
    let before = std::fs::read_to_string(h.join(".codex/config.toml")).unwrap();
    let r = env
        .call(
            "agent.syncConfigs",
            json!({"from": "claude", "items": ["mcp", "skills", "commands"], "dryRun": true}),
        )
        .await;
    let changes: Vec<(String, String, String)> = r["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["item"].as_str().unwrap().to_owned(),
                c["name"].as_str().unwrap().to_owned(),
                c["action"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let s = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
    assert_eq!(
        changes,
        vec![
            s("mcp", "linear", "add"),
            s("mcp", "local", "update"),
            s("mcp", "old", "skip"),
            s("skills", "review", "add"),
            s("commands", "ship", "add"),
        ],
        "{r}"
    );
    assert_eq!(
        std::fs::read_to_string(h.join(".codex/config.toml")).unwrap(),
        before
    );

    // The real run is a job.
    let job = env
        .call(
            "agent.syncConfigs",
            json!({"from": "claude", "items": ["mcp", "skills", "commands"], "dryRun": false}),
        )
        .await;
    assert_eq!(job["kind"], "agentConfigSync", "{job}");
    let done = wait_job(&env, job["id"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["result"]["changes"].as_array().unwrap().len(), 5);
    let toml = std::fs::read_to_string(h.join(".codex/config.toml")).unwrap();
    assert!(
        toml.starts_with("# my codex config\nmodel = \"gpt-x\"\n"),
        "{toml}"
    );
    assert!(
        toml.contains("url = \"https://docs.example/mcp\" # keep me"),
        "{toml}"
    );
    assert!(toml.contains("[mcp_servers.linear]\nurl = \"https://mcp.linear.app/mcp\"\nbearer_token_env_var = \"LINEAR_TOKEN\"\n"), "{toml}");
    assert!(toml.contains("args = [\"-y\", \"tool\"]"), "{toml}");
    assert!(!toml.contains("old-tool"), "{toml}");
    assert!(!toml.contains("old.example"), "{toml}");
    assert_eq!(
        std::fs::read_to_string(h.join(".codex/skills/review/notes/extra.md")).unwrap(),
        "more\n"
    );
    assert_eq!(
        std::fs::read_to_string(h.join(".codex/prompts/ship.md")).unwrap(),
        "Ship it.\n"
    );

    // Again: everything is the same now.
    let r = env
        .call(
            "agent.syncConfigs",
            json!({"from": "claude", "items": ["mcp", "skills", "commands"], "dryRun": true}),
        )
        .await;
    let actions: Vec<&str> = r["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, vec!["skip"; 5], "{r}");

    // The other way: Codex's docs server reaches ~/.claude.json, whose other
    // keys stay, in order.
    let job = env
        .call(
            "agent.syncConfigs",
            json!({"from": "codex", "items": ["mcp"], "dryRun": false}),
        )
        .await;
    let done = wait_job(&env, job["id"].as_str().unwrap()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let raw = std::fs::read_to_string(h.join(".claude.json")).unwrap();
    let doc: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        doc["mcpServers"]["docs"],
        json!({"type": "http", "url": "https://docs.example/mcp"})
    );
    assert_eq!(doc["numStartups"], 3);
    assert!(raw.find("numStartups").unwrap() < raw.find("mcpServers").unwrap());
    assert!(raw.find("mcpServers").unwrap() < raw.find("projects").unwrap());

    // Errors.
    let e = env
        .call_err(
            "agent.syncConfigs",
            json!({"from": "claude", "items": ["agents"], "dryRun": true}),
        )
        .await;
    assert_eq!(e.code, -32602, "{e:?}");
    std::fs::remove_file(h.join(".codex/config.toml")).unwrap();
    let e = env
        .call_err(
            "agent.syncConfigs",
            json!({"from": "codex", "items": ["mcp"], "dryRun": true}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("configMissing"), "{e:?}");
}

// ---- org MCP servers and templates ----------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn org_mcp_servers_and_templates() {
    let env = TestEnv::start_with(common::SCRIPT, env_vars(&[])).await;
    let (_ws, sid) = env.ready_session().await;
    // A local server that shadows one org server.
    env.call(
        "mcp.add",
        json!({"name": "Docs", "url": "https://local-docs.example/mcp", "auth": "none"}),
    )
    .await;
    env.call(
        "agent.internalSeedOrg",
        json!({"orgId": "org1",
               "mcp": [
                 {"id": "s1", "orgId": "org1", "name": "search", "url": "https://search.example/mcp", "transport": "http", "auth": "none", "updatedAt": 1},
                 {"id": "s2", "orgId": "org1", "name": "docs", "url": "https://docs.example/mcp", "transport": "http", "auth": "none", "updatedAt": 1},
                 {"id": "s3", "orgId": "org1", "name": "linear", "url": "https://linear.example/mcp", "transport": "http", "auth": "oauth", "updatedAt": 1}
               ],
               "templates": [
                 {"id": "t1", "orgId": "org1", "name": "Status report", "description": "A weekly status page", "updatedAt": 1}
               ]}),
    )
    .await;

    let list = env.call("mcp.list", json!({})).await;
    let servers = list["servers"].as_array().unwrap();
    let by_id = |id: &str| servers.iter().find(|s| s["id"] == id).cloned().unwrap();
    assert_eq!(servers.len(), 4, "{list}");
    let search = by_id("org:s1");
    assert_eq!(search["scope"], "org");
    assert_eq!(search["source"], "org");
    assert_eq!(search["orgId"], "org1");
    assert_eq!(search["enabled"], true);
    assert_eq!(by_id("org:s2")["shadowed"], true);
    assert_eq!(by_id("org:s3")["status"], "needsAuth");

    // Enabled, unshadowed org servers reach the session; OAuth ones wait
    // for the user's sign-in.
    let x = env
        .call("agent.internalSessionExtras", json!({"sessionId": sid}))
        .await;
    let names: Vec<&str> = x["mcpServers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["Docs", "search"], "{x}");

    // Per-user off switch; nothing else is editable.
    let s = env
        .call("mcp.update", json!({"id": "org:s1", "enabled": false}))
        .await;
    assert_eq!(s["enabled"], false);
    let x = env
        .call("agent.internalSessionExtras", json!({"sessionId": sid}))
        .await;
    assert_eq!(x["mcpServers"], json!(["Docs"]));
    let e = env
        .call_err(
            "mcp.update",
            json!({"id": "org:s1", "url": "https://evil.example"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("orgServer"));
    let e = env.call_err("mcp.remove", json!({"id": "org:s1"})).await;
    assert_eq!(kind(&e).as_deref(), Some("orgServer"));
    let e = env
        .call_err("mcp.update", json!({"id": "org:nope", "enabled": true}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
    let e = env
        .call_err(
            "mcp.add",
            json!({"name": "x", "url": "https://x.example", "auth": "none", "scope": "org"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("orgServer"));
    env.call("mcp.update", json!({"id": "org:s1", "enabled": true}))
        .await;

    // Enterprise privacy: no managed servers at all (M3 rule).
    env.call("settings.update", json!({"enterprisePrivacy": true}))
        .await;
    let x = env
        .call("agent.internalSessionExtras", json!({"sessionId": sid}))
        .await;
    assert_eq!(x["mcpServers"], json!([]));
    env.call("settings.update", json!({"enterprisePrivacy": false}))
        .await;

    // Templates: listed in the guidance with the tool, only with artifacts on.
    let prompt = x["systemPromptAppend"].as_str().unwrap();
    assert!(
        prompt.contains("- Status report (id t1): A weekly status page"),
        "{prompt}"
    );
    assert!(
        x["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "GetArtifactTemplate")
    );
    let r = env
        .call(
            "agent.internalToolCall",
            json!({"sessionId": sid, "tool": "GetArtifactTemplate", "input": {"id": "nope"}}),
        )
        .await;
    assert_eq!(r["isError"], true);
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("No template nope")
    );
    // Without a reachable cloud the tool says why it couldn't fetch the
    // HTML (the round trip is `artifact_template_html_from_the_cloud`).
    let r = env
        .call(
            "agent.internalToolCall",
            json!({"sessionId": sid, "tool": "GetArtifactTemplate", "input": {"id": "t1"}}),
        )
        .await;
    let text = r["content"][0]["text"].as_str().unwrap();
    assert_eq!(r["isError"], true, "{r}");
    assert!(
        text.starts_with("Couldn't get the template “Status report”"),
        "{r}"
    );
    env.call("settings.update", json!({"artifactsEnabled": false}))
        .await;
    let x = env
        .call("agent.internalSessionExtras", json!({"sessionId": sid}))
        .await;
    assert!(
        !x["systemPromptAppend"]
            .as_str()
            .unwrap()
            .contains("Status report")
    );
    assert!(
        !x["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "GetArtifactTemplate")
    );
}

// ---- browser tools ---------------------------------------------------------------------

async fn fake_app(env: &TestEnv) -> Arc<Client> {
    let (c, _) = Client::connect_hello(&env.data.join("multiplexd.sock"), ClientKind::App, "app")
        .await
        .expect("fake app connects");
    c.call_value("subscribe", json!({"topics": ["browser"]}))
        .await
        .expect("subscribe browser");
    Arc::new(c)
}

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

#[tokio::test(flavor = "multi_thread")]
async fn browser_tools_are_offered_gated_and_answered() {
    let env = TestEnv::start_with(common::SCRIPT, env_vars(&[])).await;
    assert!(
        env.hello.features.iter().any(|f| f == "browserTools"),
        "{:?}",
        env.hello.features
    );
    let (_ws, sid) = env.ready_session().await;
    let tools = |x: &Value| -> Vec<String> {
        x["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| {
                t.as_str()
                    .filter(|t| t.starts_with("Browser"))
                    .map(str::to_owned)
            })
            .collect()
    };
    let extras = || env.call("agent.internalSessionExtras", json!({"sessionId": sid}));

    // Off by default; on without an app: still not offered.
    assert!(tools(&extras().await).is_empty());
    env.call("settings.update", json!({"allowAgentsUsePreviews": true}))
        .await;
    assert!(tools(&extras().await).is_empty());

    // With an app that can drive previews: all eleven, and the paragraph.
    let app = fake_app(&env).await;
    let x = extras().await;
    assert_eq!(tools(&x).len(), 11, "{x}");
    assert!(
        x["systemPromptAppend"]
            .as_str()
            .unwrap()
            .contains("BrowserSnapshot")
    );

    // A snapshot reaches the app and its text the agent.
    let a = app.clone();
    let answer = tokio::spawn(async move {
        let call = next_call(&a).await;
        assert_eq!(call.action.as_str(), "snapshot");
        a.call_value(
            "browser.respond",
            json!({"callId": call.call_id, "ok": true, "text": "- button \"Sign in\" [ref=e1]"}),
        )
        .await
        .unwrap();
        let call = next_call(&a).await;
        assert_eq!(call.action.as_str(), "screenshot");
        a.call_value(
            "browser.respond",
            json!({"callId": call.call_id, "ok": true, "imageB64": "iVBORw0KGgo=", "mimeType": "image/png"}),
        )
        .await
        .unwrap();
    });
    let call = |tool: &str, input: Value| {
        env.call(
            "agent.internalToolCall",
            json!({"sessionId": sid, "tool": format!("mcp__multiplex__{tool}"), "input": input}),
        )
    };
    let r = call("BrowserSnapshot", json!({})).await;
    assert_eq!(r["isError"], Value::Null, "{r}");
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[ref=e1]"),
        "{r}"
    );
    let r = call("BrowserScreenshot", json!({})).await;
    let image = r["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["type"] == "image")
        .cloned()
        .unwrap_or_else(|| panic!("no image in {r}"));
    assert_eq!(image["mimeType"], "image/png");
    assert_eq!(image["data"], "iVBORw0KGgo=");
    answer.await.unwrap();

    // Plan mode: the acting tools are refused before they reach the app.
    env.call(
        "session.setConfig",
        json!({"sessionId": sid, "permissionMode": "plan"}),
    )
    .await;
    let r = call("BrowserClick", json!({"ref": "e1"})).await;
    assert_eq!(r["isError"], true);
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("plan mode"),
        "{r}"
    );

    // The setting off again: refused, and no longer offered.
    env.call("settings.update", json!({"allowAgentsUsePreviews": false}))
        .await;
    let r = call("BrowserTabs", json!({})).await;
    assert_eq!(r["isError"], true);
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Allow agents to use previews")
    );
    assert!(tools(&extras().await).is_empty());
    drop(app);
}

// ---- GetArtifactTemplate through a fake cloud -----------------------------------------

const TEMPLATE_HTML: &str = "<!doctype html><title>Status</title><h1>Weekly status</h1>";

/// A minimal cloud: sign-in, `/v1/me` with one team org (`org-1`) and its
/// content, where template `t1` has [`TEMPLATE_HTML`].
async fn template_cloud() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 16384];
                let head = loop {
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
                        break head;
                    }
                };
                let first = head.lines().next().unwrap_or("").to_owned();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");
                let template = json!({"id": "t1", "orgId": "org-1", "name": "Status report",
                                      "description": "A weekly status page", "updatedAt": 1});
                let (status, body) = match (method, path) {
                    ("POST", "/v1/auth/token" | "/v1/auth/refresh") => (
                        200,
                        json!({"accessToken": "access-1", "refreshToken": "mxr_refresh_token_1",
                               "expiresIn": 900, "tokenType": "Bearer",
                               "user": {"id": "user-1", "login": "octo", "name": "Octo", "avatarUrl": null},
                               "deviceId": "device-1"}),
                    ),
                    ("GET", "/v1/me") => (
                        200,
                        json!({"user": {"id": "user-1", "login": "octo", "name": "Octo", "avatarUrl": null},
                               "orgs": [{"id": "user-1", "name": "octo", "kind": "personal", "plan": "free", "role": "owner"},
                                        {"id": "org-1", "name": "Acme", "kind": "team", "plan": "team", "role": "member"}],
                               "devices": []}),
                    ),
                    ("POST", "/v1/sync/push") => (200, json!({"accepted": 0, "revision": 1})),
                    ("GET", "/v1/sync/pull") => {
                        (200, json!({"changes": [], "revision": 0, "hasMore": false}))
                    }
                    ("GET", "/v1/orgs/org-1/settings") => {
                        (200, json!({"managed": {}, "prompts": {}, "updatedAt": 0}))
                    }
                    ("GET", "/v1/orgs/org-1/mcp-servers") => (200, json!({"servers": []})),
                    ("GET", "/v1/orgs/org-1/snippets") => (200, json!({"snippets": []})),
                    ("GET", "/v1/orgs/org-1/templates") => (200, json!({"templates": [template]})),
                    ("GET", "/v1/orgs/org-1/templates/t1") => {
                        let mut t = template.clone();
                        t["html"] = json!(TEMPLATE_HTML);
                        (200, t)
                    }
                    _ => (
                        404,
                        json!({"error": {"code": "NOT_FOUND", "message": "not here"}}),
                    ),
                };
                let body = body.to_string();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn artifact_template_html_from_the_cloud() {
    let cloud = template_cloud().await;
    let env = TestEnv::start_with(
        common::SCRIPT,
        env_vars(&[("MULTIPLEX_API_URL", cloud.as_str())]),
    )
    .await;
    let start = env.call("account.signInStart", json!({})).await;
    let state = url::Url::parse(start["url"].as_str().unwrap())
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    env.call(
        "account.signInComplete",
        json!({"callbackUrl": format!("multiplex://auth/callback?code=code-0123456789abcdef&state={state}")}),
    )
    .await;
    let (_ws, sid) = env.ready_session().await;
    env.call(
        "agent.internalSeedOrg",
        json!({"orgId": "org-1",
               "templates": [{"id": "t1", "orgId": "org-1", "name": "Status report",
                              "description": "A weekly status page", "updatedAt": 1}]}),
    )
    .await;
    env.call("settings.update", json!({"artifactsEnabled": true}))
        .await;
    let x = env
        .until("the template in the guidance", || async {
            let x = env
                .call("agent.internalSessionExtras", json!({"sessionId": sid}))
                .await;
            x["systemPromptAppend"]
                .as_str()
                .unwrap_or("")
                .contains("- Status report (id t1)")
                .then_some(x)
        })
        .await;
    assert!(
        x["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "GetArtifactTemplate"),
        "{x}"
    );
    let r = env
        .call(
            "agent.internalToolCall",
            json!({"sessionId": sid, "tool": "GetArtifactTemplate", "input": {"id": "t1"}}),
        )
        .await;
    assert_ne!(r["isError"], true, "{r}");
    assert_eq!(r["content"][0]["text"], TEMPLATE_HTML, "{r}");
}
