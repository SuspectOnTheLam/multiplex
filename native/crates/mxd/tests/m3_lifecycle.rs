//! M3 lifecycle (protocols §5.4.1): create sources, setup control, archive
//! keeping `.multiplex/`, restore to a new branch, delete, env layering,
//! clone errors, branch renames. A real multiplexd on a temp data dir, temp
//! git repos, the scripted sidecar and a fake gh.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{SCRIPT, TestEnv, git};
use mx_proto::{ErrorReason, WorkspaceState};
use serde_json::{Value, json};

fn reason(e: &mx_proto::ErrorObject) -> Option<ErrorReason> {
    e.reason()
}

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(|k| k.as_str())
        .map(str::to_owned)
}

/// A bare `origin` for the test repo, with `main` pushed.
fn with_origin(env: &TestEnv) -> PathBuf {
    let origin = env.base().join("origin.git");
    git(
        &env.base(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(
        &env.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&env.repo, &["push", "-q", "origin", "main"]);
    git(&env.repo, &["fetch", "-q", "origin"]);
    origin
}

/// Pushes a commit (on top of main) from a scratch clone to `refspec`.
fn push_commit(env: &TestEnv, origin: &Path, refspec: &str, file: &str) -> String {
    let scratch = env.base().join(format!("scratch-{}", mxd::new_id()));
    git(
        &env.base(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            scratch.to_str().unwrap(),
        ],
    );
    std::fs::write(scratch.join(file), "from the remote\n").unwrap();
    git(&scratch, &["add", file]);
    git(&scratch, &["commit", "-q", "-m", "remote work"]);
    let sha = git(&scratch, &["rev-parse", "HEAD"]);
    git(
        &scratch,
        &["push", "-q", "origin", &format!("HEAD:{refspec}")],
    );
    sha
}

/// A fake gh answering `pr view 7` (a fork PR), `pr list`, `api user` and
/// `issue view 3`.
fn fake_gh(dir: &Path) -> PathBuf {
    let gh = dir.join("bin/gh");
    std::fs::create_dir_all(gh.parent().unwrap()).unwrap();
    let log = dir.join("gh.log");
    let body = format!(
        r#"#!/bin/sh
echo "$*" >> '{log}'
case "$1 $2 $3" in
  "pr view 7")
    echo '{{"number":7,"url":"https://github.com/o/r/pull/7","title":"Add fork feature","headRefName":"feature","baseRefName":"main","isCrossRepository":true,"headRepositoryOwner":{{"login":"someone"}},"state":"OPEN"}}' ;;
  "pr view 8")
    echo '{{"number":8,"url":"https://github.com/o/r/pull/8","title":"Same repo","headRefName":"same-repo","baseRefName":"main","isCrossRepository":false,"headRepositoryOwner":{{"login":"o"}},"state":"MERGED"}}' ;;
  "issue view 3")
    echo '{{"number":3,"title":"Crash on save","author":{{"login":"ann"}},"labels":[{{"name":"bug"}}],"state":"OPEN","url":"https://github.com/o/r/issues/3","updatedAt":"2026-01-02T03:04:05Z","body":"Saving twice crashes.","comments":[]}}' ;;
  "issue list --state")
    echo '[{{"number":3,"title":"Crash on save","author":{{"login":"ann"}},"labels":[],"state":"OPEN","url":"u","updatedAt":"2026-01-02T03:04:05Z"}}]' ;;
  "pr list --state")
    echo '[]' ;;
  "api user ")
    echo '{{"login":"Octo-Cat"}}' ;;
  *)
    echo "no pull requests found" >&2; exit 1 ;;
esac
"#,
        log = log.display()
    );
    std::fs::write(&gh, body).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    gh
}

async fn start_with_gh() -> (TestEnv, tempfile::TempDir) {
    let dir = tempfile::Builder::new()
        .prefix("mxgh")
        .tempdir_in("/tmp")
        .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let gh = fake_gh(&root);
    let env = TestEnv::start_with(
        SCRIPT,
        vec![
            (
                "MULTIPLEX_GH_PATH".into(),
                gh.to_string_lossy().into_owned(),
            ),
            ("MULTIPLEX_INTERNAL_AUTORENAME".into(), "1".into()),
        ],
    )
    .await;
    (env, dir)
}

async fn create(env: &TestEnv, params: Value) -> String {
    let ws = env.call("workspace.create", params).await;
    ws["id"].as_str().unwrap().to_owned()
}

fn has(features: &[String], f: &str) -> bool {
    features.iter().any(|x| x == f)
}

#[tokio::test(flavor = "multi_thread")]
async fn features_are_listed() {
    let env = TestEnv::start().await;
    for f in [
        "repoMeta",
        "clone",
        "createFrom",
        "env",
        "setupControl",
        "workspaceDelete",
        "restoreNewBranch",
        "bulkArchive",
        "targetBranch",
        "branchRename",
        "github",
        "draftAttachments",
        "disk",
        "cities",
    ] {
        assert!(
            has(&env.hello.features, f),
            "{f} missing: {:?}",
            env.hello.features
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn create_from_a_branch_and_branch_checked_out() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    git(&env.repo, &["branch", "existing"]);
    // main is checked out in the main checkout.
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "branch", "branch": "main"}}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::BranchCheckedOut), "{e:?}");
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "branch", "branch": "nope"}}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::NotFound));

    let wid = create(
        &env,
        json!({"repoId": repo, "source": {"kind": "branch", "branch": "existing"}}),
    )
    .await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(ws.branch, "existing");
    let intro = ws.intro.unwrap();
    assert!(!intro.created_branch);
    assert_eq!(intro.branched_from, "existing");
    assert_eq!(intro.copied_files, 1, "the ignored .env is copied");
    assert_eq!(
        git(Path::new(&ws.path), &["rev-parse", "--abbrev-ref", "HEAD"]),
        "existing"
    );
    // Now the branch is taken by that workspace.
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "branch", "branch": "existing"}}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::BranchCheckedOut));
}

