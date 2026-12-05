//! M3 chat (protocols §5.4.3, §5.7): tabs and concurrent sessions, titles,
//! unread and focus, fork, usage limits and auto-resume, background tasks,
//! plan hand-off, queue order and pause, usage statistics, snippets,
//! restart and retry in a new chat. Uses the scripted fake agent.

mod common;

use std::time::Duration;

use common::TestEnv;
use mx_proto::local::SendDelivery;
use mx_proto::m3::chat::{TitleSource, UserOrigin, WaitingFor};
use mx_proto::{ChatItem, PermissionMode, SessionStatus, TurnOutcome};
use serde_json::{Value, json};

/// The chat tests' script. `RESET_S` becomes a usage-limit reset time.
const SCRIPT: &str = r##"{
  "complete": "Scripted title",
  "turns": [
    {"match": "t:plain", "steps": [
      {"assistant": "Hello from the agent."},
      {"result": {"costUsd": 0.02, "usage": {"input_tokens": 100, "output_tokens": 20}}}
    ]},
    {"match": "t:slow", "steps": [
      {"assistant": "Starting a slow task."},
      {"sleep": 1500},
      {"assistant": "Slow task done."}
    ]},
    {"match": "t:hold", "steps": [
      {"assistant": "I need to build."},
      {"tool": {"name": "Bash", "input": {"command": "make build"}, "permission": "ask", "result": "built",
        "ifAllowed": [{"assistant": "Built."}],
        "ifDenied": [{"assistant": "Not built."}]}}
    ]},
    {"match": "t:limit", "steps": [
      {"assistant": "Working."},
      {"emit": {"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "rateLimitType": "five_hour", "resetsAt": RESET_S, "utilization": 1}}},
      {"result": {"subtype": "error_during_execution", "errors": ["Claude AI usage limit reached|RESET_S"]}}
    ]},
    {"match": "t:lagged", "steps": [
      {"assistant": "Working slowly."},
      {"sleep": 800},
      {"emit": {"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "rateLimitType": "five_hour", "resetsAt": RESET_S, "utilization": 1}}},
      {"result": {"subtype": "error_during_execution", "errors": ["Claude AI usage limit reached|RESET_S"]}}
    ]},
    {"match": "t:bg", "steps": [
      {"emit": {"type": "system", "subtype": "task_started", "task_id": "bash_1", "description": "npm run dev", "task_type": "local_bash", "is_backgrounded": true, "tool_use_id": "toolu_bg"}},
      {"assistant": "Started the dev server."}
    ]},
    {"match": "t:plan", "steps": [
      {"tool": {"name": "ExitPlanMode", "input": {"plan": "# Add a feature\n\n1. Write the code\n2. Test it"},
        "ifAllowed": [{"assistant": "Implementing the plan."}],
        "ifDenied": [{"assistant": "Plan dropped."}]}}
    ]}
  ],
  "fallback": {"steps": [{"assistant": "OK"}]}
}"##;

fn script(reset_s: i64) -> String {
    SCRIPT.replace("RESET_S", &reset_s.to_string())
}

async fn start() -> TestEnv {
    TestEnv::start_with(&script(0), Vec::new()).await
}

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn user_items(items: &[ChatItem]) -> Vec<(String, Option<UserOrigin>)> {
    items
        .iter()
        .filter_map(|i| match i {
            ChatItem::User { text, origin, .. } => Some((text.clone(), *origin)),
            _ => None,
        })
        .collect()
}

async fn new_tab(env: &TestEnv, ws: &str) -> String {
    let s = env
        .call(
            "session.create",
            json!({"workspaceId": ws, "activate": true}),
        )
        .await;
    s["id"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn features_are_listed() {
    let env = start().await;
    for f in [
        "sessionTabs",
        "sessionTitles",
        "sessionFork",
        "clientFocus",
        "usageLimits",
        "usageStats",
        "backgroundTasks",
        "planHandOff",
        "snippets",
        "queueReorder",
        "sessionRestart",
    ] {
        assert!(
            env.hello.features.iter().any(|x| x == f),
            "{f} missing from {:?}",
            env.hello.features
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_sessions_work_at_once_and_rollback_is_refused() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    let b = new_tab(&env, &ws.id).await;
    let w = env.workspace(&ws.id).await;
    assert_eq!(w.open_session_ids, vec![a.clone(), b.clone()]);
    assert_eq!(w.active_session_id.as_deref(), Some(b.as_str()));

    // Both run at once in the same worktree.
    env.send(&a, "t:slow first", None).await;
    env.send(&b, "t:slow second", None).await;
    env.until("both working", || async {
        let (sa, sb) = (env.session(&a).await, env.session(&b).await);
        (sa.status == SessionStatus::Working && sb.status == SessionStatus::Working).then_some(())
    })
    .await;
    env.wait_turns(&a, 1).await;
    env.wait_turns(&b, 1).await;

    // B rolls back its files while A waits for a permission: refused.
    env.send(&a, "t:hold build", None).await;
    env.wait_status(&a, SessionStatus::NeedsPermission).await;
    let turn = match &env.turns(&b).await[0] {
        ChatItem::Turn { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    let e = env
        .call_err(
            "session.rollback",
            json!({"sessionId": b, "turnId": turn, "restoreFiles": true}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("otherSessionWorking"));
    // Without restoring files it goes through.
    env.call(
        "session.rollback",
        json!({"sessionId": b, "turnId": turn, "restoreFiles": false}),
    )
    .await;
    env.call("session.interrupt", json!({"sessionId": a})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tabs_close_reopen_reorder_rename() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    let b = new_tab(&env, &ws.id).await;
    let c = new_tab(&env, &ws.id).await;

    // Reorder: every open tab once.
    env.call(
        "session.reorder",
        json!({"workspaceId": ws.id, "sessionIds": [c, a, b]}),
    )
    .await;
    assert_eq!(
        env.workspace(&ws.id).await.open_session_ids,
        vec![c.clone(), a.clone(), b.clone()]
    );
    let e = env
        .call_err(
            "session.reorder",
            json!({"workspaceId": ws.id, "sessionIds": [c, a]}),
        )
        .await;
    assert_eq!(e.code, -32602);

    // Closing the active tab activates its right neighbour (else left).
    env.call("session.activate", json!({"sessionId": a})).await;
    env.call("session.close", json!({"sessionId": a})).await;
    let w = env.workspace(&ws.id).await;
    assert_eq!(w.open_session_ids, vec![c.clone(), b.clone()]);
    assert_eq!(w.active_session_id.as_deref(), Some(b.as_str()));
    assert!(env.session(&a).await.closed_at.is_some());

    // The history lists closed tabs too; reopening appends and activates.
    let list = env
        .call("session.list", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(list["sessions"].as_array().unwrap().len(), 3);
    let s = env.call("session.open", json!({"sessionId": a})).await;
    assert!(s.get("closedAt").is_none());
    let w = env.workspace(&ws.id).await;
    assert_eq!(w.open_session_ids, vec![c.clone(), b.clone(), a.clone()]);
    assert_eq!(w.active_session_id.as_deref(), Some(a.as_str()));

    // A working tab asks first.
    env.send(&b, "t:hold", None).await;
    env.wait_status(&b, SessionStatus::NeedsPermission).await;
    let e = env.call_err("session.close", json!({"sessionId": b})).await;
    assert_eq!(kind(&e).as_deref(), Some("working"));
    env.call("session.close", json!({"sessionId": b, "force": true}))
        .await;
    env.wait_status(&b, SessionStatus::Idle).await;
    assert!(env.session(&b).await.closed_at.is_some());

    // Rename: a user title.
    let s = env
        .call(
            "session.rename",
            json!({"sessionId": c, "title": "  Fix   login "}),
        )
        .await;
    assert_eq!(s["title"], "Fix login");
    assert_eq!(s["titleSource"], "user");
    let e = env
        .call_err("session.rename", json!({"sessionId": c, "title": " "}))
        .await;
    assert_eq!(e.code, -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn titles_unread_and_focus() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    let b = new_tab(&env, &ws.id).await;

    // A is on screen in the active app; B is not.
    env.call(
        "client.focus",
        json!({"workspaceId": ws.id, "sessionId": a, "appActive": true}),
    )
    .await;
    env.send(&a, "t:plain hi", None).await;
    env.send(&b, "t:plain hi", None).await;
    env.wait_turns(&a, 1).await;
    env.wait_turns(&b, 1).await;

    // The first message gets a generated title.
    let s = env
        .until("a generated title", || async {
            let s = env.session(&b).await;
            (s.title_source == TitleSource::Generated).then_some(s)
        })
        .await;
    assert_eq!(s.title, "Scripted title");

    let sa = env.session(&a).await;
    assert!(!sa.unread, "the focused chat stays read");
    let sb = env.session(&b).await;
    assert!(sb.unread, "a turn ended while nobody watched");
    assert!(env.workspace(&ws.id).await.unread);

    // Focusing B reads it; markUnread / markRead flip it.
    env.call(
        "client.focus",
        json!({"workspaceId": ws.id, "sessionId": b, "appActive": true}),
    )
    .await;
    assert!(!env.session(&b).await.unread);
    assert!(!env.workspace(&ws.id).await.unread);
    env.call("session.markUnread", json!({"sessionId": a}))
        .await;
    assert!(env.session(&a).await.unread);
    env.call("session.markRead", json!({"sessionId": a})).await;
    assert!(!env.session(&a).await.unread);

    // An inactive app does not count as watching.
    env.call(
        "client.focus",
        json!({"workspaceId": ws.id, "sessionId": b, "appActive": false}),
    )
    .await;
    env.send(&b, "t:plain again", None).await;
    env.wait_turns(&b, 2).await;
    env.until("b unread", || async {
        env.session(&b).await.unread.then_some(())
    })
    .await;

    // A user title wins over generation.
    env.call("session.rename", json!({"sessionId": a, "title": "Mine"}))
        .await;
    env.send(&a, "t:plain more", None).await;
    env.wait_turns(&a, 2).await;
    assert_eq!(env.session(&a).await.title, "Mine");
}

#[tokio::test(flavor = "multi_thread")]
async fn titles_are_skipped_under_enterprise_privacy() {
    let env = start().await;
    env.call("settings.update", json!({"enterprisePrivacy": true}))
        .await;
    let (_ws, a) = env.ready_session().await;
    env.send(&a, "t:plain hi", None).await;
    env.wait_turns(&a, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(env.session(&a).await.title_source, TitleSource::Workspace);
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_to_tab_resumes_at_the_turn() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    env.send(&a, "t:plain one", None).await;
    env.wait_turns(&a, 1).await;
    env.send(&a, "t:plain two", None).await;
    let turns = env.wait_turns(&a, 2).await;
    let first = match &turns[0] {
        ChatItem::Turn { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    let src = env.session(&a).await;
    let r = env
        .call(
            "session.fork",
            json!({"sessionId": a, "turnId": first, "target": "tab"}),
        )
        .await;
    let f = r["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(r["session"]["forkedFrom"]["sessionId"], a.as_str());
    assert_eq!(r["session"]["forkedFrom"]["turnId"], first.as_str());
    // The fork resumes the source's agent conversation, forked.
    assert_eq!(
        r["session"]["sdkSessionId"],
        src.sdk_session_id.clone().unwrap().as_str()
    );
    let w = env.workspace(&ws.id).await;
    assert_eq!(w.active_session_id.as_deref(), Some(f.as_str()));
    env.send(&f, "t:plain continue", None).await;
    env.wait_turns(&f, 1).await;
    let forked = env.session(&f).await;
    assert!(forked.sdk_session_id.is_some());
    assert_ne!(
        forked.sdk_session_id, src.sdk_session_id,
        "forkSession gives a new id"
    );

    let e = env
        .call_err(
            "session.fork",
            json!({"sessionId": a, "turnId": "nope", "target": "tab"}),
        )
        .await;
    assert_eq!(e.code, -32000);
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_limit_waits_then_resumes() {
    let reset_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 1;
    let env = TestEnv::start_with(
        &script(reset_s),
        vec![(
            "MULTIPLEX_INTERNAL_AUTO_RESUME_GRACE_MS".to_owned(),
            "300".to_owned(),
        )],
    )
    .await;
    let (_ws, a) = env.ready_session().await;
    // No auto-resume (the default): the chat waits for the user.
    env.send(&a, "t:limit go", None).await;
    let s = env
        .until("the usage wait", || async {
            let s = env.session(&a).await;
            (s.waiting_for == Some(WaitingFor::Usage)).then_some(s)
        })
        .await;
    assert_eq!(s.status, SessionStatus::Idle);
    assert_eq!(s.usage_resets_at, Some(reset_s * 1000));
    let usage = env.call("usage.get", json!({})).await;
    assert_eq!(usage["status"], "limited");
    assert_eq!(usage["fiveHour"]["status"], "rejected");
    // A queued message waits too.
    let r = env.send(&a, "t:plain later", Some("queue")).await;
    assert_eq!(
        r.delivery,
        SendDelivery::Started,
        "an explicit send goes now"
    );
    env.wait_turns(&a, 2).await;
    assert_eq!(env.session(&a).await.waiting_for, None);

    // resumeNow sends the continuation.
    env.send(&a, "t:limit again", None).await;
    env.until("the second wait", || async {
        (env.session(&a).await.waiting_for == Some(WaitingFor::Usage)).then_some(())
    })
    .await;
    env.call("session.resumeNow", json!({"sessionId": a})).await;
    env.wait_turns(&a, 4).await;
    let users = user_items(&env.items(&a).await);
    assert_eq!(
        users.last().unwrap(),
        &(
            "Continue from where you left off.".to_owned(),
            Some(UserOrigin::AutoResume)
        )
    );
    let e = env
        .call_err("session.resumeNow", json!({"sessionId": a}))
        .await;
    assert_eq!(e.code, -32000);

    // With auto-resume on, the daemon continues by itself after the reset.
    env.call(
        "session.setConfig",
        json!({"sessionId": a, "autoResume": true}),
    )
    .await;
    env.send(&a, "t:limit third", None).await;
    let turns = env
        .until("the auto-resumed turn", || async {
            let t = env.turns(&a).await;
            (t.len() >= 6 && env.session(&a).await.status == SessionStatus::Idle).then_some(t)
        })
        .await;
    match &turns[5] {
        ChatItem::Turn { outcome, .. } => assert_eq!(*outcome, TurnOutcome::Success),
        _ => unreachable!(),
    }
    assert_eq!(env.session(&a).await.waiting_for, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn background_tasks_keep_the_chat_waiting() {
    let env = start().await;
    let (_ws, a) = env.ready_session().await;
    env.send(&a, "t:bg start the server", None).await;
    let s = env
        .until("waiting for tasks", || async {
            let s = env.session(&a).await;
            (s.waiting_for == Some(WaitingFor::BackgroundTasks)).then_some(s)
        })
        .await;
    assert_eq!(s.background_tasks, 1);
    let tasks = env
        .call("session.backgroundTasks", json!({"sessionId": a}))
        .await;
    assert_eq!(tasks["tasks"][0]["id"], "bash_1");
    assert_eq!(tasks["tasks"][0]["kind"], "shell");
    assert_eq!(tasks["tasks"][0]["state"], "running");
    assert_eq!(tasks["tasks"][0]["description"], "npm run dev");

    env.call(
        "session.stopBackgroundTask",
        json!({"sessionId": a, "taskId": "bash_1"}),
    )
    .await;
    let s = env
        .until("the wait settles", || async {
            let s = env.session(&a).await;
            (s.waiting_for.is_none() && s.background_tasks == 0).then_some(s)
        })
        .await;
    assert_eq!(s.status, SessionStatus::Idle);
    let tasks = env
        .call("session.backgroundTasks", json!({"sessionId": a}))
        .await;
    assert_eq!(tasks["tasks"][0]["state"], "stopped");
    let e = env
        .call_err(
            "session.stopBackgroundTask",
            json!({"sessionId": a, "taskId": "bash_1"}),
        )
        .await;
    assert_eq!(e.code, -32000);
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_hand_off_opens_a_new_tab() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    env.call(
        "session.setConfig",
        json!({"sessionId": a, "permissionMode": "plan"}),
    )
    .await;
    env.send(&a, "t:plan make a plan", None).await;
    let (iid, _) = env.pending(&a).await;
    let r = env.resolve(&a, &iid, "handOffPlan", json!({})).await;
    let n = r["handedOffSessionId"].as_str().unwrap().to_owned();
    let turns = env.wait_turns(&a, 1).await;
    match &turns[0] {
        ChatItem::Turn { outcome, .. } => assert_eq!(*outcome, TurnOutcome::Interrupted),
        _ => unreachable!(),
    }
    let w = env.workspace(&ws.id).await;
    assert_eq!(w.active_session_id.as_deref(), Some(n.as_str()));
    assert!(w.open_session_ids.contains(&n));
    let s = env.session(&n).await;
    assert_eq!(s.permission_mode, PermissionMode::AcceptEdits);
    env.wait_turns(&n, 1).await;
    let users = user_items(&env.items(&n).await);
    assert_eq!(users[0].1, Some(UserOrigin::HandOff));
    assert!(users[0].0.contains(".multiplex/plans/add-a-feature.md"));
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_reorder_and_pause() {
    let env = start().await;
    let (_ws, a) = env.ready_session().await;
    env.send(&a, "t:slow first", None).await;
    let m1 = env.send(&a, "t:plain one", Some("queue")).await;
    let m2 = env.send(&a, "t:plain two", Some("queue")).await;
    assert_eq!(m2.delivery, SendDelivery::Queued);
    env.call(
        "session.reorderQueued",
        json!({"sessionId": a, "messageIds": [m2.message_id, m1.message_id]}),
    )
    .await;
    let e = env
        .call_err(
            "session.reorderQueued",
            json!({"sessionId": a, "messageIds": [m1.message_id]}),
        )
        .await;
    assert_eq!(e.code, -32602);
    env.call(
        "session.pauseQueue",
        json!({"sessionId": a, "paused": true}),
    )
    .await;
    env.wait_turns(&a, 1).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(env.turns(&a).await.len(), 1, "a paused queue holds");
    assert!(env.session(&a).await.queue_paused);
    env.call(
        "session.pauseQueue",
        json!({"sessionId": a, "paused": false}),
    )
    .await;
    env.wait_turns(&a, 3).await;
    let sent: Vec<String> = user_items(&env.items(&a).await)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert_eq!(
        sent[1..].to_vec(),
        vec!["t:plain two".to_owned(), "t:plain one".to_owned()]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_stats_aggregate_turns() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    let b = new_tab(&env, &ws.id).await;
    env.send(&a, "t:plain one", None).await;
    env.send(&b, "t:plain two", None).await;
    env.wait_turns(&a, 1).await;
    env.wait_turns(&b, 1).await;
    let s = env.call("usage.stats", json!({"range": "7d"})).await;
    assert_eq!(s["range"], "7d");
    assert_eq!(s["turns"], 2);
    assert_eq!(s["chats"], 2);
    assert!((s["costUsd"].as_f64().unwrap() - 0.04).abs() < 1e-6, "{s}");
    assert_eq!(s["tokens"]["input"], 200);
    assert_eq!(s["byDay"].as_array().unwrap().len(), 7);
    assert_eq!(s["byWorkspace"][0]["title"], ws.title.as_str());
    assert_eq!(s["byModel"][0]["share"], 1.0);
    let e = env.call_err("usage.stats", json!({"range": "1y"})).await;
    assert_eq!(e.code, -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn snippets_crud() {
    let env = start().await;
    let s = env
        .call(
            "snippets.save",
            json!({"name": "Tests", "keyword": "tests", "body": "Run the tests and fix failures."}),
        )
        .await;
    let id = s["id"].as_str().unwrap().to_owned();
    let e = env
        .call_err(
            "snippets.save",
            json!({"name": "Dup", "keyword": "tests", "body": "x"}),
        )
        .await;
    assert_eq!(e.code, -32000);
    let e = env
        .call_err(
            "snippets.save",
            json!({"name": "Bad", "keyword": "Bad Key", "body": "x"}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let s = env
        .call(
            "snippets.save",
            json!({"id": id, "name": "Tests", "body": "Run all tests."}),
        )
        .await;
    assert_eq!(s["body"], "Run all tests.");
    assert!(s.get("keyword").is_none());
    let list = env.call("snippets.list", json!({})).await;
    assert_eq!(list["snippets"].as_array().unwrap().len(), 1);
    env.call("snippets.delete", json!({"id": id})).await;
    let e = env.call_err("snippets.delete", json!({"id": id})).await;
    assert_eq!(e.code, -32000);
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_and_retry_in_new_chat() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    env.send(&a, "t:plain hi", None).await;
    env.wait_turns(&a, 1).await;
    env.call("session.restart", json!({"sessionId": a})).await;
    // The next turn resumes the same agent conversation.
    let sdk = env.session(&a).await.sdk_session_id;
    env.send(&a, "t:plain after restart", None).await;
    env.wait_turns(&a, 2).await;
    assert_eq!(env.session(&a).await.sdk_session_id, sdk);

    env.send(&a, "t:hold", None).await;
    env.wait_status(&a, SessionStatus::NeedsPermission).await;
    let e = env
        .call_err("session.restart", json!({"sessionId": a}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("working"));
    env.call("session.restart", json!({"sessionId": a, "force": true}))
        .await;
    env.wait_status(&a, SessionStatus::Idle).await;

    let s = env
        .call("session.retryInNewChat", json!({"sessionId": a}))
        .await;
    let n = s["id"].as_str().unwrap().to_owned();
    assert_ne!(n, a);
    assert_eq!(
        env.workspace(&ws.id).await.active_session_id.as_deref(),
        Some(n.as_str())
    );
    env.wait_turns(&n, 1).await;
    let users = user_items(&env.items(&n).await);
    assert_eq!(users[0].1, Some(UserOrigin::RetryInNewChat));
    assert!(users[0].0.contains("Scripted title"), "{}", users[0].0);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_config_links_and_fast_mode() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    let repo = ws.repo_id.clone();
    let other = env.call("workspace.create", json!({"repoId": repo})).await;
    let other = other["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&other, mx_proto::WorkspaceState::Ready)
        .await;
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": a, "fastMode": true, "linkedWorkspaceIds": [other],
                "linkedDirectories": [env.repo.to_string_lossy()]}),
        )
        .await;
    assert_eq!(s["fastMode"], true);
    assert_eq!(s["linkedWorkspaceIds"][0], other.as_str());
    env.send(&a, "t:plain hi", None).await;
    env.wait_turns(&a, 1).await;
    let e = env
        .call_err(
            "session.setConfig",
            json!({"sessionId": a, "linkedDirectories": ["relative/dir"]}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err(
            "session.setConfig",
            json!({"sessionId": a, "linkedWorkspaceIds": [ws.id]}),
        )
        .await;
    assert_eq!(e.code, -32000);
    // `auto` needs the experimental flag.
    let e = env
        .call_err(
            "session.setConfig",
            json!({"sessionId": a, "permissionMode": "auto"}),
        )
        .await;
    assert_eq!(e.code, -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn send_now_on_a_queued_message_ends_the_usage_wait() {
    let reset_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 8;
    let env = TestEnv::start_with(
        &script(reset_s),
        vec![(
            "MULTIPLEX_INTERNAL_AUTO_RESUME_GRACE_MS".to_owned(),
            "300".to_owned(),
        )],
    )
    .await;
    let (_ws, a) = env.ready_session().await;
    env.call(
        "session.setConfig",
        json!({"sessionId": a, "autoResume": true}),
    )
    .await;
    env.send(&a, "t:lagged go", None).await;
    let q = env.send(&a, "t:plain queued", Some("queue")).await;
    assert_eq!(q.delivery, SendDelivery::Queued);
    env.until("the usage wait", || async {
        let s = env.session(&a).await;
        (s.waiting_for == Some(WaitingFor::Usage) && s.status == SessionStatus::Idle).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(env.turns(&a).await.len(), 1, "the paused queue holds");
    let r = env
        .call(
            "session.promoteQueued",
            json!({"sessionId": a, "messageId": q.message_id}),
        )
        .await;
    assert_eq!(r["delivery"], "started");
    let s = env.session(&a).await;
    assert_eq!(s.waiting_for, None);
    assert_eq!(s.usage_resets_at, None);
    assert!(!s.queue_paused);
    env.wait_turns(&a, 2).await;
    // Past the reset and the grace: the disarmed timer sends nothing.
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    tokio::time::sleep(Duration::from_secs((reset_s - now_s + 2).max(0) as u64)).await;
    let users = user_items(&env.items(&a).await);
    assert!(
        users
            .iter()
            .all(|(_, o)| *o != Some(UserOrigin::AutoResume)),
        "no auto-resume after Send now: {users:?}"
    );
    assert_eq!(env.turns(&a).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_config_restart_waits_for_background_tasks() {
    let env = start().await;
    let (_ws, a) = env.ready_session().await;
    env.send(&a, "t:bg start the server", None).await;
    env.until("waiting for tasks", || async {
        let s = env.session(&a).await;
        (s.waiting_for == Some(WaitingFor::BackgroundTasks)).then_some(())
    })
    .await;
    // A setting that needs a query restart must not kill the dev server.
    env.call(
        "session.setConfig",
        json!({"sessionId": a, "linkedDirectories": [env.repo.to_string_lossy()]}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let tasks = env
        .call("session.backgroundTasks", json!({"sessionId": a}))
        .await;
    assert_eq!(tasks["tasks"][0]["state"], "running");
    let s = env.session(&a).await;
    assert_eq!(s.waiting_for, Some(WaitingFor::BackgroundTasks));
    assert_eq!(s.background_tasks, 1);
    // Once the task ends, the chat settles and the next turn still works.
    env.call(
        "session.stopBackgroundTask",
        json!({"sessionId": a, "taskId": "bash_1"}),
    )
    .await;
    env.until("the wait settles", || async {
        let s = env.session(&a).await;
        (s.waiting_for.is_none() && s.background_tasks == 0).then_some(())
    })
    .await;
    env.send(&a, "t:plain after", None).await;
    env.wait_turns(&a, 2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fork_to_a_workspace_starts_from_the_checkpoint() {
    let env = start().await;
    let (ws, a) = env.ready_session().await;
    env.send(&a, "t:plain one", None).await;
    let turns = env.wait_turns(&a, 1).await;
    let first = match &turns[0] {
        ChatItem::Turn { id, .. } => id.clone(),
        _ => unreachable!(),
    };
    let r = env
        .call(
            "session.fork",
            json!({"sessionId": a, "turnId": first, "target": "workspace"}),
        )
        .await;
    assert!(r.get("session").is_none(), "{r}");
    let nw = r["workspace"]["id"].as_str().unwrap().to_owned();
    assert_ne!(nw, ws.id);
    assert_eq!(r["workspace"]["repoId"], ws.repo_id.as_str());
    // Lifecycle prepares the worktree from the checkpoint (its own tests
    // cover that); chat's part is the request, the first message and
    // forkedFrom.
    let w = env.workspace(&nw).await;
    let first_session = w.active_session_id.clone().expect("a first chat");
    let s = env.session(&first_session).await;
    let from = s.forked_from.expect("forkedFrom");
    assert_eq!(from.session_id, a);
    assert_eq!(from.turn_id, first);
}
