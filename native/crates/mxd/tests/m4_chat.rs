//! M4 chat (protocols §6.3, §6.4.3): fork to a workspace with the
//! conversation (and the summary fallback), the `forked` row, live
//! compaction, multi-repo checkpoints, org snippets and prompts, and the
//! managed permission-mode clamp. A real multiplexd on a temp data dir with
//! the scripted sidecar; the fake's start and prompt logs show what the
//! agent was asked.

mod common;

use std::path::{Path, PathBuf};

use common::{TestEnv, git, make_repo};
use mx_proto::m3::transcript::SystemEvent;
use mx_proto::{ChatItem, SessionStatus, WorkspaceState};
use serde_json::{Value, json};

const SCRIPT: &str = r##"{
  "complete": "Scripted summary",
  "turns": [
    {"match": "t:plain", "steps": [
      {"assistant": "Hello from the agent."},
      {"result": {"costUsd": 0.01}}
    ]},
    {"match": "t:slow", "steps": [
      {"assistant": "Starting a slow task."},
      {"sleep": 1500},
      {"assistant": "Slow task done."}
    ]},
    {"match": "t:compact", "steps": [
      {"assistant": "Compacting now."},
      {"emit": {"type": "system", "subtype": "status", "status": "compacting"}},
      {"sleep": 1200},
      {"emit": {"type": "system", "subtype": "compact_boundary", "compact_metadata": {"trigger": "auto", "pre_tokens": 1000}}},
      {"sleep": 2000},
      {"assistant": "Done."}
    ]},
    {"match": "t:stuck", "steps": [
      {"emit": {"type": "system", "subtype": "status", "status": "compacting"}},
      {"sleep": 900},
      {"assistant": "No boundary came."}
    ]},
    {"match": "t:plan", "steps": [
      {"tool": {"name": "ExitPlanMode", "input": {"plan": "# Tidy up\n\n1. Edit the file"},
        "ifAllowed": [{"assistant": "Implementing the plan."}],
        "ifDenied": [{"assistant": "Plan dropped."}]}}
    ]},
    {"match": "t:hang", "steps": [
      {"emit": {"type": "system", "subtype": "status", "status": "compacting"}},
      {"sleep": 30000}
    ]}
  ],
  "fallback": {"steps": [{"assistant": "OK"}]}
}"##;

/// Where the fake writes what it was asked, and the agent's config folder.
struct Logs {
    _dir: tempfile::TempDir,
    claude: PathBuf,
    starts: PathBuf,
    prompts: PathBuf,
}

impl Logs {
    fn new() -> Logs {
        let dir = tempfile::Builder::new()
            .prefix("mxchat")
            .tempdir_in("/tmp")
            .unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        Logs {
            claude: base.join("claude"),
            starts: base.join("starts.jsonl"),
            prompts: base.join("prompts.jsonl"),
            _dir: dir,
        }
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            (
                "CLAUDE_CONFIG_DIR".into(),
                self.claude.to_string_lossy().into(),
            ),
            (
                "MX_AGENT_START_LOG".into(),
                self.starts.to_string_lossy().into(),
            ),
            (
                "MX_AGENT_PROMPT_LOG".into(),
                self.prompts.to_string_lossy().into(),
            ),
        ]
    }

    fn lines(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn starts(&self) -> Vec<Value> {
        Self::lines(&self.starts)
    }

    fn prompts(&self) -> Vec<String> {
        Self::lines(&self.prompts)
            .into_iter()
            .filter_map(|v| v["text"].as_str().map(str::to_owned))
            .collect()
    }

    /// The agent's transcript file of a conversation in `cwd`.
    fn transcript(&self, cwd: &str, sdk: &str) -> PathBuf {
        let name: String = cwd
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        self.claude
            .join("projects")
            .join(name)
            .join(format!("{sdk}.jsonl"))
    }
}