#[tokio::test(flavor = "multi_thread")]
async fn create_from_a_remote_branch_and_fetch() {
    let env = TestEnv::start().await;
    let origin = with_origin(&env);
    let repo = env.repo_id().await;
    let sha = push_commit(&env, &origin, "refs/heads/remote-only", "remote.txt");
    // Not fetched yet: the pre-create fetch brings it in.
    let wid = create(
        &env,
        json!({"repoId": repo, "source": {"kind": "remoteBranch", "branch": "origin/remote-only"}}),
    )
    .await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(ws.branch, "remote-only");
    let intro = ws.intro.unwrap();
    assert_eq!(intro.branched_from, "origin/remote-only");
    assert_eq!(serde_json::to_value(intro.fetch).unwrap(), json!("ok"));
    assert_eq!(git(Path::new(&ws.path), &["rev-parse", "HEAD"]), sha);
    assert_eq!(
        git(
            &env.repo,
            &["rev-parse", "--abbrev-ref", "remote-only@{upstream}"]
        ),
        "origin/remote-only"
    );

    // A broken remote: the fetch fails, a toast warns, the create goes on.
    git(
        &env.repo,
        &[
            "remote",
            "set-url",
            "origin",
            "/nonexistent/multiplex-test.git",
        ],
    );
    let wid = create(
        &env,
        json!({"repoId": repo, "title": "After a failed fetch"}),
    )
    .await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(
        serde_json::to_value(ws.intro.unwrap().fetch).unwrap(),
        json!("failed")
    );
    // fetch: false skips it.
    let wid = create(
        &env,
        json!({"repoId": repo, "title": "No fetch", "fetch": false}),
    )
    .await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(
        serde_json::to_value(ws.intro.unwrap().fetch).unwrap(),
        json!("skipped")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn create_from_a_fork_pr_and_a_merged_pr() {
    let (env, _gh) = start_with_gh().await;
    let origin = with_origin(&env);
    let repo = env.repo_id().await;
    let fork_sha = push_commit(&env, &origin, "refs/pull/7/head", "fork.txt");
    let wid = create(
        &env,
        json!({"repoId": repo, "source": {"kind": "pr", "number": 7}}),
    )
    .await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(ws.branch, "pr-7-add-fork-feature");
    assert_eq!(ws.title, "Add fork feature");
    assert_eq!(ws.target_branch, "main");
    assert_eq!(git(Path::new(&ws.path), &["rev-parse", "HEAD"]), fork_sha);
    let linked = ws.linked_pr.unwrap();
    assert_eq!(linked.number, 7);
    assert_eq!(ws.intro.unwrap().branched_from, "PR #7");
    match ws.source.unwrap() {
        mx_proto::m3::lifecycle::WorkspaceSource::Pr { fork, head_ref, .. } => {
            assert!(fork);
            assert_eq!(head_ref, "feature");
        }
        s => panic!("source {s:?}"),
    }
    // The temporary ref is gone.
    assert!(git(&env.repo, &["for-each-ref", "refs/multiplex/pr/"]).is_empty());

    // A merged same-repo PR whose branch was deleted: pull/8/head is used.
    let merged_sha = push_commit(&env, &origin, "refs/pull/8/head", "merged.txt");
    let wid = create(
        &env,
        json!({"repoId": repo, "source": {"kind": "pr", "number": 8}}),
    )
    .await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(git(Path::new(&ws.path), &["rev-parse", "HEAD"]), merged_sha);

    // A same-repo PR whose branch exists is tracked under its own name.
    let sha = push_commit(&env, &origin, "refs/heads/same-repo", "same.txt");
    git(&env.repo, &["fetch", "-q", "origin"]);
    let wid2 = create(
        &env,
        json!({"repoId": repo, "source": {"kind": "pr", "number": 8}, "fetch": false}),
    )
    .await;
    let ws2 = env.wait_ws_state(&wid2, WorkspaceState::Ready).await;
    assert_eq!(ws2.branch, "same-repo");
    assert_eq!(git(Path::new(&ws2.path), &["rev-parse", "HEAD"]), sha);
}

#[tokio::test(flavor = "multi_thread")]
async fn create_from_an_issue_with_draft_attachments() {
    let (env, _gh) = start_with_gh().await;
    let repo = env.repo_id().await;
    let issues = env.call("github.issues", json!({"repoId": repo})).await;
    assert_eq!(issues["issues"][0]["number"], 3);
    let att = env
        .call(
            "draft.addAttachment",
            json!({"name": "notes.txt", "source": {"kind": "text", "text": "remember this"}}),
        )
        .await;
    let att_id = att["id"].as_str().unwrap().to_owned();
    assert!(att["path"].as_str().unwrap().starts_with("draft:"));
    let wid = create(
        &env,
        json!({
            "repoId": repo,
            "task": "t:plain fix it",
            "attachments": [att_id],
            "source": {"kind": "issue", "provider": "github", "key": "#3", "title": "Crash on save", "url": "https://github.com/o/r/issues/3"}
        }),
    )
    .await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(ws.branch, "3-crash-save", "stop words drop out");
    let moved = Path::new(&ws.path).join(format!(".multiplex/attachments/{att_id}"));
    assert!(moved.is_dir(), "the draft moved into the worktree");
    // The task carries the issue (body read through gh) and the attachment.
    let sid = env
        .until("the task's session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    let items = env.wait_turns(&sid, 1).await;
    let _ = items;
    let all = env.items(&sid).await;
    let user = all
        .iter()
        .find_map(|i| match i {
            mx_proto::ChatItem::User {
                text, attachments, ..
            } => Some((text.clone(), attachments.clone())),
            _ => None,
        })
        .expect("a user item");
    assert!(
        user.0.contains("<issue provider=\"github\" key=\"#3\""),
        "{}",
        user.0
    );
    assert!(user.0.contains("Saving twice crashes."), "{}", user.0);
    assert!(
        format!("{:?}", user.1).contains(&att_id),
        "attachments: {:?}",
        user.1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_failure_is_not_blocking_and_setup_control() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": "echo setting up; echo $MULTIPLEX_WORKSPACE_SHORT_ID; exit 3"}}),
    )
    .await;
    let wid = create(&env, json!({"repoId": repo, "task": "t:plain go"})).await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let setup = ws.setup.clone().unwrap();
    assert_eq!(serde_json::to_value(setup.state).unwrap(), json!("failed"));
    assert_eq!(setup.exit_code, Some(3));
    assert!(ws.failure.is_none());
    // The task was still sent.
    let sid = env
        .until("the task's session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    env.wait_turns(&sid, 1).await;
    // The log.
    let log = env.call("workspace.setupLog", json!({"id": wid})).await;
    let text = log["text"].as_str().unwrap();
    assert!(text.contains("setting up"), "{text}");
    assert!(text.contains(&format!("W-{}", ws.short_id)), "{text}");
    assert_eq!(log["truncated"], false);

    // Rerun: a long script, single-flight, then stopped.
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": "echo long; sleep 30"}}),
    )
    .await;
    let run = env.call("workspace.setupRun", json!({"id": wid})).await;
    assert_eq!(run["state"], "running");
    let e = env.call_err("workspace.setupRun", json!({"id": wid})).await;
    assert_eq!(kind(&e).as_deref(), Some("running"));
    env.call("workspace.setupStop", json!({"id": wid})).await;
    let ws = env
        .until("setup cancelled", || async {
            let w = env.workspace(&wid).await;
            w.setup
                .as_ref()
                .is_some_and(|s| serde_json::to_value(s.state).unwrap() == json!("cancelled"))
                .then_some(w)
        })
        .await;
    assert_eq!(ws.state, WorkspaceState::Ready);
    let e = env
        .call_err("workspace.setupStop", json!({"id": wid}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("notRunning"));

    // No script.
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": ""}}),
    )
    .await;
    let e = env.call_err("workspace.setupRun", json!({"id": wid})).await;
    assert_eq!(kind(&e).as_deref(), Some("noScript"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_setup_is_interrupted_by_a_restart() {
    let mut env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"setupScript": "sleep 60"}}),
    )
    .await;
    env.call("workspace.setupRun", json!({"id": ws.id})).await;
    env.restart().await;
    let w = env
        .until("interrupted", || async {
            let w = env.workspace(&ws.id).await;
            w.setup
                .as_ref()
                .is_some_and(|s| serde_json::to_value(s.state).unwrap() == json!("interrupted"))
                .then_some(w)
        })
        .await;
    assert_eq!(w.state, WorkspaceState::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_keeps_multiplex_and_restore_brings_it_back() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let path = PathBuf::from(&ws.path);
    std::fs::write(path.join(".multiplex/plans/plan.md"), "# The plan\n").unwrap();
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"archiveScript": "echo archiving; exit 4"}}),
    )
    .await;
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    let kept = env
        .data
        .join(format!("archived/{}/scratch/plans/plan.md", ws.id));
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "# The plan\n");
    // The failed archive script's log is still readable.
    let log = env
        .call(
            "workspace.setupLog",
            json!({"id": ws.id, "which": "archive"}),
        )
        .await;
    assert!(log["text"].as_str().unwrap().contains("archiving"), "{log}");

    env.call("workspace.restore", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Ready).await;
    assert_eq!(
        std::fs::read_to_string(path.join(".multiplex/plans/plan.md")).unwrap(),
        "# The plan\n"
    );
    assert!(!kept.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_refuses_a_merge_in_progress_unless_discarded() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let path = PathBuf::from(&ws.path);
    // A conflicting merge in the worktree.
    git(&env.repo, &["checkout", "-q", "-b", "other"]);
    std::fs::write(env.repo.join("README.md"), "theirs\n").unwrap();
    git(&env.repo, &["commit", "-q", "-am", "theirs"]);
    git(&env.repo, &["checkout", "-q", "main"]);
    std::fs::write(path.join("README.md"), "mine\n").unwrap();
    git(&path, &["commit", "-q", "-am", "mine"]);
    let out = std::process::Command::new("git")
        .current_dir(&path)
        .args([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@e",
            "merge",
            "other",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success(), "the merge conflicts");

    let e = env
        .call_err("workspace.archive", json!({"id": ws.id}))
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::GitBusy), "{e:?}");
    assert_eq!(env.workspace(&ws.id).await.state, WorkspaceState::Ready);
    env.call(
        "workspace.archive",
        json!({"id": ws.id, "discardOperation": true}),
    )
    .await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_to_a_new_branch_when_the_branch_moved() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let path = PathBuf::from(&ws.path);
    std::fs::write(path.join("README.md"), "mine, uncommitted\n").unwrap();
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    // Someone commits a conflicting change on the branch.
    git(&env.repo, &["checkout", "-q", &ws.branch]);
    std::fs::write(env.repo.join("README.md"), "theirs\n").unwrap();
    git(&env.repo, &["commit", "-q", "-am", "theirs"]);
    git(&env.repo, &["checkout", "-q", "main"]);

    let e = env
        .call_err("workspace.restore", json!({"id": ws.id}))
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    assert_eq!(kind(&e).as_deref(), Some("branchMoved"));
    let suggested = e.data.as_ref().unwrap()["suggestedBranch"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(suggested, format!("{}-2", ws.branch));

    env.call("workspace.restore", json!({"id": ws.id, "newBranch": true}))
        .await;
    let back = env.wait_ws_state(&ws.id, WorkspaceState::Ready).await;
    assert_eq!(back.branch, suggested);
    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "mine, uncommitted\n"
    );

    // Checked out elsewhere.
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    git(&env.repo, &["checkout", "-q", &back.branch]);
    let e = env
        .call_err("workspace.restore", json!({"id": ws.id}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("checkedOut"));
    git(&env.repo, &["checkout", "-q", "main"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_is_only_for_archived_or_failed_and_cleans_up() {
    let env = TestEnv::start().await;
    let (ws, sid) = env.ready_session().await;
    let e = env.call_err("workspace.delete", json!({"id": ws.id})).await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    env.call("workspace.delete", json!({"id": ws.id})).await;
    let st = env.state().await;
    assert!(st.workspaces.iter().all(|w| w.id != ws.id));
    assert!(st.sessions.iter().all(|s| s.id != sid));
    assert!(
        git(
            &env.repo,
            &[
                "for-each-ref",
                &format!("refs/multiplex/archive-heads/{}", ws.id)
            ]
        )
        .is_empty()
    );
    assert!(
        env.repo.join("README.md").is_file(),
        "the main checkout is untouched"
    );
    let e = env.call_err("workspace.delete", json!({"id": ws.id})).await;
    assert_eq!(reason(&e), Some(ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_stops_a_running_setup_and_keeps_the_task() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let pid_file = env.base().join("setup.pid");
    // A setup that ignores SIGTERM (so the stop needs its SIGKILL) and
    // would otherwise run for five minutes.
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": format!(
            "trap '' TERM; echo $$ > '{}'; echo installing; sleep 300",
            pid_file.display()
        )}}),
    )
    .await;
    let wid = create(&env, json!({"repoId": repo, "task": "t:plain go"})).await;
    env.until("setup running", || async {
        let w = env.workspace(&wid).await;
        (w.state == WorkspaceState::SettingUp
            && w.setup
                .as_ref()
                .is_some_and(|s| serde_json::to_value(s.state).unwrap() == json!("running"))
            && pid_file.is_file())
        .then_some(())
    })
    .await;
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    // Delete answers at once: a workspace being set up isn't deletable.
    let started = std::time::Instant::now();
    let e = env.call_err("workspace.delete", json!({"id": wid})).await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    assert!(started.elapsed() < Duration::from_secs(3), "delete waited");

    // Archive stops the setup (SIGTERM is ignored, so SIGKILL) and goes on.
    let ws = env.call("workspace.archive", json!({"id": wid})).await;
    assert_eq!(ws["state"], "archiving");
    let ws = env.wait_ws_state(&wid, WorkspaceState::Archived).await;
    assert_eq!(
        serde_json::to_value(ws.setup.as_ref().unwrap().state).unwrap(),
        json!("cancelled")
    );
    // The setup process is gone.
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .unwrap()
        .success();
    assert!(!alive, "the setup script still runs");
    // The task wasn't sent to an agent that would be stopped at once.
    assert!(ws.active_session_id.is_none());

    // Restoring finishes the create: the pending task is sent then.
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": ""}}),
    )
    .await;
    env.call("workspace.restore", json!({"id": wid})).await;
    env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let sid = env
        .until("the task's session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    env.wait_turns(&sid, 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_skips_a_setup_that_has_not_started() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let marker = env.base().join("setup-ran");
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": format!("touch '{}'", marker.display())}}),
    )
    .await;
    // Archive right away: the create is still before (or in) its setup.
    let wid = create(&env, json!({"repoId": repo})).await;
    env.call("workspace.archive", json!({"id": wid})).await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Archived).await;
    assert!(ws.failure.is_none(), "{:?}", ws.failure);
    assert!(ws.active_session_id.is_none());
    // Usually the archive comes before the setup step, which is then
    // skipped; when the create was faster, the script simply ran.
    if ws
        .setup
        .as_ref()
        .is_some_and(|s| serde_json::to_value(s.state).unwrap() == json!("cancelled"))
    {
        assert!(!marker.exists(), "a skipped setup ran");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_archive_restore_and_target_branch() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let a = create(&env, json!({"repoId": repo, "title": "A"})).await;
    let b = create(&env, json!({"repoId": repo, "title": "B"})).await;
    env.wait_ws_state(&a, WorkspaceState::Ready).await;
    env.wait_ws_state(&b, WorkspaceState::Ready).await;
    git(&env.repo, &["branch", "release"]);
    let w = env
        .call(
            "workspace.setTargetBranch",
            json!({"id": a, "branch": "release"}),
        )
        .await;
    assert_eq!(w["targetBranch"], "release");
    let w = env
        .call(
            "workspace.setTargetBranch",
            json!({"id": a, "branch": null}),
        )
        .await;
    assert_eq!(w["targetBranch"], "main");
    let e = env
        .call_err(
            "workspace.setTargetBranch",
            json!({"id": a, "branch": "nope"}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::NotFound));

    let r = env
        .call("workspace.archiveMany", json!({"ids": [a, b, "missing"]}))
        .await;
    let results = r["results"].as_array().unwrap();
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["ok"], true);
    assert_eq!(results[2]["ok"], false);
    assert_eq!(results[2]["error"]["reason"], "NOT_FOUND");
    env.wait_ws_state(&a, WorkspaceState::Archived).await;
    env.wait_ws_state(&b, WorkspaceState::Archived).await;
    let e = env
        .call_err(
            "workspace.setTargetBranch",
            json!({"id": a, "branch": "main"}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    env.call("workspace.restoreMany", json!({"ids": [a, b]}))
        .await;
    env.wait_ws_state(&a, WorkspaceState::Ready).await;
    env.wait_ws_state(&b, WorkspaceState::Ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn env_layering_and_secrets() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let user_file = env.base().join("user.env");
    std::fs::write(&user_file, "export FROM_FILE=user-file\nSHARED=user-file\n").unwrap();
    std::fs::write(
        env.repo.join(".env.shared"),
        "SHARED=repo-file\nREPO_FILE='yes'\n",
    )
    .unwrap();
    let e = env
        .call_err(
            "env.set",
            json!({"scope": "user", "vars": [{"key": "MULTIPLEX_PORT", "value": "1"}]}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err(
            "env.set",
            json!({"scope": "user", "vars": [{"key": "1BAD", "value": "1"}]}),
        )
        .await;
    assert_eq!(e.code, -32602);
    env.call(
        "env.set",
        json!({"scope": "user", "files": [user_file.to_string_lossy()],
               "vars": [{"key": "SHARED", "value": "user"}, {"key": "TOKEN", "value": "s3cret", "secret": true},
                        {"key": "GONE", "value": "x"}]}),
    )
    .await;
    let cfg = env
        .call(
            "env.set",
            json!({"scope": "repo", "repoId": ws.repo_id, "files": [".env.shared"],
                   "vars": [{"key": "SHARED", "value": "repo"}], "unset": ["GONE"]}),
        )
        .await;
    assert_eq!(cfg["unset"], json!(["GONE"]));
    let user = env.call("env.get", json!({"scope": "user"})).await;
    let token = user["vars"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == "TOKEN")
        .unwrap();
    assert_eq!(token["secret"], true);
    assert!(token.get("value").is_none(), "a secret is never returned");
    // Updating without a value keeps the secret.
    env.call(
        "env.set",
        json!({"scope": "user", "vars": [{"key": "TOKEN", "secret": true}]}),
    )
    .await;

    let r = env.call("env.resolve", json!({"workspaceId": ws.id})).await;
    let find = |k: &str| {
        r["vars"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == k)
            .cloned()
    };
    assert_eq!(find("SHARED").unwrap()["source"], "repo");
    assert_eq!(find("SHARED").unwrap()["value"], "repo");
    assert_eq!(find("FROM_FILE").unwrap()["source"], "userFile");
    assert_eq!(find("REPO_FILE").unwrap()["source"], "repoFile");
    assert_eq!(find("TOKEN").unwrap()["secret"], true);
    assert!(find("TOKEN").unwrap().get("value").is_none());
    assert!(find("GONE").is_none(), "unset by the repo");
    assert_eq!(
        find("MULTIPLEX_WORKSPACE_ID").unwrap()["value"],
        ws.id.as_str()
    );
    assert_eq!(find("MULTIPLEX_PORT_COUNT").unwrap()["value"], "10");
    assert_eq!(
        find("MULTIPLEX_WORKSPACE_SHORT_ID").unwrap()["source"],
        "multiplex"
    );

    // Scripts get the values, secrets included.
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"setupScript": "echo \"$SHARED|$TOKEN|$FROM_FILE|${GONE:-none}\""}}),
    )
    .await;
    env.call("workspace.setupRun", json!({"id": ws.id})).await;
    let text = env
        .until("the setup log", || async {
            let w = env.workspace(&ws.id).await;
            let done = w
                .setup
                .as_ref()
                .is_some_and(|s| serde_json::to_value(s.state).unwrap() == json!("succeeded"));
            if !done {
                return None;
            }
            let log = env.call("workspace.setupLog", json!({"id": ws.id})).await;
            Some(log["text"].as_str().unwrap().to_owned())
        })
        .await;
    assert!(text.contains("repo|s3cret|user-file|none"), "{text}");
    // The secret never reaches the daemon log.
    assert!(!env.daemon_log().contains("s3cret"));
}

