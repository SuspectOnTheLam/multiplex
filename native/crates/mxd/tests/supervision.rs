//! Process-level behaviour: sidecar supervision and restart budget, idle
//! exit, `serve --detach`.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::TestEnv;
use mx_proto::{ChatItem, SessionStatus, TurnOutcome, WorkspaceState};
use serde_json::json;

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn children_named(pid: u32, name: &str) -> Vec<i32> {
    let out = Command::new("pgrep")
        .args(["-P", &pid.to_string(), name])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

fn daemon_pid(env: &TestEnv) -> u32 {
    std::fs::read_to_string(env.data.join("multiplexd.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_sidecar_degrades_gracefully() {
    // An "agent" that refuses to start: every attempt fails, then the
    // restart budget runs out.
    let dir = tempfile::Builder::new()
        .prefix("mxa")
        .tempdir_in("/tmp")
        .unwrap();
    let agent = dir.path().join("mx-agent");
    write_exec(
        &agent,
        "#!/bin/sh\nread line\necho '{\"ready\":false,\"protocol\":\"mx-sidecar-v1\",\"version\":\"0\",\"error\":\"broken on purpose\"}'\nexit 2\n",
    );
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![(
            "MX_AGENT_PATH".to_owned(),
            agent.to_string_lossy().into_owned(),
        )],
    )
    .await;
    assert!(!env.hello.sidecar.ok);
    assert!(
        env.hello
            .sidecar
            .error
            .as_deref()
            .unwrap_or("")
            .contains("broken on purpose"),
        "{:?}",
        env.hello.sidecar
    );
    // Local features still work.
    let (ws, sid) = env.ready_session().await;
    assert_eq!(ws.state, WorkspaceState::Ready);
    let e = env
        .call_err(
            "session.send",
            json!({"sessionId": sid, "text": "t:plain hi", "clientMessageId": "a"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::AgentUnavailable));
    assert!(env.items(&sid).await.is_empty(), "nothing is persisted");
    // After the budget (3 restarts per 60 s) the daemon stops trying.
    let msg = env
        .until("the restart budget to run out", || async {
            let c = mxd::client::Client::connect(&env.data.join("multiplexd.sock"))
                .await
                .ok()?;
            let h = c
                .hello(mx_proto::local::ClientKind::Test, "probe")
                .await
                .ok()?;
            h.sidecar.error.filter(|e| e.contains("restarted 3 times"))
        })
        .await;
    assert!(msg.contains("giving up"), "{msg}");
    let e = env
        .call_err(
            "session.send",
            json!({"sessionId": sid, "text": "t:plain hi", "clientMessageId": "b"}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::AgentUnavailable));
}

#[tokio::test(flavor = "multi_thread")]
async fn sidecar_crash_is_restarted_and_sessions_recover() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.send(&sid, "t:hold build", None).await;
    env.wait_status(&sid, SessionStatus::NeedsPermission).await;
    let pid = daemon_pid(&env);
    let agents = children_named(pid, "mx-agent");
    assert_eq!(agents.len(), 1, "one sidecar serves all sessions");
    unsafe {
        libc::kill(agents[0], libc::SIGKILL);
    }
    // The turn ends in error and the session shows it.
    let turns = env.wait_turns(&sid, 1).await;
    let ChatItem::Turn { outcome, .. } = &turns[0] else {
        unreachable!()
    };
    assert_eq!(*outcome, TurnOutcome::Error);
    assert_eq!(env.session(&sid).await.status, SessionStatus::Error);
    // A new sidecar comes up and the session resumes on it.
    let new_agent = env
        .until("a restarted sidecar", || async {
            let a = children_named(pid, "mx-agent");
            (a.len() == 1 && a[0] != agents[0]).then_some(a[0])
        })
        .await;
    assert_ne!(new_agent, agents[0]);
    env.send(&sid, "t:plain after the crash", None).await;
    let turns = env.wait_turns(&sid, 2).await;
    let ChatItem::Turn { outcome, .. } = &turns[1] else {
        unreachable!()
    };
    assert_eq!(*outcome, TurnOutcome::Success);
    assert_eq!(env.session(&sid).await.status, SessionStatus::Idle);
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_exit_and_detach() {
    let tmp = tempfile::Builder::new()
        .prefix("mxi")
        .tempdir_in("/tmp")
        .unwrap();
    let data = std::fs::canonicalize(tmp.path()).unwrap().join("data");
    let script = tmp.path().join("script.json");
    std::fs::write(&script, common::SCRIPT).unwrap();
    // --detach starts the daemon in the background and returns once it answers.
    let out = Command::new(common::bin())
        .args(["serve", "--detach", "--data-dir"])
        .arg(&data)
        .env("MX_AGENT_PATH", common::agent_path())
        .env("MX_AGENT_SCRIPT", &script)
        .env("MULTIPLEX_INTERNAL_SKIP_SHELL_ENV", "1")
        .env("MULTIPLEX_IDLE_EXIT_SECS", "2")
        .env("MULTIPLEX_API_URL", "http://127.0.0.1:9")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let socket = data.join("multiplexd.sock");
    assert!(socket.exists());
    let pid: i32 = std::fs::read_to_string(data.join("multiplexd.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Running again is a no-op.
    let again = Command::new(common::bin())
        .args(["serve", "--detach", "--data-dir"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(again.status.success());
    assert!(String::from_utf8_lossy(&again.stdout).contains("already running"));
    // A connected client keeps it alive.
    {
        let (_c, _h) =
            mxd::client::Client::connect_hello(&socket, mx_proto::local::ClientKind::Test, "t")
                .await
                .unwrap();
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "alive while a client is connected"
        );
    }
    // With no clients and nothing running, it exits and cleans up.
    let deadline = Instant::now() + Duration::from_secs(20);
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "the daemon did not exit when idle"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!socket.exists(), "socket removed");
    assert!(!data.join("multiplexd.pid").exists(), "pidfile removed");
    let log = std::fs::read_to_string(data.join("logs/multiplexd.log")).unwrap();
    assert!(log.contains("idle for"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_socket_and_pidfile_after_a_crash() {
    let mut env = TestEnv::start().await;
    let repo = env.repo_id().await;
    env.kill();
    // The socket file and pidfile are left behind by SIGKILL.
    assert!(env.data.join("multiplexd.sock").exists());
    env.restart().await;
    assert!(env.hello.sidecar.ok);
    assert_eq!(env.state().await.repos[0].id, repo);
}