async fn start(logs: &Logs) -> TestEnv {
    TestEnv::start_with(SCRIPT, logs.env()).await
}

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn turn_ids(items: &[ChatItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            ChatItem::Turn { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect()
}

fn forked_row(items: &[ChatItem]) -> Option<(String, Value)> {
    items.iter().find_map(|i| match i {
        ChatItem::System {
            event: SystemEvent::Forked,
            text,
            data,
            ..
        } => Some((text.clone(), data.clone().unwrap_or(Value::Null))),
        _ => None,
    })
}

// ---- L2 / L3: fork to a workspace with the conversation -------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn fork_to_workspace_carries_the_conversation() {
    let logs = Logs::new();
    let env = start(&logs).await;
    assert!(
        env.hello.features.iter().any(|f| f == "forkConversation"),
        "{:?}",
        env.hello.features
    );
    let (ws, a) = env.ready_session().await;
    env.call(
        "session.rename",
        json!({"sessionId": a, "title": "Login fix"}),
    )
    .await;
    env.send(&a, "t:plain one", None).await;
    env.wait_turns(&a, 1).await;
    env.send(&a, "t:plain two", None).await;
    let turns = turn_ids(&env.wait_turns(&a, 2).await);
    let first = turns[0].clone();
    let src = env.session(&a).await;
    let sdk = src.sdk_session_id.clone().expect("an SDK session");
    // The CLI's transcript of the source chat.
    let file = logs.transcript(&ws.path, &sdk);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        format!(
            "{{\"type\":\"user\",\"sessionId\":\"{sdk}\",\"cwd\":\"{}\",\"uuid\":\"u1\"}}\n\
             {{\"type\":\"assistant\",\"sessionId\":\"{sdk}\",\"cwd\":\"{}\",\"uuid\":\"a1\"}}\n",
            ws.path, ws.path
        ),
    )
    .unwrap();
    let events_before = env.items(&a).await;

    let r = env
        .call(
            "session.fork",
            json!({"sessionId": a, "turnId": first, "target": "workspace"}),
        )
        .await;
    assert!(r.get("fallback").is_none(), "{r}");
    let nw = r["workspace"]["id"].as_str().unwrap().to_owned();
    let w = env.workspace(&nw).await;
    let fid = w.active_session_id.clone().expect("a first chat");
    let forked = env.session(&fid).await;
    let from = forked.forked_from.clone().expect("forkedFrom");
    assert_eq!(
        (from.session_id.as_str(), from.turn_id.as_str()),
        (a.as_str(), first.as_str())
    );
    let new_sdk = forked
        .sdk_session_id
        .clone()
        .expect("the copied conversation's id");
    assert_ne!(new_sdk, sdk);
    assert_eq!(forked.title, "Login fix", "a titled chat keeps its title");

    // The copied transcript, moved to the new worktree.
    let copied = logs.transcript(&w.path, &new_sdk);
    let lines: Vec<Value> = std::fs::read_to_string(&copied)
        .unwrap_or_else(|e| panic!("{}: {e}", copied.display()))
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["sessionId"], new_sdk.as_str());
    assert_eq!(lines[0]["cwd"], w.path.as_str());

    // The forked row first, then the source's items through the fork turn.
    let items = env.items(&fid).await;
    let (text, data) = forked_row(&items).expect("a forked row");
    assert!(matches!(
        items[0],
        ChatItem::System {
            event: SystemEvent::Forked,
            ..
        }
    ));
    assert_eq!(text, "Forked from “Login fix”");
    assert_eq!(data["fromSessionId"], a.as_str());
    assert_eq!(data["fromWorkspaceId"], ws.id.as_str());
    assert_eq!(data["turnId"], first.as_str());
    assert_eq!(data["title"], "Login fix");
    let users: Vec<String> = items
        .iter()
        .filter_map(|i| match i {
            ChatItem::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(users, vec!["t:plain one".to_owned()]);
    let copied_turns = turn_ids(&items);
    assert_eq!(copied_turns.len(), 1);
    assert_ne!(copied_turns[0], first, "turn ids are rewritten");
    assert_eq!(
        TestEnv::assistant_texts(&items),
        vec!["Hello from the agent.".to_owned()]
    );
    // The source is untouched.
    assert_eq!(env.items(&a).await.len(), events_before.len());

    // The next message resumes the copy at the fork turn's last answer,
    // forking it, in the new worktree; the agent is told it moved.
    env.wait_ws_state(&nw, WorkspaceState::Ready).await;
    env.send(&fid, "t:plain continue", None).await;
    env.wait_turns(&fid, 2).await;
    let at = match events_before.iter().find_map(|i| match i {
        ChatItem::Assistant { id, .. } => Some(id.clone()),
        _ => None,
    }) {
        Some(id) => id,
        None => panic!("an assistant item"),
    };
    let start = logs
        .starts()
        .into_iter()
        .rev()
        .find(|s| s["cwd"] == w.path.as_str())
        .expect("a start in the new worktree");
    assert_eq!(start["resume"], new_sdk.as_str(), "{start}");
    assert_eq!(start["forkSession"], true, "{start}");
    // Item ids are `<uuid>:<block>`: the turn's answer is that uuid.
    let uuid = at.split(':').next().unwrap();
    assert_eq!(start["resumeSessionAt"], uuid, "{start}");
    let last_prompt = logs.prompts().pop().unwrap();
    assert!(last_prompt.contains(&w.path), "{last_prompt}");
    assert!(
        last_prompt.contains("forked from another workspace"),
        "{last_prompt}"
    );
    assert!(last_prompt.ends_with("t:plain continue"), "{last_prompt}");
    // The copied turn's diff reads the fork's own copies of the source's
    // checkpoints (they outlive the source chat).
    let d = env
        .call(
            "workspace.diffTurn",
            json!({"sessionId": fid, "turnId": copied_turns[0]}),
        )
        .await;
    assert!(d["files"].is_array(), "{d}");
    let refs = git(
        Path::new(&w.path),
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/multiplex/checkpoints/session-{fid}-fork-*"),
        ],
    );
    assert_eq!(refs.lines().count(), 2, "start and end copies: {refs}");

    // A rollback of the fork's own later turn doesn't repeat the note.
    env.send(&fid, "t:plain again", None).await;
    let own = turn_ids(&env.wait_turns(&fid, 3).await);
    env.call(
        "session.rollback",
        json!({"sessionId": fid, "turnId": own[2], "restoreFiles": false}),
    )
    .await;
    env.send(&fid, "t:plain after", None).await;
    env.until("the message after the rollback", || async {
        logs.prompts()
            .last()
            .filter(|p| p.ends_with("t:plain after"))
            .cloned()
    })
    .await;
    env.wait_turns(&fid, 3).await;
    let after = logs.prompts().pop().unwrap();
    assert!(
        !after.contains("forked from another workspace"),
        "the note went out once: {after}"
    );

    // Rolling back a copied turn with its files restores them in the fork
    // only: the fork stays on its own branch and the source branch (checked
    // out in the source worktree) doesn't move.
    let src_head = git(Path::new(&ws.path), &["rev-parse", &ws.branch]);
    env.call(
        "session.rollback",
        json!({"sessionId": fid, "turnId": copied_turns[0], "restoreFiles": true}),
    )
    .await;
    assert_eq!(
        git(Path::new(&w.path), &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        w.branch,
        "the fork keeps its branch"
    );
    assert_eq!(
        git(Path::new(&ws.path), &["rev-parse", &ws.branch]),
        src_head,
        "the source branch is untouched"
    );
    assert_eq!(
        git(Path::new(&ws.path), &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        ws.branch
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_falls_back_to_a_summary_without_the_transcript() {
    let logs = Logs::new();
    let env = start(&logs).await;
    let (_ws, a) = env.ready_session().await;
    env.send(&a, "t:plain one", None).await;
    let first = turn_ids(&env.wait_turns(&a, 1).await)[0].clone();
    // No transcript file under CLAUDE_CONFIG_DIR.
    let r = env
        .call(
            "session.fork",
            json!({"sessionId": a, "turnId": first, "target": "workspace"}),
        )
        .await;
    assert_eq!(r["fallback"], "summary", "{r}");
    let nw = r["workspace"]["id"].as_str().unwrap().to_owned();
    let w = env.workspace(&nw).await;
    let fid = w.active_session_id.clone().unwrap();
    // The summary goes out as the first message once the worktree is ready.
    env.wait_ws_state(&nw, WorkspaceState::Ready).await;
    env.wait_turns(&fid, 1).await;
    let items = env.items(&fid).await;
    assert!(forked_row(&items).is_some());
    let user = items
        .iter()
        .find_map(|i| match i {
            ChatItem::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap();
    assert!(user.contains("Scripted summary"), "{user}");

    // `mode: summary` asks for the summary even when a copy is possible.
    let r = env
        .call(
            "session.fork",
            json!({"sessionId": a, "turnId": first, "target": "workspace", "mode": "summary"}),
        )
        .await;
    assert_eq!(r["fallback"], "summary", "{r}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_to_tab_starts_with_the_forked_row() {
    let logs = Logs::new();
    let env = start(&logs).await;
    let (ws, a) = env.ready_session().await;
    env.send(&a, "t:plain one", None).await;
    let first = turn_ids(&env.wait_turns(&a, 1).await)[0].clone();
    let r = env
        .call(
            "session.fork",
            json!({"sessionId": a, "turnId": first, "target": "tab"}),
        )
        .await;
    let f = r["session"]["id"].as_str().unwrap().to_owned();
    let items = env.items(&f).await;
    assert_eq!(items.len(), 1, "{items:?}");
    let (text, data) = forked_row(&items).expect("the forked row");
    assert!(text.starts_with("Forked from “"), "{text}");
    assert_eq!(data["fromWorkspaceId"], ws.id.as_str());
    // No M3 info notice any more.
    assert!(!items.iter().any(|i| matches!(i, ChatItem::Notice { .. })));
    // A tab fork resumes in the same worktree: no "moved" note.
    env.send(&f, "t:plain next", None).await;
    env.wait_turns(&f, 1).await;
    let last = logs.prompts().pop().unwrap();
    assert!(!last.contains("forked from another workspace"), "{last}");
}

// ---- L4: compacting -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn compacting_is_live() {
    let logs = Logs::new();
    let mut env = start(&logs).await;
    assert!(env.hello.features.iter().any(|f| f == "compacting"));
    let (_ws, a) = env.ready_session().await;
    assert_eq!(env.session(&a).await.compacting, None);

    // Set by `status: compacting`, cleared by the boundary.
    env.send(&a, "t:compact", None).await;
    env.until("compacting", || async {
        (env.session(&a).await.compacting == Some(true)).then_some(())
    })
    .await;
    env.until("compaction over", || async {
        let s = env.session(&a).await;
        (s.compacting.is_none() && s.status == SessionStatus::Working).then_some(())
    })
    .await;
    env.wait_turns(&a, 1).await;

    // Cleared at the turn's end when no boundary comes.
    env.send(&a, "t:stuck", None).await;
    env.until("compacting", || async {
        (env.session(&a).await.compacting == Some(true)).then_some(())
    })
    .await;
    env.wait_turns(&a, 2).await;
    assert_eq!(env.session(&a).await.compacting, None);

    // A daemon that died mid-compaction starts with none.
    env.send(&a, "t:hang", None).await;
    env.until("compacting", || async {
        (env.session(&a).await.compacting == Some(true)).then_some(())
    })
    .await;
    env.restart().await;
    let s = env.session(&a).await;
    assert_eq!(s.compacting, None, "cleared at daemon start");
}

// ---- multi-repo checkpoints -----------------------------------------------------------

fn add_origin(base: &Path, repo: &Path, name: &str) {
    let origin = base.join(format!("{name}-origin.git"));
    git(
        base,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main"]);
    git(repo, &["fetch", "-q", "origin"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn turns_checkpoint_every_member_of_a_project() {
    let logs = Logs::new();
    let env = start(&logs).await;
    assert!(
        env.hello
            .features
            .iter()
            .any(|f| f == "multiRepoCheckpoints")
    );
    if !env.hello.features.iter().any(|f| f == "projects") {
        eprintln!("skipped: this daemon has no multi-repo projects yet (lifecycle)");
        return;
    }
    let api = env.repo_id().await;
    env.call("repo.update", json!({"id": api, "name": "api"}))
        .await;
    let web_path = env.base().join("repos").join("web");
    make_repo(&web_path);
    let web = env
        .call("repo.add", json!({"path": web_path.to_string_lossy()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    add_origin(&env.base(), &env.repo, "api");
    add_origin(&env.base(), &web_path, "web");
    let pid = env
        .call(
            "project.create",
            json!({"name": "Shop", "repoIds": [api, web]}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ws = env
        .call("workspace.create", json!({"projectId": pid}))
        .await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    let ready = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let members = ready.members.clone().expect("members");
    let (api_dir, web_dir) = (
        PathBuf::from(&members[0].path),
        PathBuf::from(&members[1].path),
    );
    let s = env
        .call("session.create", json!({"workspaceId": wid}))
        .await;
    let sid = s["id"].as_str().unwrap().to_owned();

    // A turn that edits both members while it runs.
    env.send(&sid, "t:slow edit", None).await;
    env.wait_status(&sid, SessionStatus::Working).await;
    std::fs::write(api_dir.join("README.md"), "# api\n\nedited\n").unwrap();
    std::fs::write(web_dir.join("notes.txt"), "new in web\n").unwrap();
    let items = env.wait_turns(&sid, 1).await;
    let (files, stats) = match &items[0] {
        ChatItem::Turn { files, stats, .. } => (files.clone().unwrap_or_default(), *stats),
        _ => unreachable!(),
    };
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let (ad, wd) = (members[0].dir.clone(), members[1].dir.clone());
    assert!(paths.contains(&format!("{ad}/README.md")), "{paths:?}");
    assert!(paths.contains(&format!("{wd}/notes.txt")), "{paths:?}");
    assert_eq!(stats.files, 2, "{stats:?}");
    let turn = turn_ids(&items)[0].clone();

    // Rolling back with files restores both members.
    env.wait_status(&sid, SessionStatus::Idle).await;
    env.call(
        "session.rollback",
        json!({"sessionId": sid, "turnId": turn, "restoreFiles": true}),
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(api_dir.join("README.md")).unwrap(),
        "# demo\n\noriginal line\n"
    );
    assert!(!web_dir.join("notes.txt").exists());
}

// ---- managed settings and org content -------------------------------------------------

/// Seeds the active org and its cached settings and snippets (the cache
/// format of cloud's refresh), with the daemon stopped.
async fn seed_org(env: &mut TestEnv, max_mode: Option<&str>) {
    env.kill();
    let store = mx_store::Store::open(env.data.join("multiplex.db")).unwrap();
    let mut managed = json!({});
    if let Some(m) = max_mode {
        managed["maxPermissionMode"] = json!(m);
    }
    store
        .write(move |w| {
            let patch: mx_proto::SettingsPatch = serde_json::from_value(json!({
                "activeOrgId": "org1",
                "prompts": {"general": "User rule."}
            }))
            .unwrap();
            w.update_settings(&patch)?;
            w.put_internal(
                "cache.org.org1.settings",
                &json!({"managed": managed, "prompts": {"general": "Org rule."}, "updatedAt": 1})
                    .to_string(),
            )?;
            w.put_internal(
                "cache.org.org1.snippets",
                &json!([{"id": "os1", "name": "Org review", "keyword": "review",
                         "body": "Review against the org checklist.", "createdAt": 1, "updatedAt": 1}])
                .to_string(),
            )
        })
        .unwrap();
    drop(store);
    env.restart().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn org_snippets_and_prompts() {
    let logs = Logs::new();
    let mut env = start(&logs).await;
    env.call("snippets.save", json!({"name": "Mine", "body": "my text"}))
        .await;
    seed_org(&mut env, None).await;

    let list = env.call("snippets.list", json!({})).await;
    let snippets = list["snippets"].as_array().unwrap();
    assert_eq!(snippets.len(), 2, "{list}");
    assert_eq!(snippets[0]["name"], "Mine");
    assert_eq!(snippets[1]["id"], "os1");
    assert_eq!(snippets[1]["source"], "org");
    assert_eq!(snippets[1]["orgId"], "org1");
    let e = env
        .call_err(
            "snippets.save",
            json!({"id": "os1", "name": "Mine now", "body": "x"}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("orgSnippet"));
    let e = env.call_err("snippets.delete", json!({"id": "os1"})).await;
    assert_eq!(kind(&e).as_deref(), Some("orgSnippet"));

    // First message: org → user → repo prompts.
    let rid = env.repo_id().await;
    env.call(
        "repo.update",
        json!({"id": rid, "settings": {"prompts": {"general": "Repo rule."}}}),
    )
    .await;
    let (_ws, a) = env.ready_session().await;
    env.send(&a, "t:plain hi", None).await;
    env.wait_turns(&a, 1).await;
    let first = logs.prompts().pop().unwrap();
    let (o, u, r) = (
        first.find("Org rule.").expect("org prompt"),
        first.find("User rule.").expect("user prompt"),
        first.find("Repo rule.").expect("repo prompt"),
    );
    assert!(o < u && u < r, "{first}");
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_mode_is_clamped_to_the_org_limit() {
    let logs = Logs::new();
    let mut env = start(&logs).await;
    seed_org(&mut env, Some("acceptEdits")).await;
    if !env.hello.features.iter().any(|f| f == "managedSettings") {
        eprintln!("skipped: managed settings are not live in this daemon yet (cloud)");
        return;
    }
    let (ws, a) = env.ready_session().await;
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": a, "permissionMode": "bypassPermissions"}),
        )
        .await;
    assert_eq!(s["permissionMode"], "acceptEdits", "{s}");
    let e = env
        .call_err(
            "session.setConfig",
            json!({"sessionId": a, "permissionMode": "bypassPermissions", "strict": true}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("managed"));
    let n = env
        .call(
            "session.create",
            json!({"workspaceId": ws.id, "permissionMode": "bypassPermissions"}),
        )
        .await;
    assert_eq!(n["permissionMode"], "acceptEdits", "{n}");
    // A plan-mode choice is below the limit and stays.
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": a, "permissionMode": "plan"}),
        )
        .await;
    assert_eq!(s["permissionMode"], "plan");
    env.send(&a, "t:plain hi", None).await;
    env.wait_turns(&a, 1).await;
    let start = logs.starts().pop().unwrap();
    assert_eq!(start["permissionMode"], "plan", "{start}");
}

#[tokio::test(flavor = "multi_thread")]
async fn stored_modes_come_down_to_the_org_limit() {
    let logs = Logs::new();
    let mut env = start(&logs).await;
    let (_ws, a) = env.ready_session().await;
    env.call(
        "session.setConfig",
        json!({"sessionId": a, "permissionMode": "bypassPermissions"}),
    )
    .await;
    // The org lowers the limit while the chat is above it.
    seed_org(&mut env, Some("acceptEdits")).await;
    if !env.hello.features.iter().any(|f| f == "managedSettings") {
        eprintln!("skipped: managed settings are not live in this daemon yet (cloud)");
        return;
    }
    env.until("the open chat under the limit", || async {
        let s = env.session(&a).await;
        (s.permission_mode == mx_proto::PermissionMode::AcceptEdits).then_some(())
    })
    .await;
    // A workspace's first chat (lifecycle's session) is stored clamped.
    let rid = env.repo_id().await;
    let w = env
        .call(
            "workspace.create",
            json!({"repoId": rid, "permissionMode": "bypassPermissions"}),
        )
        .await;
    let wid = w["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let sid = env
        .until("the first chat", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    assert_eq!(
        env.session(&sid).await.permission_mode,
        mx_proto::PermissionMode::AcceptEdits
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn approving_a_plan_respects_the_org_limit() {
    let logs = Logs::new();
    let mut env = start(&logs).await;
    seed_org(&mut env, Some("default")).await;
    if !env.hello.features.iter().any(|f| f == "managedSettings") {
        eprintln!("skipped: managed settings are not live in this daemon yet (cloud)");
        return;
    }
    // Under a `default` limit an approved plan leaves plan mode for
    // `default` (the agent still asks before edits), not `acceptEdits`.
    let (ws, a) = env.ready_session().await;
    env.call(
        "session.setConfig",
        json!({"sessionId": a, "permissionMode": "plan"}),
    )
    .await;
    env.send(&a, "t:plan make a plan", None).await;
    let (iid, _) = env.pending(&a).await;
    env.resolve(&a, &iid, "approvePlan", json!({})).await;
    env.wait_turns(&a, 1).await;
    assert_eq!(
        env.session(&a).await.permission_mode,
        mx_proto::PermissionMode::Default
    );

    // Under a `plan` limit the chat stays in plan mode.
    seed_org(&mut env, Some("plan")).await;
    let n = env
        .call(
            "session.create",
            json!({"workspaceId": ws.id, "permissionMode": "plan", "activate": true}),
        )
        .await;
    let b = n["id"].as_str().unwrap().to_owned();
    env.send(&b, "t:plan make a plan", None).await;
    let (iid, _) = env.pending(&b).await;
    env.resolve(&b, &iid, "approvePlan", json!({})).await;
    env.wait_turns(&b, 1).await;
    assert_eq!(
        env.session(&b).await.permission_mode,
        mx_proto::PermissionMode::Plan
    );
}