#[tokio::test(flavor = "multi_thread")]
async fn clone_errors_and_success() {
    let env = TestEnv::start().await;
    let e = env
        .call_err("repo.clone", json!({"url": "not a url"}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("invalidUrl"));

    let parent = env.base().join("clones");
    let wait_job = |id: String| {
        let env = &env;
        async move {
            env.until("the clone job", || {
                let id = id.clone();
                async move {
                    let r = env
                        .call(
                            "job.list",
                            json!({"kind": "clone", "includeFinished": true}),
                        )
                        .await;
                    r["jobs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|j| j["id"] == id.as_str() && j["state"] != "running")
                        .cloned()
                }
            })
            .await
        }
    };
    // A missing repository.
    let job = env
        .call(
            "repo.clone",
            json!({"url": "file:///nonexistent/multiplex-test.git", "parentDir": parent.to_string_lossy()}),
        )
        .await;
    let done = wait_job(job["id"].as_str().unwrap().to_owned()).await;
    assert_eq!(done["state"], "failed", "{done}");
    assert_eq!(done["error"]["kind"], "notFound", "{done}");
    assert!(!parent.join("multiplex-test").exists());

    // A real one.
    let origin = with_origin(&env);
    let url = format!("file://{}", origin.display());
    let job = env
        .call(
            "repo.clone",
            json!({"url": url, "parentDir": parent.to_string_lossy(), "name": "cloned"}),
        )
        .await;
    let done = wait_job(job["id"].as_str().unwrap().to_owned()).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let repo_id = done["result"]["repoId"].as_str().unwrap().to_owned();
    let st = env.state().await;
    let repo = st.repos.iter().find(|r| r.id == repo_id).unwrap();
    assert_eq!(repo.remote, "origin");
    assert!(parent.join("cloned/README.md").is_file());
    // Cloning it again adopts the folder.
    let job = env
        .call(
            "repo.clone",
            json!({"url": url, "parentDir": parent.to_string_lossy(), "name": "cloned"}),
        )
        .await;
    let done = wait_job(job["id"].as_str().unwrap().to_owned()).await;
    assert_eq!(done["result"]["repoId"], repo_id.as_str());
    // A different folder in the way is pathOccupied at once, with its exact
    // path (what the app offers to move to the Trash).
    std::fs::create_dir_all(parent.join("busy")).unwrap();
    let e = env
        .call_err(
            "repo.clone",
            json!({"url": url, "parentDir": parent.to_string_lossy(), "name": "busy"}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::PathOccupied), "{e:?}");
    assert_eq!(kind(&e).as_deref(), Some("pathOccupied"));
    assert_eq!(
        e.data
            .as_ref()
            .and_then(|d| d.get("path"))
            .and_then(|p| p.as_str()),
        Some(parent.join("busy").to_string_lossy().as_ref())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn repo_add_names_remotes_and_preview() {
    let env = TestEnv::start().await;
    let a = env.repo_id().await;
    // A second checkout with the same folder name gets -v2.
    let other = env.base().join("elsewhere").join("demo");
    common::make_repo(&other);
    git(
        &other,
        &[
            "remote",
            "add",
            "upstream",
            "https://example.com/u/demo.git",
        ],
    );
    let b = env
        .call("repo.add", json!({"path": other.to_string_lossy()}))
        .await;
    assert_eq!(b["name"], "demo-v2");
    assert_eq!(b["remote"], "upstream", "the only remote is used");
    let remotes = env.call("repo.remotes", json!({"id": b["id"]})).await;
    assert_eq!(remotes["remotes"][0]["name"], "upstream");
    let e = env
        .call_err("repo.update", json!({"id": b["id"], "remote": "nope"}))
        .await;
    assert_eq!(e.code, -32602);

    env.call("repo.reorder", json!({"ids": [b["id"], a]})).await;
    let st = env.state().await;
    let ra = st.repos.iter().find(|r| r.id == a).unwrap();
    assert_eq!(ra.sort_order, Some(1));

    let p = env.call("repo.filesToCopyPreview", json!({"id": a})).await;
    assert_eq!(p["source"], "default");
    assert_eq!(p["files"], json!([".env"]));
    let p = env
        .call(
            "repo.filesToCopyPreview",
            json!({"id": a, "patterns": ["*.md"]}),
        )
        .await;
    assert_eq!(p["source"], "settings");
    assert_eq!(p["files"], json!([]), "README.md is tracked, not copied");

    // Icons: a symbol, then none.
    let r = env
        .call(
            "repo.setIcon",
            json!({"id": a, "source": {"kind": "symbol", "symbol": "leaf.fill", "color": "#22AA55"}}),
        )
        .await;
    assert_eq!(r["icon"]["symbol"], "leaf.fill");
    let data = env.call("repo.iconData", json!({"id": a})).await;
    assert!(data.is_null());
    // A favicon in the repo.
    std::fs::create_dir_all(env.repo.join("public")).unwrap();
    let png = {
        let img = image_png();
        std::fs::write(env.repo.join("public/favicon.png"), &img).unwrap();
        img
    };
    assert!(!png.is_empty());
    let c = env.call("repo.faviconCandidates", json!({"id": a})).await;
    assert_eq!(c["paths"], json!(["public/favicon.png"]));
    let r = env
        .call(
            "repo.setIcon",
            json!({"id": a, "source": {"kind": "favicon"}}),
        )
        .await;
    assert_eq!(r["icon"]["kind"], "image");
    let data = env.call("repo.iconData", json!({"id": a})).await;
    assert_eq!(data["mime"], "image/png");

    // Removing with archiveWorkspaces archives first.
    let wid = create(&env, json!({"repoId": a, "title": "To archive"})).await;
    env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    env.call("repo.remove", json!({"id": a, "archiveWorkspaces": true}))
        .await;
    assert!(env.state().await.repos.iter().all(|r| r.id != a));
}

/// A 2×2 PNG.
fn image_png() -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEklEQVR4nGP4z8DwHwyBNAMDAE7KB/l/Un12AAAAAElFTkSuQmCC")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn placeholder_branch_is_renamed_after_the_first_message() {
    let (env, _gh) = start_with_gh().await;
    let repo = env.repo_id().await;
    let wid = create(&env, json!({"repoId": repo})).await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert!(!ws.branch_named);
    assert!(
        ws.branch.starts_with(&format!("{}-", ws.dir_name)),
        "{}",
        ws.branch
    );
    let s = env
        .call("session.create", json!({"workspaceId": wid}))
        .await;
    let sid = s["id"].as_str().unwrap().to_owned();
    env.send(&sid, "t:plain please speed up the tests", None)
        .await;
    let ws = env
        .until_for("the rename", Duration::from_secs(40), || async {
            let w = env.workspace(&wid).await;
            w.branch_named.then_some(w)
        })
        .await;
    // The fake agent's completion is "Scripted title".
    assert_eq!(ws.branch, "scripted-title");
    assert_eq!(ws.title, "Scripted title");
    assert_eq!(
        git(Path::new(&ws.path), &["rev-parse", "--abbrev-ref", "HEAD"]),
        "scripted-title"
    );

    // By hand: taken names are BRANCH_EXISTS.
    git(&env.repo, &["branch", "taken"]);
    let e = env
        .call_err(
            "workspace.renameBranch",
            json!({"id": wid, "branch": "taken"}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::BranchExists));
    let w = env
        .call(
            "workspace.renameBranch",
            json!({"id": wid, "branch": "my-name"}),
        )
        .await;
    assert_eq!(w["branch"], "my-name");
}

#[tokio::test(flavor = "multi_thread")]
async fn autorename_skips_a_branch_with_an_upstream() {
    let (env, _gh) = start_with_gh().await;
    let origin = with_origin(&env);
    let _ = origin;
    let repo = env.repo_id().await;
    let wid = create(&env, json!({"repoId": repo})).await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    git(
        Path::new(&ws.path),
        &["push", "-q", "-u", "origin", &ws.branch],
    );
    let e = env
        .call_err("workspace.renameBranch", json!({"id": wid, "branch": "x"}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("hasUpstream"));
    let s = env
        .call("session.create", json!({"workspaceId": wid}))
        .await;
    env.send(s["id"].as_str().unwrap(), "t:plain hi", None)
        .await;
    let w = env
        .until_for("marked named", Duration::from_secs(40), || async {
            let w = env.workspace(&wid).await;
            w.branch_named.then_some(w)
        })
        .await;
    assert_eq!(w.branch, ws.branch, "kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn github_prefix_and_disk_scan() {
    let (env, _gh) = start_with_gh().await;
    let repo = env.repo_id().await;
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"branchPrefixType": "githubUsername"}}),
    )
    .await;
    let wid = create(&env, json!({"repoId": repo, "title": "Prefixed"})).await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(ws.branch, "octo-cat/prefixed");

    let job = env.call("disk.scan", json!({})).await;
    let id = job["id"].as_str().unwrap().to_owned();
    let done = env
        .until("the scan", || {
            let id = id.clone();
            let env = &env;
            async move {
                let r = env
                    .call(
                        "job.list",
                        json!({"kind": "diskScan", "includeFinished": true}),
                    )
                    .await;
                r["jobs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|j| j["id"] == id.as_str() && j["state"] == "succeeded")
                    .cloned()
            }
        })
        .await;
    let folders = done["result"]["workspaceFolders"].as_array().unwrap();
    assert!(folders.iter().any(|f| f["workspaceId"] == wid.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_gets_a_placeholder_branch_named_by_the_model() {
    let (env, _gh) = start_with_gh().await;
    let repo = env.repo_id().await;
    let wid = create(
        &env,
        json!({"repoId": repo, "task": "t:plain Fix the login redirect bug when the session expires"}),
    )
    .await;
    // Planned as a placeholder, then named from the task once it is sent.
    let ws = env.workspace(&wid).await;
    assert!(!ws.branch_named, "{}", ws.branch);
    assert!(
        ws.branch.starts_with(&format!("{}-", ws.dir_name)),
        "{}",
        ws.branch
    );
    let ws = env
        .until_for("the rename", Duration::from_secs(40), || async {
            let w = env.workspace(&wid).await;
            w.branch_named.then_some(w)
        })
        .await;
    // The fake agent's completion is "Scripted title".
    assert_eq!(ws.branch, "scripted-title");
    // The title came from the task, so it stays.
    assert!(
        ws.title.starts_with("t:plain Fix the login"),
        "{}",
        ws.title
    );

    // With auto-rename off, the task's slug names the branch at once.
    env.call("settings.update", json!({"autoRenameBranches": false}))
        .await;
    let wid = create(
        &env,
        json!({"repoId": repo, "task": "t:plain speed up the build"}),
    )
    .await;
    let ws = env.workspace(&wid).await;
    assert!(ws.branch_named);
    assert_eq!(ws.branch, "plain-speed-up-build");
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_creates_never_share_a_branch() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let params = json!({"repoId": repo, "task": "t:plain same words", "fetch": false});
    let (a, b, c) = tokio::join!(
        env.call("workspace.create", params.clone()),
        env.call("workspace.create", params.clone()),
        env.call("workspace.create", params.clone()),
    );
    let mut branches: Vec<String> = Vec::new();
    for w in [a, b, c] {
        let id = w["id"].as_str().unwrap().to_owned();
        let ws = env.wait_ws_state(&id, WorkspaceState::Ready).await;
        branches.push(ws.branch);
    }
    branches.sort();
    branches.dedup();
    assert_eq!(branches.len(), 3, "{branches:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pr_source_answers_before_gh_and_fails_in_the_background() {
    let (env, _gh) = start_with_gh().await;
    let _origin = with_origin(&env);
    let repo = env.repo_id().await;
    // gh knows no PR 99: the create still answers at once, with `pr-99`.
    let wid = create(
        &env,
        json!({"repoId": repo, "source": {"kind": "pr", "number": 99}}),
    )
    .await;
    let ws = env.workspace(&wid).await;
    assert_eq!(ws.branch, "pr-99");
    let ws = env.wait_ws_state(&wid, WorkspaceState::Failed).await;
    let f = ws.failure.unwrap();
    assert_eq!(f.phase, "worktree");
}

#[tokio::test(flavor = "multi_thread")]
async fn cities_visited_and_secret_moves() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let wid = create(&env, json!({"repoId": repo, "title": "Somewhere"})).await;
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let v = env.call("cities.visited", json!({})).await;
    let cities = v["cities"].as_array().unwrap();
    assert_eq!(cities.len(), 1, "{v}");
    assert_eq!(cities[0]["count"], 1);
    assert!(cities[0]["lat"].is_number() && cities[0]["lon"].is_number());
    assert!(
        ["common", "uncommon", "rare", "legendary"].contains(&cities[0]["tier"].as_str().unwrap())
    );
    let base = ws
        .dir_name
        .trim_end_matches(char::is_numeric)
        .trim_end_matches("-v");
    assert_eq!(
        cities[0]["name"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .replace(' ', "-"),
        base
    );

    // A plain variable turned secret without a value keeps its value.
    env.call(
        "env.set",
        json!({"scope": "user", "vars": [{"key": "TOKEN", "value": "abc"}]}),
    )
    .await;
    env.call(
        "env.set",
        json!({"scope": "user", "vars": [{"key": "TOKEN", "secret": true}]}),
    )
    .await;
    let got = env.call("env.get", json!({"scope": "user"})).await;
    let var = got["vars"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["key"] == "TOKEN")
        .unwrap()
        .clone();
    assert_eq!(var["secret"], true);
    assert!(var.get("value").is_none_or(|v| v.is_null()), "{var}");
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": "echo \"token=$TOKEN\""}}),
    )
    .await;
    env.call("workspace.setupRun", json!({"id": wid})).await;
    let text = env
        .until("the setup log", || async {
            let w = env.workspace(&wid).await;
            let done = w
                .setup
                .as_ref()
                .is_some_and(|s| serde_json::to_value(s.state).unwrap() == json!("succeeded"));
            if !done {
                return None;
            }
            let log = env.call("workspace.setupLog", json!({"id": wid})).await;
            Some(log["text"].as_str().unwrap().to_owned())
        })
        .await;
    assert!(text.contains("token=abc"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archive_that_gives_up_waiting_lets_the_create_send_its_task() {
    // The archive waits only half a second for the create it interrupts.
    let env = TestEnv::start_with(
        SCRIPT,
        vec![("MULTIPLEX_INTERNAL_INTERRUPT_WAIT_MS".into(), "500".into())],
    )
    .await;
    let repo = env.repo_id().await;
    let pid_file = env.base().join("setup.pid");
    // Ignores SIGTERM: the stop ends it only with the SIGKILL 5 s later,
    // long after the archive gave up.
    env.call(
        "repo.update",
        json!({"id": repo, "settings": {"setupScript": format!(
            "trap '' TERM HUP; echo $$ > '{}'; sleep 300",
            pid_file.display()
        )}}),
    )
    .await;
    let wid = create(&env, json!({"repoId": repo, "task": "t:plain go"})).await;
    env.until("setup running", || async {
        let w = env.workspace(&wid).await;
        (w.state == WorkspaceState::SettingUp && pid_file.is_file()).then_some(())
    })
    .await;
    let e = env.call_err("workspace.archive", json!({"id": wid})).await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    // The create goes on as if never interrupted: ready, and the task sent.
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert_eq!(
        serde_json::to_value(ws.setup.as_ref().unwrap().state).unwrap(),
        json!("cancelled")
    );
    let sid = env
        .until("the task's session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    env.wait_turns(&sid, 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_waits_for_a_setup_rerun_to_end() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let pid_file = env.base().join("rerun.pid");
    let marker = env.base().join("archive-saw");
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {
            "setupScript": format!("trap '' TERM HUP; echo $$ > '{}'; sleep 300", pid_file.display()),
            "archiveScript": format!(
                "if kill -0 $(cat '{p}') 2>/dev/null; then echo alive > '{m}'; else echo gone > '{m}'; fi",
                p = pid_file.display(),
                m = marker.display()
            ),
        }}),
    )
    .await;
    env.call("workspace.setupRun", json!({"id": ws.id})).await;
    env.until("the rerun's process", || async {
        pid_file.is_file().then_some(())
    })
    .await;
    env.call("workspace.archive", json!({"id": ws.id})).await;
    let w = env.wait_ws_state(&ws.id, WorkspaceState::Archived).await;
    // The archive script ran only after the setup process had ended.
    assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "gone");
    assert_eq!(
        serde_json::to_value(w.setup.as_ref().unwrap().state).unwrap(),
        json!("cancelled")
    );
}

/// A fake gh whose PR-head lookups take 3 s (auto-rename checks them after
/// generating a name), logging each call.
fn slow_pr_gh(dir: &Path) -> PathBuf {
    let gh = dir.join("bin/gh");
    std::fs::create_dir_all(gh.parent().unwrap()).unwrap();
    let log = dir.join("gh.log");
    let body = format!(
        r#"#!/bin/sh
echo "$*" >> '{log}'
case "$1 $2" in
  "pr list") sleep 3; echo '[]' ;;
  *) echo "not here" >&2; exit 1 ;;
esac
"#,
        log = log.display()
    );
    std::fs::write(&gh, body).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    gh
}

