//! Archive/restore safety and per-session call lanes: a real multiplexd, a
//! temp git repo and the compiled sidecar in scripted fake mode.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use common::TestEnv;
use mx_proto::WorkspaceState;
use serde_json::json;

fn rev(repo: &Path, r: &str) -> String {
    common::git(repo, &["rev-parse", "--verify", r])
}

/// A commit on `branch` made from the main checkout (the branch is not
/// checked out anywhere while the workspace is archived).
fn commit_on_branch(repo: &Path, branch: &str, file: &str, content: &str) -> String {
    let back = common::git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    common::git(repo, &["checkout", "-q", branch]);
    std::fs::write(repo.join(file), content).unwrap();
    common::git(repo, &["add", file]);
    common::git(repo, &["commit", "-q", "-m", "after archive"]);
    let tip = rev(repo, "HEAD");
    common::git(repo, &["checkout", "-q", &back]);
    tip
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_keeps_the_worktree_when_the_checkpoint_fails() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let path = Path::new(&ws.path).to_path_buf();
    std::fs::write(path.join("wip.txt"), "precious\n").unwrap();
    // Break the worktree's link to the repository: the checkpoint cannot be
    // saved.
    let dot_git = path.join(".git");
    let link = std::fs::read_to_string(&dot_git).unwrap();
    std::fs::write(&dot_git, "gitdir: /nonexistent/multiplex-test\n").unwrap();

    env.call("workspace.archive", json!({"id": ws.id})).await;
    let failed = env.wait_ws_state(&ws.id, WorkspaceState::Failed).await;
    let f = failed.failure.expect("a failure");
    assert_eq!(f.phase, "archive");
    assert_eq!(f.code, "GIT_FAILED", "{}", f.message);
    assert!(f.message.contains("worktree was kept"), "{}", f.message);
    assert_eq!(
        std::fs::read_to_string(path.join("wip.txt")).unwrap(),
        "precious\n",
        "the uncommitted work survives"
    );
    assert!(
        common::git(
            &env.repo,
            &[
                "for-each-ref",
                &format!("refs/multiplex/archive-heads/{}", ws.id)
            ]
        )
        .is_empty()
    );

    // Once the worktree is healthy again, the archive goes through.
    std::fs::write(&dot_git, link).unwrap();
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    assert!(!path.exists());
    rev(
        &env.repo,
        &format!("refs/multiplex/checkpoints/archive-{}", ws.id),
    );
    env.call("workspace.restore", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Ready).await;
    assert_eq!(
        std::fs::read_to_string(path.join("wip.txt")).unwrap(),
        "precious\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_the_workspaces_root_keeps_old_workspaces_working() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let (ws_b, _) = env.ready_session().await;
    let path = Path::new(&ws.path).to_path_buf();
    std::fs::write(path.join("wip.txt"), "kept\n").unwrap();
    let new_root = env.tmp.path().join("other-root");
    env.call(
        "settings.update",
        json!({"workspacesRoot": new_root.to_string_lossy()}),
    )
    .await;

    // Archive and restore of a workspace made under the old root.
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    assert!(!path.exists());
    env.call("workspace.restore", json!({"id": ws.id})).await;
    let back = env.wait_ws_state(&ws.id, WorkspaceState::Ready).await;
    assert_eq!(back.path, ws.path, "restored where it was");
    assert_eq!(
        std::fs::read_to_string(path.join("wip.txt")).unwrap(),
        "kept\n"
    );
    // Another old workspace archives too, and new ones go to the new root.
    env.call("workspace.archive", json!({"id": ws_b.id})).await;
    env.wait_ws_state(&ws_b.id, WorkspaceState::Archived).await;
    let (ws_c, _) = env.ready_session().await;
    assert!(
        Path::new(&ws_c.path).starts_with(std::fs::canonicalize(&new_root).unwrap()),
        "{}",
        ws_c.path
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_keeps_commits_made_after_the_archive() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let path = Path::new(&ws.path).to_path_buf();
    std::fs::write(path.join("wip.txt"), "uncommitted\n").unwrap();
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    let archived = rev(
        &env.repo,
        &format!("refs/multiplex/archive-heads/{}", ws.id),
    );

    let tip = commit_on_branch(&env.repo, &ws.branch, "later.txt", "later\n");
    assert_ne!(tip, archived);

    env.call("workspace.restore", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Ready).await;
    assert_eq!(
        rev(&env.repo, &format!("refs/heads/{}", ws.branch)),
        tip,
        "the branch is not rewound"
    );
    assert_eq!(rev(&path, "HEAD"), tip);
    assert_eq!(
        std::fs::read_to_string(path.join("later.txt")).unwrap(),
        "later\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("wip.txt")).unwrap(),
        "uncommitted\n",
        "the archived uncommitted work is re-applied"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_refuses_when_archived_changes_conflict_with_new_commits() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let path = Path::new(&ws.path).to_path_buf();
    std::fs::write(path.join("README.md"), "mine, uncommitted\n").unwrap();
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    let tip = commit_on_branch(&env.repo, &ws.branch, "README.md", "theirs, committed\n");

    // M3: refused up front with kind branchMoved (the app offers a new
    // branch); nothing changes.
    let e = env
        .call_err("workspace.restore", json!({"id": ws.id}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    let data = e.data.clone().unwrap();
    assert_eq!(data["kind"], "branchMoved");
    assert_eq!(data["suggestedBranch"], format!("{}-2", ws.branch).as_str());
    assert!(e.message.contains("new commits"), "{}", e.message);
    assert_eq!(env.workspace(&ws.id).await.state, WorkspaceState::Archived);
    assert_eq!(rev(&env.repo, &format!("refs/heads/{}", ws.branch)), tip);
    assert!(!path.exists(), "nothing half-restored is left behind");
    // The archived state is still there.
    rev(
        &env.repo,
        &format!("refs/multiplex/checkpoints/archive-{}", ws.id),
    );

    // Put the branch back where it was archived: the restore is exact.
    let archived = rev(
        &env.repo,
        &format!("refs/multiplex/archive-heads/{}", ws.id),
    );
    common::git(
        &env.repo,
        &[
            "update-ref",
            &format!("refs/heads/{}", ws.branch),
            &archived,
        ],
    );
    env.call("workspace.restore", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Ready).await;
    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "mine, uncommitted\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_reports_a_pruned_archive() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"deleteBranchOnArchive": true}}),
    )
    .await;
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    // What checkpoint retention does after 30 days.
    for r in [
        format!("refs/multiplex/checkpoints/archive-{}", ws.id),
        format!("refs/multiplex/archive-heads/{}", ws.id),
    ] {
        common::git(&env.repo, &["update-ref", "-d", &r]);
    }
    let e = env
        .call_err("workspace.restore", json!({"id": ws.id}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    assert_eq!(e.data.clone().unwrap()["kind"], "branchMissing");
    assert!(e.message.contains("pruned"), "{}", e.message);
    assert_eq!(env.workspace(&ws.id).await.state, WorkspaceState::Archived);
    assert!(common::git(&env.repo, &["branch", "--list", &ws.branch]).is_empty());
}

/// A slow `session.*` call (here: a send waiting for an agent that never
/// becomes ready) holds up only its own session's calls.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_session_call_does_not_block_other_sessions() {
    let dir = tempfile::Builder::new()
        .prefix("mxa")
        .tempdir_in("/tmp")
        .unwrap();
    let agent = dir.path().join("mx-agent");
    std::fs::write(&agent, "#!/bin/sh\nexec cat > /dev/null\n").unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = TestEnv::start_with(
        common::SCRIPT,
        vec![(
            "MX_AGENT_PATH".to_owned(),
            agent.to_string_lossy().into_owned(),
        )],
    )
    .await;
    let (ws, a) = env.ready_session().await;
    let b = env
        .call("session.create", json!({"workspaceId": ws.id}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let client = &env.client;
    let slow = client.call_value(
        "session.send",
        json!({"sessionId": a, "text": "t:plain hi", "clientMessageId": "slow-1"}),
    );
    let fast = async {
        // Let the send reach its lane first.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = Instant::now();
        let r = client
            .call_value(
                "session.setConfig",
                json!({"sessionId": b, "permissionMode": "plan"}),
            )
            .await;
        (r, started.elapsed())
    };
    tokio::select! {
        r = slow => panic!("the send should still be waiting for the agent: {r:?}"),
        (r, took) = fast => {
            let s = r.expect("setConfig on another session");
            assert_eq!(s["permissionMode"], "plan");
            assert!(took < Duration::from_secs(3), "took {took:?}");
        }
    }
}
