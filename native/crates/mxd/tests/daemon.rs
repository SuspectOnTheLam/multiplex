//! End-to-end tests: a real multiplexd, a temp git repo, and the compiled
//! sidecar in scripted fake mode. Build the sidecar first
//! (`cd sidecar && bun run build`).

mod common;

use std::path::Path;
use std::time::Duration;

use common::TestEnv;
use mx_proto::local::SendDelivery;
use mx_proto::{
    ChatItem, Decision, EventBody, ExtraDecision, Interaction, InteractionStatus, PermissionMode,
    SessionStatus, ToolStatus, Topic, TurnOutcome, UserDelivery, WorkspaceState,
};
use serde_json::{Value, json};

fn tool_items(items: &[ChatItem]) -> Vec<(String, ToolStatus, Option<String>)> {
    items
        .iter()
        .filter_map(|i| match i {
            ChatItem::Tool {
                name,
                status,
                output,
                ..
            } => Some((name.clone(), *status, output.clone())),
            _ => None,
        })
        .collect()
}

fn turn_outcome(t: &ChatItem) -> TurnOutcome {
    match t {
        ChatItem::Turn { outcome, .. } => *outcome,
        other => panic!("not a turn: {other:?}"),
    }
}

fn user_items(items: &[ChatItem]) -> Vec<(String, UserDelivery)> {
    items
        .iter()
        .filter_map(|i| match i {
            ChatItem::User { text, delivery, .. } => Some((text.clone(), *delivery)),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn hello_and_handshake_rules() {
    let env = TestEnv::start().await;
    assert_eq!(env.hello.protocol, "mx-local-v1");
    assert_eq!(env.hello.daemon_version, mxd::VERSION);
    assert!(env.hello.sidecar.ok, "sidecar: {:?}", env.hello.sidecar);
    assert_eq!(env.hello.sidecar.sdk_version.as_deref(), Some("0.3.334"));
    assert_eq!(Path::new(&env.hello.data_dir), env.data);

    // A second connection must say hello first, with a known protocol.
    let socket = env.data.join("multiplexd.sock");
    let c = mxd::client::Client::connect(&socket).await.unwrap();
    let e = c.call_value("state.get", json!({})).await.unwrap_err();
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    let e = c
        .call_value(
            "hello",
            json!({"protocol": "mx-local-v2", "client": {"kind": "test", "version": "0", "name": "x"}}),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("unsupported protocol"), "{e}");
    c.hello(mx_proto::local::ClientKind::Test, "second")
        .await
        .unwrap();
    let e = c.call_value("no.such", json!({})).await.unwrap_err();
    assert_eq!(e.rpc().unwrap().code, -32601);

    // Socket and data dir permissions.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let pid = std::fs::read_to_string(env.data.join("multiplexd.pid")).unwrap();
    assert!(pid.trim().parse::<u32>().is_ok());
    assert!(env.data.join("logs/multiplexd.log").exists());

    // A second daemon on the same data dir refuses to start.
    let out = std::process::Command::new(common::bin())
        .args(["serve", "--data-dir"])
        .arg(&env.data)
        .env("MULTIPLEX_INTERNAL_SKIP_SHELL_ENV", "1")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// M3 foundation (m3-parity F3, F8): the build id in `hello` and from
/// `multiplexd build-id`, the foundation features, jobs, the new topics,
/// sections in `state.get`, and unknown M3 methods falling through to -32601.
#[tokio::test(flavor = "multi_thread")]
async fn m3_build_id_jobs_topics_and_router() {
    let env = TestEnv::start().await;
    // hello.buildId equals the binary's `build-id` output.
    assert_eq!(env.hello.build_id.as_deref(), Some(mxd::BUILD_ID));
    let out = std::process::Command::new(common::bin())
        .arg("build-id")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), mxd::BUILD_ID);
    assert!(
        mxd::BUILD_ID.starts_with(&format!("{}+", mxd::VERSION))
            || std::env::var("MULTIPLEX_BUILD_ID").is_ok()
    );
    // Foundation lists only its own M3 features (plus the M2 ones).
    for f in ["jobs", "toasts", "models", "git"] {
        assert!(env.hello.features.iter().any(|x| x == f), "missing {f}");
    }
    for f in mx_proto::features::m3::all() {
        // M3 lifecycle: its features are listed once implemented.
        if !["jobs", "toasts"].contains(&f)
            && !mx_proto::features::m3::LIFECYCLE.contains(&f)
            // M3 git: its features are listed once implemented.
            && !mx_proto::features::m3::GIT.contains(&f)
            // M3 agent: its features are listed once implemented.
            && !mx_proto::features::m3::AGENT.contains(&f)
            // M3 panel: its features are listed once implemented.
            && !mx_proto::features::m3::PANEL.contains(&f)
            // M3 transcript: its features are listed once implemented.
            && !mx_proto::features::m3::TRANSCRIPT.contains(&f)
            // M3 integrate: chat, shell and cloud have landed too.
            && !mx_proto::features::m3::CHAT.contains(&f)
            && !mx_proto::features::m3::SHELL.contains(&f)
            && !mx_proto::features::m3::CLOUD.contains(&f)
        {
            assert!(
                !env.hello.features.iter().any(|x| x == f),
                "{f} listed early"
            );
        }
    }

    // job.list / job.cancel.
    let v = env.call("job.list", json!({"includeFinished": true})).await;
    assert_eq!(v, json!({"jobs": []}));
    let e = env.call_err("job.cancel", json!({"id": "nope"})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));

    // New topics; a workspace topic needs a workspace that exists.
    env.call("subscribe", json!({"topics": ["jobs", "usage", "remote"]}))
        .await;
    let e = env
        .call_err("subscribe", json!({"topics": ["workspace:nope"]}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
    env.call(
        "unsubscribe",
        json!({"topics": ["jobs", "usage", "remote"]}),
    )
    .await;

    // state.get carries sections; M3 fields have their defaults.
    let state = env.state().await;
    assert!(state.sections.is_empty());
    assert!(state.settings.m3.show_artifacts_tab);
    let rid = env.repo_id().await;
    let repo = env
        .state()
        .await
        .repos
        .into_iter()
        .find(|r| r.id == rid)
        .unwrap();
    assert_eq!(repo.remote, "origin");

    // Moved handlers still answer; methods no area implements yet are -32601.
    let b = env.call("repo.branches", json!({"id": rid})).await;
    assert_eq!(b["default"], "main");
    let v = env
        .call(
            "repo.update",
            json!({"id": rid, "displayName": "Demo", "hidden": true}),
        )
        .await;
    assert_eq!(
        (v["displayName"].as_str(), v["hidden"].as_bool()),
        (Some("Demo"), Some(true))
    );
    let e = env
        .call_err("repo.update", json!({"id": rid, "remote": "nope"}))
        .await;
    assert_eq!(e.code, -32602);
    // M3 integrate: the former stubs are implemented now; bad params are
    // -32602, not METHOD_NOT_FOUND.
    let e = env.call_err("section.create", json!({})).await;
    assert_eq!(e.code, -32602, "section.create");
}

#[tokio::test(flavor = "multi_thread")]
async fn repos_settings_and_state_events() {
    let env = TestEnv::start().await;
    env.call("subscribe", json!({"topics": ["state"]})).await;
    let e = env
        .call_err(
            "repo.add",
            json!({"path": env.base().join("nope").to_string_lossy()}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotAGitRepo));
    let empty = env.base().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    common::git(&empty, &["init", "-q"]);
    let e = env
        .call_err("repo.add", json!({"path": empty.to_string_lossy()}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NoCommits));

    let repo = env
        .call("repo.add", json!({"path": env.repo.to_string_lossy()}))
        .await;
    assert_eq!(repo["name"], "demo");
    assert_eq!(repo["defaultBranch"], "main");
    // Adding again returns the same repo.
    let again = env
        .call(
            "repo.add",
            json!({"path": env.repo.join(".").to_string_lossy()}),
        )
        .await;
    assert_eq!(again["id"], repo["id"]);

    // A state upsert carries the new repo (a settings upsert may come first).
    let mut seen_repo = false;
    while let Some(ev) = env.client.next_event(Duration::from_secs(5)).await {
        assert_eq!(ev.topic, Topic::State);
        if let EventBody::Upsert {
            repos: Some(repos),
            revision,
            ..
        } = ev.body
        {
            assert!(revision > 0);
            assert_eq!(repos[0].name, "demo");
            seen_repo = true;
            break;
        }
    }
    assert!(seen_repo, "no state upsert with the repo");

    let updated = env
        .call(
            "repo.update",
            json!({"id": repo["id"], "settings": {"setupScript": "true", "branchPrefix": "mx/"}}),
        )
        .await;
    assert_eq!(updated["settings"]["setupScript"], "true");
    assert_eq!(updated["settings"]["branchPrefix"], "mx/");

    let branches = env.call("repo.branches", json!({"id": repo["id"]})).await;
    assert_eq!(branches["local"], json!(["main"]));
    assert_eq!(branches["default"], "main");

    let s = env
        .call(
            "settings.update",
            json!({"followUpBehavior": "queue", "notifyOnFinish": false}),
        )
        .await;
    assert_eq!(s["followUpBehavior"], "queue");
    let e = env
        .call_err(
            "settings.update",
            json!({"workspacesRoot": "relative/path"}),
        )
        .await;
    assert_eq!(e.code, -32602);

    let st = env.state().await;
    assert_eq!(st.repos.len(), 1);
    assert!(st.revision > 0);

    env.call("repo.remove", json!({"id": repo["id"]})).await;
    assert!(env.state().await.repos.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_create_setup_files_and_task() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {
            "setupScript": "echo \"setup $MULTIPLEX_WORKSPACE_NAME $MULTIPLEX_PORT $MULTIPLEX_IS_LOCAL $MULTIPLEX_DEFAULT_BRANCH\" > setup-out.txt",
            "filesToCopy": [".env"]
        }}),
    )
    .await;
    env.call("subscribe", json!({"topics": ["notifications"]}))
        .await;
    let ws = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "task": "t:plain Fix the login redirect bug"}),
        )
        .await;
    assert_eq!(ws["state"], "initializing");
    assert_eq!(ws["branch"], "plain-fix-login-redirect-bug");
    assert_eq!(ws["title"], "t:plain Fix the login redirect bug");
    let wid = ws["id"].as_str().unwrap().to_owned();
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let path = Path::new(&ws.path);
    assert!(path.starts_with(env.root.join("demo")), "{}", ws.path);
    assert!(mxd::cities::CITIES.contains(&ws.dir_name.as_str()));
    assert_eq!(ws.number, 1);
    assert_eq!(ws.port_base, mx_proto::port_base(1, "demo"));
    assert_eq!(
        std::fs::read_to_string(path.join(".env")).unwrap(),
        "SECRET=42\n"
    );
    let setup = std::fs::read_to_string(path.join("setup-out.txt")).unwrap();
    assert_eq!(
        setup.trim(),
        format!("setup {} {} 1 main", ws.dir_name, ws.port_base)
    );
    assert!(path.join(".multiplex/todos.md").exists());
    assert!(path.join(".multiplex/plans").is_dir());
    let logs: Vec<_> = std::fs::read_dir(path.join(".multiplex/tmp"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        logs.iter()
            .any(|l| l.starts_with("setup-") && l.ends_with(".log")),
        "{logs:?}"
    );
    let exclude = std::fs::read_to_string(env.repo.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains(".multiplex"), "{exclude}");
    // .multiplex never shows up as a change.
    let diff = env
        .call("workspace.diff", json!({"id": wid, "scope": "uncommitted"}))
        .await;
    let files: Vec<&str> = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, vec!["setup-out.txt"]);

    // Step 7: the task ran in a new session.
    let sid = env
        .until("the task's session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    let turns = env.wait_turns(&sid, 1).await;
    assert_eq!(turn_outcome(&turns[0]), TurnOutcome::Success);
    let items = env.items(&sid).await;
    assert_eq!(
        user_items(&items),
        vec![(
            "t:plain Fix the login redirect bug".to_owned(),
            UserDelivery::Sent
        )]
    );
    assert!(TestEnv::assistant_texts(&items).contains(&"Hello from the agent.".to_owned()));
    assert!(
        items
            .iter()
            .any(|i| matches!(i, ChatItem::Thinking { text, .. } if text == "Let me think."))
    );
    let s = env.session(&sid).await;
    assert!((s.cost_usd - 0.01).abs() < 1e-9, "{}", s.cost_usd);
    assert!(s.sdk_session_id.is_some());
    // A finished notification.
    let mut got = false;
    for _ in 0..50 {
        match env.client.next_event(Duration::from_millis(200)).await {
            Some(ev)
                if matches!(
                    ev.body,
                    EventBody::Notify {
                        reason: mx_proto::NotifyReason::Finished,
                        ..
                    }
                ) =>
            {
                got = true;
                break;
            }
            Some(_) => {}
            None => {}
        }
    }
    assert!(got, "no finished notification");

    // Checkpoints exist as refs for the turn.
    let refs = common::git(
        &env.repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/multiplex/checkpoints/",
        ],
    );
    assert!(refs.contains("-start") && refs.contains("-end"), "{refs}");

    // A second workspace gets another city and number 2.
    let ws2 = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "title": "Second"}),
        )
        .await;
    assert_ne!(ws2["dirName"], json!(ws.dir_name));
    assert_eq!(ws2["number"], 2);
    assert_eq!(ws2["title"], "Second");
    assert_eq!(ws2["branch"], "second");
    let w2 = env
        .wait_ws_state(ws2["id"].as_str().unwrap(), WorkspaceState::Ready)
        .await;
    assert_eq!(
        w2.active_session_id, None,
        "no task, no options: no session"
    );

    // Without a task, the mode and model the user picked are kept on an idle
    // session made right away (the app's first send uses it).
    let ws3 = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "title": "Third", "permissionMode": "plan", "model": "claude-haiku-5-5"}),
        )
        .await;
    let wid3 = ws3["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&wid3, WorkspaceState::Ready).await;
    let sid3 = env
        .until("the idle session", || async {
            env.workspace(&wid3).await.active_session_id
        })
        .await;
    let s3 = env.session(&sid3).await;
    assert_eq!(s3.permission_mode, PermissionMode::Plan);
    assert_eq!(s3.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(s3.status, SessionStatus::Idle);
    assert!(env.items(&sid3).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_failure_and_retry() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": "echo boom; exit 3"}}),
    )
    .await;
    let ws = env.call("workspace.create", json!({"repoId": repo})).await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    // M3 lifecycle: a setup failure no longer fails the workspace; it is
    // ready with `setup.state = failed` and setup is rerun with setupRun.
    let ready = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert!(ready.failure.is_none());
    let setup = ready.setup.unwrap();
    assert_eq!(setup.state, mx_proto::m3::lifecycle::SetupRunState::Failed);
    assert_eq!(setup.exit_code, Some(3));
    let e = env.call_err("workspace.retry", json!({"id": "nope"})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));

    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": "echo fixed > fixed.txt"}}),
    )
    .await;
    let run = env.call("workspace.setupRun", json!({"id": wid})).await;
    assert_eq!(run["state"], "running");
    let ws = env
        .until("setup succeeded", || async {
            let w = env.workspace(&wid).await;
            (w.setup.as_ref().map(|s| s.state)
                == Some(mx_proto::m3::lifecycle::SetupRunState::Succeeded))
            .then_some(w)
        })
        .await;
    assert!(Path::new(&ws.path).join("fixed.txt").exists());
    // Retry is for failed workspaces only.
    let e = env.call_err("workspace.retry", json!({"id": wid})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_with_checkpoints_items_and_events() {
    let env = TestEnv::start().await;
    let (ws, sid) = env.ready_session().await;
    env.call("subscribe", json!({"topics": [format!("session:{sid}")]}))
        .await;
    let r = env.send(&sid, "t:plain hi", None).await;
    assert_eq!(r.delivery, SendDelivery::Started);
    let turns = env.wait_turns(&sid, 1).await;
    let ChatItem::Turn {
        index,
        start_checkpoint,
        end_checkpoint,
        outcome,
        cost_usd,
        ..
    } = &turns[0]
    else {
        unreachable!()
    };
    assert_eq!(*index, 1);
    assert_eq!(*outcome, TurnOutcome::Success);
    assert!(start_checkpoint.ends_with("-start") && end_checkpoint.ends_with("-end"));
    assert_eq!(*cost_usd, Some(0.01));
    let path = Path::new(&ws.path);
    for cp in [start_checkpoint, end_checkpoint] {
        common::git(
            path,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/multiplex/checkpoints/{cp}"),
            ],
        );
    }
    // Items arrived as upserts, in order, and the user item came first.
    let mut seen: Vec<ChatItem> = Vec::new();
    while let Some(ev) = env.client.next_event(Duration::from_millis(300)).await {
        if let EventBody::Items { items } = ev.body {
            for it in items {
                match seen.iter_mut().find(|s| s.id() == it.id()) {
                    Some(slot) => *slot = it,
                    None => seen.push(it),
                }
            }
        }
    }
    assert_eq!(
        seen,
        env.items(&sid).await,
        "deltas must match session.items"
    );
    assert!(matches!(seen[0], ChatItem::User { .. }));

    // Idempotent send.
    let p = json!({"sessionId": sid, "text": "t:plain again", "clientMessageId": "same-id"});
    let a = env.call("session.send", p.clone()).await;
    let b = env.call("session.send", p).await;
    assert_eq!(a["messageId"], b["messageId"]);
    env.wait_turns(&sid, 2).await;
    // The first message carried the system instruction; the stored text did not.
    let items = env.items(&sid).await;
    assert_eq!(user_items(&items)[0].0, "t:plain hi");

    // Turn diff of an empty turn, and session.items paging.
    let ChatItem::Turn { id: tid, .. } = &turns[0] else {
        unreachable!()
    };
    let d = env
        .call(
            "workspace.diffTurn",
            json!({"sessionId": sid, "turnId": tid}),
        )
        .await;
    assert_eq!(d["stats"]["files"], 0);
    let page = env
        .call("session.items", json!({"sessionId": sid, "limit": 2}))
        .await;
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["hasMore"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_allow_deny_and_already_resolved() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.call("subscribe", json!({"topics": ["notifications"]}))
        .await;

    // allow, then a second resolution gets ALREADY_RESOLVED with data.by
    env.send(&sid, "t:bash run the tests", None).await;
    env.wait_status(&sid, SessionStatus::NeedsPermission).await;
    let (iid, inter) = env.pending(&sid).await;
    let Interaction::Permission {
        tool_name,
        summary,
        extra_option,
        ..
    } = inter
    else {
        panic!("{inter:?}")
    };
    assert_eq!(tool_name, "Bash");
    assert_eq!(summary, "npm test");
    let extra = extra_option.unwrap();
    assert_eq!(extra.decision, ExtraDecision::AllowAlways);
    assert_eq!(extra.label, "Yes, and don't ask again for `npm test:*`");
    let note = env
        .client
        .next_event(Duration::from_secs(5))
        .await
        .expect("needsInput notification");
    assert!(matches!(
        note.body,
        EventBody::Notify {
            reason: mx_proto::NotifyReason::NeedsInput,
            ..
        }
    ));
    env.resolve(&sid, &iid, "allow", json!({})).await;
    let e = env
        .call_err(
            "session.resolve",
            json!({"sessionId": sid, "interactionId": iid, "decision": "deny"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::AlreadyResolved));
    let data = e.data.unwrap();
    assert_eq!(data["by"]["clientKind"], "test");
    assert_eq!(data["by"]["name"], "integration test");
    env.wait_turns(&sid, 1).await;
    let items = env.items(&sid).await;
    assert!(TestEnv::assistant_texts(&items).contains(&"Tests pass.".to_owned()));
    assert_eq!(tool_items(&items)[0].1, ToolStatus::Done);
    let resolved = items
        .iter()
        .find_map(|i| match i {
            ChatItem::Interaction {
                status, resolution, ..
            } => Some((*status, resolution.clone().unwrap())),
            _ => None,
        })
        .unwrap();
    assert_eq!(resolved.0, InteractionStatus::Resolved);
    assert_eq!(resolved.1.decision, Decision::Allow);

    // deny with a message
    env.send(&sid, "t:bash again", None).await;
    let (iid, _) = env.pending(&sid).await;
    let e = env
        .call_err(
            "session.resolve",
            json!({"sessionId": sid, "interactionId": iid, "decision": "answer"}),
        )
        .await;
    assert_eq!(e.code, -32602, "a decision that does not fit");
    env.resolve(&sid, &iid, "deny", json!({"message": "not now"}))
        .await;
    env.wait_turns(&sid, 2).await;
    let items = env.items(&sid).await;
    assert!(TestEnv::assistant_texts(&items).contains(&"Skipped the tests.".to_owned()));
    let tools = tool_items(&items);
    assert_eq!(tools[1].1, ToolStatus::Error);
    assert_eq!(tools[1].2.as_deref(), Some("not now"));

    // allowSession on an edit tool (the extra option)
    env.send(&sid, "t:edit write notes", None).await;
    let (iid, inter) = env.pending(&sid).await;
    let Interaction::Permission { extra_option, .. } = inter else {
        panic!()
    };
    let extra = extra_option.unwrap();
    assert_eq!(extra.decision, ExtraDecision::AllowSession);
    assert_eq!(extra.label, "Allow all edits this session");
    env.resolve(&sid, &iid, "allowSession", json!({})).await;
    env.wait_turns(&sid, 3).await;
    assert!(TestEnv::assistant_texts(&env.items(&sid).await).contains(&"Wrote notes.".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn question_answer() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.send(&sid, "t:question pick one", None).await;
    env.wait_status(&sid, SessionStatus::NeedsAnswer).await;
    let (iid, inter) = env.pending(&sid).await;
    let Interaction::Question { questions } = inter else {
        panic!("{inter:?}")
    };
    assert_eq!(questions[0].question, "Which color?");
    assert_eq!(questions[0].options.len(), 2);
    let e = env
        .call_err(
            "session.resolve",
            json!({"sessionId": sid, "interactionId": iid, "decision": "answer"}),
        )
        .await;
    assert_eq!(e.code, -32602, "answer needs answers");
    env.resolve(
        &sid,
        &iid,
        "answer",
        json!({"answers": {"Which color?": "Blue"}}),
    )
    .await;
    env.wait_turns(&sid, 1).await;
    let items = env.items(&sid).await;
    let out = tool_items(&items)
        .into_iter()
        .find(|t| t.0 == "AskUserQuestion")
        .unwrap()
        .2
        .unwrap();
    assert!(out.contains("\"Which color?\"=\"Blue\""), "{out}");
    assert!(TestEnv::assistant_texts(&items).contains(&"Noted your choice.".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_approve_reject_and_auto_reject() {
    let env = TestEnv::start().await;
    let (ws, sid) = env.ready_session().await;
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": sid, "permissionMode": "plan"}),
        )
        .await;
    assert_eq!(s["permissionMode"], "plan");

    // approve: the plan file is written and the session leaves plan mode
    env.send(&sid, "t:plan make a plan", None).await;
    env.wait_status(&sid, SessionStatus::NeedsPlanReview).await;
    let (iid, inter) = env.pending(&sid).await;
    let Interaction::Plan { plan, plan_path } = inter else {
        panic!("{inter:?}")
    };
    assert!(plan.starts_with("# Add a feature"));
    assert_eq!(
        Path::new(&plan_path),
        Path::new(&ws.path).join(".multiplex/plans/add-a-feature.md")
    );
    assert_eq!(std::fs::read_to_string(&plan_path).unwrap(), plan);
    env.resolve(&sid, &iid, "approvePlan", json!({})).await;
    env.wait_turns(&sid, 1).await;
    assert_eq!(
        env.session(&sid).await.permission_mode,
        PermissionMode::AcceptEdits
    );
    assert!(
        TestEnv::assistant_texts(&env.items(&sid).await)
            .contains(&"Implementing the plan.".to_owned())
    );

    // reject: deny + interrupt → the turn ends interrupted
    env.send(&sid, "t:plan another", None).await;
    let (iid, _) = env.pending(&sid).await;
    env.resolve(&sid, &iid, "rejectPlan", json!({"message": "Try again"}))
        .await;
    let turns = env.wait_turns(&sid, 2).await;
    assert_eq!(turn_outcome(&turns[1]), TurnOutcome::Interrupted);

    // auto-reject: a queued message supersedes a pending plan, then runs
    env.send(&sid, "t:plan third", None).await;
    let (iid, _) = env.pending(&sid).await;
    let r = env
        .send(&sid, "t:plain do this instead", Some("queue"))
        .await;
    assert_eq!(r.delivery, SendDelivery::Queued);
    let turns = env.wait_turns(&sid, 4).await;
    assert_eq!(turn_outcome(&turns[2]), TurnOutcome::Interrupted);
    assert_eq!(turn_outcome(&turns[3]), TurnOutcome::Success);
    let items = env.items(&sid).await;
    let res = items
        .iter()
        .find_map(|i| match i {
            ChatItem::Interaction {
                id,
                status,
                resolution,
                ..
            } if *id == iid => Some((*status, resolution.clone().unwrap())),
            _ => None,
        })
        .unwrap();
    assert_eq!(res.0, InteractionStatus::Cancelled);
    assert_eq!(res.1.decision, Decision::RejectPlan);
    assert_eq!(
        res.1.message.as_deref(),
        Some("The user sent a new message instead.")
    );
    assert_eq!(res.1.by.client_kind, "daemon");
}

#[tokio::test(flavor = "multi_thread")]
async fn steer_receipt_and_unconsumed_steer() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;

    // A steer folded into the running turn.
    env.send(&sid, "t:steer start", None).await;
    env.until("the first reply", || async {
        TestEnv::assistant_texts(&env.items(&sid).await)
            .contains(&"Working on it.".to_owned())
            .then_some(())
    })
    .await;
    let r = env.send(&sid, "also handle errors", Some("steer")).await;
    assert_eq!(r.delivery, SendDelivery::Steer);
    let turns = env.wait_turns(&sid, 1).await;
    assert_eq!(turns.len(), 1);
    assert_eq!(turn_outcome(&turns[0]), TurnOutcome::Success);
    let items = env.items(&sid).await;
    assert_eq!(
        user_items(&items),
        vec![
            ("t:steer start".to_owned(), UserDelivery::Sent),
            ("also handle errors".to_owned(), UserDelivery::Steer)
        ]
    );
    assert!(TestEnv::assistant_texts(&items).contains(&"Got your follow-up.".to_owned()));

    // A steer the turn never consumed runs as the next turn on its own.
    env.send(&sid, "t:slow work", None).await;
    env.until("the slow turn to start", || async {
        TestEnv::assistant_texts(&env.items(&sid).await)
            .contains(&"Starting a slow task.".to_owned())
            .then_some(())
    })
    .await;
    let r = env.send(&sid, "t:plain after that", Some("steer")).await;
    assert_eq!(r.delivery, SendDelivery::Steer);
    let turns = env.wait_turns(&sid, 3).await;
    assert_eq!(turns.len(), 3);
    assert!(
        turns
            .iter()
            .all(|t| turn_outcome(t) == TurnOutcome::Success)
    );
    let items = env.items(&sid).await;
    let texts = TestEnv::assistant_texts(&items);
    let slow = texts.iter().position(|t| t == "Slow task done.").unwrap();
    let hello = texts
        .iter()
        .rposition(|t| t == "Hello from the agent.")
        .unwrap();
    assert!(slow < hello, "{texts:?}");
    // The third turn has its own checkpoints.
    let ChatItem::Turn {
        start_checkpoint,
        end_checkpoint,
        ..
    } = &turns[2]
    else {
        unreachable!()
    };
    assert!(!start_checkpoint.is_empty() && !end_checkpoint.is_empty());
    assert_eq!(env.session(&sid).await.status, SessionStatus::Idle);

    // Rolling back the turn the CLI ran for the unconsumed steer takes the
    // steer with it, although it sits inside the previous turn: the agent
    // resumes before it and never saw it.
    let ChatItem::Turn { id: t3, .. } = &turns[2] else {
        unreachable!()
    };
    env.call(
        "session.rollback",
        json!({"sessionId": sid, "turnId": t3, "restoreFiles": false}),
    )
    .await;
    let items = env.items(&sid).await;
    let users: Vec<String> = user_items(&items).into_iter().map(|u| u.0).collect();
    assert_eq!(
        users,
        vec!["t:steer start", "also handle errors", "t:slow work"],
        "the unconsumed steer went with its turn"
    );
    assert_eq!(env.turns(&sid).await.len(), 2);
    let texts = TestEnv::assistant_texts(&items);
    assert!(texts.contains(&"Slow task done.".to_owned()), "{texts:?}");
    assert_eq!(env.session(&sid).await.status, SessionStatus::Idle);
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_releases_in_order() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    let r = env.send(&sid, "t:slow first", None).await;
    assert_eq!(r.delivery, SendDelivery::Started);
    let a = env.send(&sid, "t:plain second", Some("queue")).await;
    let b = env.send(&sid, "t:plain third", Some("queue")).await;
    assert_eq!(a.delivery, SendDelivery::Queued);
    assert_eq!(b.delivery, SendDelivery::Queued);
    let s = env.session(&sid).await;
    assert_eq!(s.queued_count, 2);
    // Queued items trail the list.
    let items = env.items(&sid).await;
    let tail: Vec<_> = user_items(&items).into_iter().rev().take(2).collect();
    assert!(
        tail.iter().all(|(_, d)| *d == UserDelivery::Queued),
        "{tail:?}"
    );

    // Cancel then re-queue one.
    let c = env.send(&sid, "t:plain cancelled", Some("queue")).await;
    env.call(
        "session.cancelQueued",
        json!({"sessionId": sid, "messageId": c.message_id}),
    )
    .await;
    let turns = env.wait_turns(&sid, 3).await;
    assert_eq!(turns.len(), 3);
    let items = env.items(&sid).await;
    let users: Vec<String> = user_items(&items).into_iter().map(|u| u.0).collect();
    assert_eq!(
        users,
        vec!["t:slow first", "t:plain second", "t:plain third"]
    );
    assert!(user_items(&items).iter().all(|u| u.1 == UserDelivery::Sent));
    // Each prompt sits right before its own turn's output.
    let order: Vec<&str> = items
        .iter()
        .filter_map(|i| match i {
            ChatItem::User { .. } => Some("user"),
            ChatItem::Turn { .. } => Some("turn"),
            _ => None,
        })
        .collect();
    assert_eq!(order, vec!["user", "turn", "user", "turn", "user", "turn"]);
    assert_eq!(env.session(&sid).await.queued_count, 0);

    // With followUpBehavior=queue, auto queues while working.
    env.call("settings.update", json!({"followUpBehavior": "queue"}))
        .await;
    env.send(&sid, "t:slow again", None).await;
    let r = env.send(&sid, "t:plain auto", None).await;
    assert_eq!(r.delivery, SendDelivery::Queued);
    env.wait_turns(&sid, 5).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupt_pending_permission_and_running_turn() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.send(&sid, "t:hold build", None).await;
    env.wait_status(&sid, SessionStatus::NeedsPermission).await;
    let (iid, _) = env.pending(&sid).await;
    // Steering is impossible while an interaction is pending: it queues.
    let r = env.send(&sid, "t:plain queued behind", Some("steer")).await;
    assert_eq!(r.delivery, SendDelivery::Queued);
    env.call("session.interrupt", json!({"sessionId": sid}))
        .await;
    // The interrupted turn ends, then the queued message runs.
    let turns = env.wait_turns(&sid, 2).await;
    assert_eq!(turn_outcome(&turns[0]), TurnOutcome::Interrupted);
    assert_eq!(turn_outcome(&turns[1]), TurnOutcome::Success);
    let items = env.items(&sid).await;
    let res = items
        .iter()
        .find_map(|i| match i {
            ChatItem::Interaction {
                id,
                status,
                resolution,
                ..
            } if *id == iid => Some((*status, resolution.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(res.0, InteractionStatus::Cancelled);
    assert_eq!(
        res.1.unwrap().message.as_deref(),
        Some("Stopped by the user.")
    );
    // The end checkpoint is still taken.
    let ChatItem::Turn { end_checkpoint, .. } = &turns[0] else {
        unreachable!()
    };
    assert!(end_checkpoint.ends_with("-end"));

    // Interrupt a running (sleeping) turn.
    env.send(&sid, "t:slow long", None).await;
    env.until("the slow turn", || async {
        TestEnv::assistant_texts(&env.items(&sid).await)
            .contains(&"Starting a slow task.".to_owned())
            .then_some(())
    })
    .await;
    env.call("session.interrupt", json!({"sessionId": sid}))
        .await;
    let turns = env.wait_turns(&sid, 3).await;
    assert_eq!(turn_outcome(&turns[2]), TurnOutcome::Interrupted);
    // Interrupting an idle session is a no-op.
    env.call("session.interrupt", json!({"sessionId": sid}))
        .await;
    // The session still works afterwards.
    env.send(&sid, "t:plain still alive", None).await;
    let turns = env.wait_turns(&sid, 4).await;
    assert_eq!(turn_outcome(&turns[3]), TurnOutcome::Success);
}

#[tokio::test(flavor = "multi_thread")]
async fn rollback_restores_files_and_resets() {
    let env = TestEnv::start().await;
    let (ws, sid) = env.ready_session().await;
    let path = Path::new(&ws.path).to_path_buf();
    env.send(&sid, "t:plain one", None).await;
    env.wait_turns(&sid, 1).await;
    let sdk1 = env.session(&sid).await.sdk_session_id.unwrap();

    // Turn 2 changes files while its permission prompt is open.
    env.send(&sid, "t:hold two", None).await;
    let (iid, _) = env.pending(&sid).await;
    std::fs::write(path.join("rolled.txt"), "made in turn 2\n").unwrap();
    std::fs::write(path.join("README.md"), "# demo\n\nchanged in turn 2\n").unwrap();
    env.resolve(&sid, &iid, "allow", json!({})).await;
    let turns = env.wait_turns(&sid, 2).await;
    let ChatItem::Turn { id: t2, stats, .. } = turns[1].clone() else {
        unreachable!()
    };
    assert_eq!(stats.files, 2, "{stats:?}");
    let d = env
        .call(
            "workspace.diffTurn",
            json!({"sessionId": sid, "turnId": t2}),
        )
        .await;
    let files: Vec<&str> = d["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, vec!["README.md", "rolled.txt"]);

    // Rollback is refused while working.
    env.send(&sid, "t:hold three", None).await;
    env.pending(&sid).await;
    let e = env
        .call_err(
            "session.rollback",
            json!({"sessionId": sid, "turnId": t2, "restoreFiles": true}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    env.call("session.interrupt", json!({"sessionId": sid}))
        .await;
    env.wait_turns(&sid, 3).await;

    env.call("subscribe", json!({"topics": [format!("session:{sid}")]}))
        .await;
    env.client.drain_events().await;
    env.call(
        "session.rollback",
        json!({"sessionId": sid, "turnId": t2, "restoreFiles": true}),
    )
    .await;
    assert!(!path.join("rolled.txt").exists());
    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "# demo\n\noriginal line\n"
    );
    let mut reset = false;
    while let Some(ev) = env.client.next_event(Duration::from_millis(500)).await {
        if matches!(ev.body, EventBody::Reset) {
            reset = true;
        }
    }
    assert!(reset, "no reset event");
    let items = env.items(&sid).await;
    assert_eq!(env.turns(&sid).await.len(), 1);
    let users: Vec<String> = user_items(&items).into_iter().map(|u| u.0).collect();
    assert_eq!(
        users,
        vec!["t:plain one"],
        "the rolled-back prompts are gone"
    );
    assert!(
        items.iter().any(
            |i| matches!(i, ChatItem::Notice { title, .. } if title.starts_with("Rolled back"))
        )
    );

    // The next turn resumes from turn 1 in a forked CLI session.
    env.send(&sid, "t:plain four", None).await;
    env.wait_turns(&sid, 2).await;
    let sdk2 = env.session(&sid).await.sdk_session_id.unwrap();
    assert_ne!(sdk1, sdk2, "the CLI session must be forked");

    // Rolling back to before the first turn starts fresh.
    let turns = env.turns(&sid).await;
    let ChatItem::Turn { id: t1, .. } = &turns[0] else {
        unreachable!()
    };
    env.call(
        "session.rollback",
        json!({"sessionId": sid, "turnId": t1, "restoreFiles": false}),
    )
    .await;
    assert!(env.turns(&sid).await.is_empty());
    assert!(env.session(&sid).await.sdk_session_id.is_none());
    let e = env
        .call_err(
            "session.rollback",
            json!({"sessionId": sid, "turnId": "nope", "restoreFiles": false}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_and_restore() {
    let env = TestEnv::start().await;
    let (ws, sid) = env.ready_session().await;
    let path = Path::new(&ws.path).to_path_buf();
    env.send(&sid, "t:plain before archive", None).await;
    env.wait_turns(&sid, 1).await;
    std::fs::write(path.join("wip.txt"), "unfinished\n").unwrap();

    let e = env
        .call_err("workspace.restore", json!({"id": ws.id}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    let a = env.call("workspace.archive", json!({"id": ws.id})).await;
    assert_eq!(a["state"], "archiving");
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    assert!(!path.exists(), "the worktree is removed");
    common::git(
        &env.repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/multiplex/archive-heads/{}", ws.id),
        ],
    );
    common::git(
        &env.repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/multiplex/checkpoints/archive-{}", ws.id),
        ],
    );
    // Sending to an archived workspace fails.
    let e = env
        .call_err(
            "session.send",
            json!({"sessionId": sid, "text": "t:plain x", "clientMessageId": "z"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    // A repo with only archived workspaces can be removed later; not yet.

    let r = env.call("workspace.restore", json!({"id": ws.id})).await;
    assert_eq!(r["state"], "initializing");
    let ws2 = env.wait_ws_state(&ws.id, WorkspaceState::Ready).await;
    assert_eq!(ws2.path, ws.path);
    assert_eq!(ws2.branch, ws.branch);
    assert_eq!(
        std::fs::read_to_string(path.join("wip.txt")).unwrap(),
        "unfinished\n"
    );
    assert_eq!(
        common::git(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        ws.branch
    );
    // The session works again.
    env.send(&sid, "t:plain after restore", None).await;
    env.wait_turns(&sid, 2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_deletes_branch_when_asked() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"deleteBranchOnArchive": true, "archiveScript": "echo archived > /dev/null"}}),
    )
    .await;
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    let branches = common::git(&env.repo, &["branch", "--list", &ws.branch]);
    assert!(branches.is_empty(), "{branches}");
    // Restore recreates the branch from the archived HEAD.
    env.call("workspace.restore", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Ready).await;
    assert!(!common::git(&env.repo, &["branch", "--list", &ws.branch]).is_empty());
    // repo.remove refuses while a workspace is not archived.
    let e = env.call_err("repo.remove", json!({"id": ws.repo_id})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
}

#[tokio::test(flavor = "multi_thread")]
async fn pty_open_write_data_ack() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let r = env
        .call(
            "pty.open",
            json!({"workspaceId": ws.id, "cols": 80, "rows": 24, "command": "cat"}),
        )
        .await;
    let pty = r["ptyId"].as_str().unwrap().to_owned();
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    env.call(
        "pty.write",
        json!({"ptyId": pty, "dataB64": b64.encode("hello-pty\n")}),
    )
    .await;
    let mut out = Vec::new();
    let mut last_seq = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        let Some(ev) = env.client.next_event(Duration::from_millis(500)).await else {
            continue;
        };
        if ev.topic != Topic::pty(pty.clone()) {
            continue;
        }
        if let EventBody::Data { data_b64, seq } = ev.body {
            assert!(seq > last_seq, "seq increases");
            last_seq = seq;
            let bytes = b64.decode(data_b64).unwrap();
            env.call("pty.ack", json!({"ptyId": pty, "bytes": bytes.len()}))
                .await;
            out.extend(bytes);
            if String::from_utf8_lossy(&out).matches("hello-pty").count() >= 2 {
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&out);
    assert!(
        text.matches("hello-pty").count() >= 2,
        "echo + cat output: {text:?}"
    );
    let list = env.call("pty.list", json!({"workspaceId": ws.id})).await;
    assert_eq!(list["ptys"][0]["ptyId"], pty);
    assert_eq!(list["ptys"][0]["running"], true);
    env.call("pty.resize", json!({"ptyId": pty, "cols": 100, "rows": 30}))
        .await;
    let att = env.call("pty.attach", json!({"ptyId": pty})).await;
    let snap = b64.decode(att["snapshotB64"].as_str().unwrap()).unwrap();
    assert!(String::from_utf8_lossy(&snap).contains("hello-pty"));
    env.call("pty.close", json!({"ptyId": pty})).await;
    let e = env
        .call_err("pty.write", json!({"ptyId": pty, "dataB64": ""}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
    let e = env
        .call_err("subscribe", json!({"topics": ["pty:nope"]}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
    let e = env
        .call_err("subscribe", json!({"topics": ["bogus"]}))
        .await;
    assert_eq!(e.code, -32602);

    // workspace.runScript runs the run script in a PTY.
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"runScript": "echo run-$MULTIPLEX_PORT"}}),
    )
    .await;
    let r = env
        .call("workspace.runScript", json!({"id": ws.id, "which": "run"}))
        .await;
    let pty = r["ptyId"].as_str().unwrap().to_owned();
    let mut out = String::new();
    let mut exited = None;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while exited.is_none() && std::time::Instant::now() < deadline {
        let Some(ev) = env.client.next_event(Duration::from_millis(500)).await else {
            continue;
        };
        if ev.topic != Topic::pty(pty.clone()) {
            continue;
        }
        match ev.body {
            EventBody::Data { data_b64, .. } => {
                out.push_str(&String::from_utf8_lossy(&b64.decode(data_b64).unwrap()))
            }
            EventBody::Exit { code } => exited = Some(code),
            _ => {}
        }
    }
    assert_eq!(exited, Some(0));
    assert!(out.contains(&format!("run-{}", ws.port_base)), "{out:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn diffs() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let path = Path::new(&ws.path);
    std::fs::write(path.join("new.txt"), "a\nb\n").unwrap();
    std::fs::write(path.join("README.md"), "# demo\n\nchanged line\n").unwrap();
    let d = env
        .call(
            "workspace.diff",
            json!({"id": ws.id, "scope": "uncommitted"}),
        )
        .await;
    let files: Vec<&str> = d["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, vec!["README.md", "new.txt"]);
    assert_eq!(d["stats"]["files"], 2);
    assert_eq!(d["stats"]["additions"], 3);
    common::git(path, &["add", "-A"]);
    common::git(path, &["commit", "-q", "-m", "work"]);
    let d = env
        .call("workspace.diff", json!({"id": ws.id, "scope": "branch"}))
        .await;
    assert_eq!(d["stats"]["files"], 2);
    assert_eq!(d["base"], json!(ws.base_commit));
    let d = env
        .call(
            "workspace.diff",
            json!({"id": ws.id, "scope": "uncommitted"}),
        )
        .await;
    assert_eq!(d["stats"]["files"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_denies_pending_interactions() {
    let mut env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.send(&sid, "t:hold build", None).await;
    env.wait_status(&sid, SessionStatus::NeedsPermission).await;
    let (iid, _) = env.pending(&sid).await;
    env.send(&sid, "t:plain queued while waiting", Some("queue"))
        .await;

    env.restart().await;
    let items = env.items(&sid).await;
    let res = items
        .iter()
        .find_map(|i| match i {
            ChatItem::Interaction {
                id,
                status,
                resolution,
                ..
            } if *id == iid => Some((*status, resolution.clone().unwrap())),
            _ => None,
        })
        .unwrap();
    assert_eq!(res.0, InteractionStatus::Cancelled);
    assert_eq!(res.1.decision, Decision::Deny);
    assert_eq!(res.1.message.as_deref(), Some("Multiplex restarted"));
    let turns = env.turns(&sid).await;
    assert_eq!(turns.len(), 1);
    let ChatItem::Turn { outcome, error, .. } = &turns[0] else {
        unreachable!()
    };
    assert_eq!(*outcome, TurnOutcome::Interrupted);
    assert_eq!(error.as_deref(), Some("Multiplex restarted"));
    let s = env.session(&sid).await;
    assert_eq!(s.status, SessionStatus::Idle);
    assert_eq!(s.queued_count, 1, "the queued message survives (paused)");
    let e = env
        .call_err(
            "session.resolve",
            json!({"sessionId": sid, "interactionId": iid, "decision": "allow"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::AlreadyResolved));

    // The next explicit send runs, then the paused queue resumes.
    env.send(&sid, "t:plain after restart", None).await;
    let turns = env.wait_turns(&sid, 3).await;
    assert_eq!(turn_outcome(&turns[1]), TurnOutcome::Success);
    assert_eq!(turn_outcome(&turns[2]), TurnOutcome::Success);
    // The CLI session resumed rather than starting fresh.
    assert!(env.session(&sid).await.sdk_session_id.is_some());
}

/// A clean stop (SIGTERM) aborts the sidecar's open permission callback; the
/// interaction must still be closed as "Multiplex restarted" by the next
/// start (§2.8), not as a cancellation during shutdown.
#[tokio::test(flavor = "multi_thread")]
async fn graceful_restart_denies_pending_interactions_as_restarted() {
    let mut env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.send(&sid, "t:hold build", None).await;
    env.wait_status(&sid, SessionStatus::NeedsPermission).await;
    let (iid, _) = env.pending(&sid).await;

    env.restart_graceful().await;
    let items = env.items(&sid).await;
    let (status, res) = items
        .iter()
        .find_map(|i| match i {
            ChatItem::Interaction {
                id,
                status,
                resolution,
                ..
            } if *id == iid => Some((*status, resolution.clone().unwrap())),
            _ => None,
        })
        .unwrap();
    assert_eq!(status, InteractionStatus::Cancelled);
    assert_eq!(res.decision, Decision::Deny);
    assert_eq!(res.message.as_deref(), Some("Multiplex restarted"));
    let turns = env.turns(&sid).await;
    assert_eq!(turns.len(), 1);
    let ChatItem::Turn { outcome, error, .. } = &turns[0] else {
        unreachable!()
    };
    assert_eq!(*outcome, TurnOutcome::Interrupted);
    assert_eq!(error.as_deref(), Some("Multiplex restarted"));
    assert_eq!(env.session(&sid).await.status, SessionStatus::Idle);
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_and_agent_crash() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.send(&sid, "t:fail now", None).await;
    let turns = env.wait_turns(&sid, 1).await;
    let ChatItem::Turn { outcome, error, .. } = &turns[0] else {
        unreachable!()
    };
    assert_eq!(*outcome, TurnOutcome::Error);
    assert_eq!(error.as_deref(), Some("Reached the turn limit"));

    env.send(&sid, "t:crash please", None).await;
    let turns = env.wait_turns(&sid, 2).await;
    assert_eq!(turn_outcome(&turns[1]), TurnOutcome::Error);
    let s = env.session(&sid).await;
    assert_eq!(s.status, SessionStatus::Error);
    let items = env.items(&sid).await;
    assert!(
        items
            .iter()
            .any(|i| matches!(i, ChatItem::Notice { title, .. } if title == "The agent stopped"))
    );
    // The next send starts a new query (resuming) and works.
    env.send(&sid, "t:plain recovered", None).await;
    let turns = env.wait_turns(&sid, 3).await;
    assert_eq!(turn_outcome(&turns[2]), TurnOutcome::Success);
    assert_eq!(env.session(&sid).await.status, SessionStatus::Idle);
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_commands() {
    let env = TestEnv::start().await;
    let run = |args: &[&str]| {
        let out = std::process::Command::new(common::bin())
            .arg("cli")
            .arg("--data-dir")
            .arg(&env.data)
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, out, err) = run(&["status", "--json"]);
    assert_eq!(code, Some(0), "{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["sidecar"]["ok"], true);
    let (code, out, err) = run(&["add-repo", &env.repo.to_string_lossy()]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("added demo"), "{out}");
    let (code, out, _) = run(&["repos"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("demo"));
    let (code, out, err) = run(&["new", "demo", "t:hold build it", "--json"]);
    assert_eq!(code, Some(0), "{err}");
    let ws: Value = serde_json::from_str(&out).unwrap();
    let dir = ws["dirName"].as_str().unwrap().to_owned();
    let wid = ws["id"].as_str().unwrap().to_owned();
    let sid = env
        .until("the CLI task session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    env.wait_status(&sid, SessionStatus::NeedsPermission).await;
    let (code, out, err) = run(&["approve", &dir]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out.trim(), "allow");
    env.wait_turns(&sid, 1).await;
    let (code, out, err) = run(&["send", &dir, "t:plain from the cli"]);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(out.trim(), "started");
    env.wait_turns(&sid, 2).await;
    let (code, out, _) = run(&["tail", &dir, "--no-follow"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("[user/Sent] t:plain from the cli"), "{out}");
    assert!(out.contains("[assistant] Hello from the agent."), "{out}");
    let (code, out, _) = run(&["workspaces"]);
    assert_eq!(code, Some(0));
    // M3 integrate: list lines show W-<n>, state, branch and title.
    let short = format!("W-{}", ws["shortId"].as_i64().unwrap());
    assert!(out.contains(&short), "{out}");
    let (code, _, err) = run(&["deny", &dir]);
    assert_eq!(code, Some(4), "nothing pending: {err}");
    let (code, _, _) = run(&["send", "no-such-workspace", "x"]);
    assert_eq!(code, Some(4));
    let (code, out, _) = run(&["archive", &dir]);
    assert_eq!(code, Some(0));
    assert!(out.contains("archiving"));
    env.wait_ws_state(&wid, WorkspaceState::Archived).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn create_pr_reports_typed_errors() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    // No origin: gh may be missing (GH_MISSING) or the push fails (GIT_FAILED).
    let e = env
        .call_err(
            "workspace.createPr",
            json!({"id": ws.id, "title": "T", "body": "B", "draft": true}),
        )
        .await;
    let r = e.reason().unwrap();
    assert!(
        matches!(
            r,
            mx_proto::ErrorReason::GitFailed
                | mx_proto::ErrorReason::GhMissing
                | mx_proto::ErrorReason::GhFailed
        ),
        "{e:?}"
    );
    assert!(env.workspace(&ws.id).await.pr_url.is_none());
}