#[tokio::test(flavor = "multi_thread")]
async fn autorename_respects_changes_made_while_it_ran() {
    let dir = tempfile::Builder::new()
        .prefix("mxgh")
        .tempdir_in("/tmp")
        .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let gh = slow_pr_gh(&root);
    let log = root.join("gh.log");
    let env = TestEnv::start_with(
        SCRIPT,
        vec![
            (
                "MULTIPLEX_GH_PATH".into(),
                gh.to_string_lossy().into_owned(),
            ),
            ("MULTIPLEX_INTERNAL_AUTORENAME".into(), "1".into()),
        ],
    )
    .await;
    let repo = env.repo_id().await;
    let head_lookups = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("pr list") && l.contains("--head"))
            .count()
    };

    // 1. A title the user sets while the name is checked is kept.
    let a = create(&env, json!({"repoId": repo})).await;
    env.wait_ws_state(&a, WorkspaceState::Ready).await;
    let s = env.call("session.create", json!({"workspaceId": a})).await;
    env.send(
        s["id"].as_str().unwrap(),
        "t:plain speed up the tests",
        None,
    )
    .await;
    let before = head_lookups();
    env.until_for("the PR-head lookup", Duration::from_secs(40), || async {
        (head_lookups() > before).then_some(())
    })
    .await;
    env.call("workspace.update", json!({"id": a, "title": "Mine"}))
        .await;
    let w = env
        .until_for("the rename", Duration::from_secs(40), || async {
            let w = env.workspace(&a).await;
            w.branch_named.then_some(w)
        })
        .await;
    assert_eq!(w.branch, "scripted-title");
    assert_eq!(w.title, "Mine", "the user's title was replaced");

    // 2. An archive that starts meanwhile wins: the branch isn't renamed.
    let b = create(&env, json!({"repoId": repo})).await;
    let placeholder = env.wait_ws_state(&b, WorkspaceState::Ready).await.branch;
    let s = env.call("session.create", json!({"workspaceId": b})).await;
    env.send(
        s["id"].as_str().unwrap(),
        "t:plain speed up the tests",
        None,
    )
    .await;
    let before = head_lookups();
    env.until_for("the PR-head lookup", Duration::from_secs(40), || async {
        (head_lookups() > before).then_some(())
    })
    .await;
    env.call("workspace.archive", json!({"id": b})).await;
    let w = env.wait_ws_state(&b, WorkspaceState::Archived).await;
    // Let the rename's wait for the workspace run out.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let w2 = env.workspace(&b).await;
    assert_eq!(w2.state, WorkspaceState::Archived);
    assert_eq!(w2.branch, placeholder);
    assert_eq!(w.branch, placeholder);
    let renamed = git(&env.repo, &["branch", "--list", "scripted-title-*"]);
    assert!(
        renamed.trim().is_empty(),
        "renamed after archive: {renamed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn move_root_claims_workspaces_and_refuses_busy_ones() {
    let env = TestEnv::start().await;
    let (ws, _sid) = env.ready_session().await;
    let other = create(&env, json!({"repoId": ws.repo_id, "title": "Other"})).await;
    env.wait_ws_state(&other, WorkspaceState::Ready).await;
    let new_root = env.base().join("moved-root");

    // A running setup refuses the move.
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"setupScript": "sleep 60"}}),
    )
    .await;
    env.call("workspace.setupRun", json!({"id": ws.id})).await;
    let e = env
        .call_err(
            "workspace.moveRoot",
            json!({"newRoot": new_root.to_string_lossy()}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    assert!(e.message.contains("setup"), "{}", e.message);
    env.call("workspace.setupStop", json!({"id": ws.id})).await;
    env.until("setup stopped", || async {
        let w = env.workspace(&ws.id).await;
        w.setup
            .as_ref()
            .is_some_and(|s| serde_json::to_value(s.state).unwrap() == json!("cancelled"))
            .then_some(())
    })
    .await;
    env.call(
        "repo.update",
        json!({"id": ws.repo_id, "settings": {"setupScript": ""}}),
    )
    .await;

    // A terminal in the workspace is closed by the move.
    let pty = env
        .call(
            "pty.open",
            json!({"workspaceId": ws.id, "cols": 80, "rows": 24}),
        )
        .await;
    let pty_id = pty["ptyId"].as_str().unwrap().to_owned();

    let job = env
        .call(
            "workspace.moveRoot",
            json!({"newRoot": new_root.to_string_lossy()}),
        )
        .await;
    let id = job["id"].as_str().unwrap().to_owned();
    let done = env
        .until("the move", || {
            let id = id.clone();
            let env = &env;
            async move {
                let r = env
                    .call(
                        "job.list",
                        json!({"kind": "rootMove", "includeFinished": true}),
                    )
                    .await;
                r["jobs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|j| j["id"] == id.as_str() && j["state"] != "running")
                    .cloned()
            }
        })
        .await;
    assert_eq!(done["state"], "succeeded", "{done}");
    for wid in [&ws.id, &other] {
        let w = env.workspace(wid).await;
        assert!(Path::new(&w.path).starts_with(&new_root), "{}", w.path);
        assert!(Path::new(&w.path).is_dir());
    }
    assert!(!Path::new(&ws.path).exists(), "the old folder is gone");
    let ptys = env.call("pty.list", json!({"workspaceId": ws.id})).await;
    let still_running = ptys
        .as_array()
        .or_else(|| ptys["ptys"].as_array())
        .into_iter()
        .flatten()
        .any(|p| p["ptyId"] == pty_id.as_str() && p["running"] == true);
    assert!(!still_running, "the terminal kept the old folder: {ptys}");
    // New workspaces land under the new root, and the moved ones archive.
    let c = create(&env, json!({"repoId": ws.repo_id, "title": "After"})).await;
    let c = env.wait_ws_state(&c, WorkspaceState::Ready).await;
    assert!(Path::new(&c.path).starts_with(&new_root), "{}", c.path);
    env.call("workspace.archive", json!({"id": other})).await;
    env.wait_ws_state(&other, WorkspaceState::Archived).await;
}
