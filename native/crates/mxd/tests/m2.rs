//! M2 local API (protocols.md §2.5 "M2 methods") against a real multiplexd
//! on a temp data dir, temp repos, the scripted sidecar, and a fake `gh`.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use mx_proto::{
    ChatItem, Effort, ErrorReason, EventBody, PrState, SessionStatus, Topic, WorkspaceState,
};
use serde_json::{Value, json};

fn reason(e: &mx_proto::ErrorObject) -> Option<ErrorReason> {
    e.reason()
}

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Gives the test repo an `origin` (a bare repo next to it) with `main`.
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
    origin
}

/// A second clone of origin, for "someone else" pushing.
fn clone(env: &TestEnv, origin: &Path, name: &str) -> PathBuf {
    let dir = env.base().join(name);
    git(
        &env.base(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            dir.to_str().unwrap(),
        ],
    );
    dir
}

fn commit_file(dir: &Path, file: &str, content: &str, msg: &str) {
    std::fs::write(dir.join(file), content).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
}

async fn ready_workspace(env: &TestEnv) -> (String, PathBuf) {
    let repo = env.repo_id().await;
    let ws = env.call("workspace.create", json!({"repoId": repo})).await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    (wid, PathBuf::from(ws.path))
}

#[tokio::test(flavor = "multi_thread")]
async fn hello_lists_m2_features() {
    let env = TestEnv::start().await;
    let f = &env.hello.features;
    // M3 integrate: with Noise E2E (M3 cloud) remote control is always
    // offered, so every M2 feature is listed, `remoteControl` included.
    for name in mx_proto::features::ALL {
        assert!(f.iter().any(|x| x == name), "missing feature {name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn models_from_the_agent_are_cached_and_persisted() {
    let mut env = TestEnv::start().await;
    let r = env.call("models.list", json!({})).await;
    assert_eq!(r["source"], "agent", "{r}");
    assert_eq!(r["models"][0]["id"], "default");
    assert_eq!(r["models"][1]["id"], "scripted-fast");
    assert_eq!(r["models"][1]["efforts"], json!([]));
    assert_eq!(r["defaultModelId"], "default");
    let fetched = r["fetchedAt"].as_i64().unwrap();
    // defaultModelId follows the setting when the model is listed.
    env.call("settings.update", json!({"defaultModel": "scripted-fast"}))
        .await;
    let r = env.call("models.list", json!({})).await;
    assert_eq!(r["defaultModelId"], "scripted-fast");
    assert_eq!(r["fetchedAt"].as_i64().unwrap(), fetched, "cached");
    // The internal cache key never reaches clients.
    let state = env.call("state.get", json!({})).await;
    assert!(state["settings"].get("cache.models").is_none());
    // Persisted across a restart.
    env.restart().await;
    let r = env.call("models.list", json!({})).await;
    assert_eq!(r["source"], "agent");
    assert_eq!(r["fetchedAt"].as_i64().unwrap(), fetched);
    let r = env.call("models.list", json!({"refresh": true})).await;
    assert!(r["fetchedAt"].as_i64().unwrap() >= fetched);
}

#[tokio::test(flavor = "multi_thread")]
async fn models_fall_back_to_the_bundled_list() {
    let script = r#"{"turns": [], "probeFails": "claude is not installed"}"#;
    let env = TestEnv::start_with(script, vec![]).await;
    let r = env.call("models.list", json!({})).await;
    assert_eq!(r["source"], "bundled");
    assert_eq!(r["models"][0]["id"], "default");
    assert!(
        r["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "opus")
    );
    let s = env.call("agent.status", json!({"refresh": true})).await;
    assert_eq!(s["available"], false);
    assert!(
        s["error"].as_str().unwrap().contains("not installed"),
        "{s}"
    );
    assert_eq!(s["auth"]["loggedIn"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_status_and_account_me() {
    let env = TestEnv::start().await;
    let s = env.call("agent.status", json!({})).await;
    assert_eq!(s["available"], true, "{s}");
    assert_eq!(s["auth"]["loggedIn"], true);
    assert_eq!(s["auth"]["method"], "subscription");
    assert_eq!(s["auth"]["email"], "scripted@example.com");
    assert_eq!(s["sdkVersion"], "0.3.334");
    let checked = s["checkedAt"].as_i64().unwrap();
    // Cached unless refreshed.
    let again = env.call("agent.status", json!({})).await;
    assert_eq!(again["checkedAt"].as_i64().unwrap(), checked);
    // Signed out: account.me is UNAUTHENTICATED.
    let e = env.call_err("account.me", json!({})).await;
    assert_eq!(reason(&e), Some(ErrorReason::Unauthenticated));
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_update_renames_and_pins() {
    let env = TestEnv::start().await;
    let (wid, _) = ready_workspace(&env).await;
    let ws = env
        .call(
            "workspace.update",
            json!({"id": wid, "title": "  Renamed  "}),
        )
        .await;
    assert_eq!(ws["title"], "Renamed");
    assert!(ws.get("pinnedAt").is_none());
    let ws = env
        .call("workspace.update", json!({"id": wid, "pinned": true}))
        .await;
    let pinned_at = ws["pinnedAt"].as_i64().unwrap();
    // Pinning again keeps the original time (pins sort by it).
    let ws = env
        .call("workspace.update", json!({"id": wid, "pinned": true}))
        .await;
    assert_eq!(ws["pinnedAt"].as_i64().unwrap(), pinned_at);
    assert_eq!(env.workspace(&wid).await.pinned_at, Some(pinned_at));
    let ws = env
        .call("workspace.update", json!({"id": wid, "pinned": false}))
        .await;
    assert!(ws.get("pinnedAt").is_none());
    for bad in [json!(""), json!("   "), json!("x".repeat(201))] {
        let e = env
            .call_err("workspace.update", json!({"id": wid, "title": bad}))
            .await;
        assert_eq!(e.code, -32602);
    }
    let e = env
        .call_err("workspace.update", json!({"id": "nope", "pinned": true}))
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_rank_and_read() {
    let env = TestEnv::start().await;
    std::fs::create_dir_all(env.repo.join("docs")).unwrap();
    commit_file(&env.repo, "docs/app-model.md", "# Model\n", "docs");
    let (wid, path) = ready_workspace(&env).await;
    std::fs::create_dir_all(path.join("src")).unwrap();
    std::fs::write(path.join("src/AppModel.swift"), "struct AppModel {}\n").unwrap();
    std::fs::write(path.join("logo.png"), [0x89u8, b'P', b'N', b'G', 0, 1]).unwrap();
    std::fs::write(path.join(".multiplex/scratch.txt"), "scratch").unwrap();

    let r = env
        .call(
            "workspace.files",
            json!({"id": wid, "query": "appmod", "limit": 10}),
        )
        .await;
    let paths: Vec<&str> = r["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec!["src/AppModel.swift", "docs/app-model.md"],
        "{r}"
    );
    assert_eq!(r["files"][0]["changed"], true);
    assert_eq!(r["files"][1]["changed"], false);
    assert_eq!(r["files"][0]["indices"], json!([4, 5, 6, 7, 8, 9]));
    assert_eq!(r["total"], 2);
    assert_eq!(r["truncated"], false);
    // Without a query: changed files first; never .multiplex/.
    let r = env
        .call("workspace.files", json!({"id": wid, "includeDirs": true}))
        .await;
    let files = r["files"].as_array().unwrap();
    assert_eq!(files[0]["changed"], true);
    assert!(
        files
            .iter()
            .all(|f| !f["path"].as_str().unwrap().starts_with(".multiplex"))
    );
    assert!(files.iter().any(|f| f["path"] == "docs/"));

    let f = env
        .call(
            "workspace.readFile",
            json!({"id": wid, "path": "README.md"}),
        )
        .await;
    assert_eq!(f["text"], "# demo\n\noriginal line\n");
    assert_eq!(f["binary"], false);
    assert_eq!(f["mime"], "text/markdown");
    let f = env
        .call(
            "workspace.readFile",
            json!({"id": wid, "path": "logo.png", "asBase64": true}),
        )
        .await;
    assert_eq!(f["binary"], true);
    assert_eq!(f["dataB64"], "iVBORwAB");
    assert!(f.get("text").is_none());
    let f = env
        .call(
            "workspace.readFile",
            json!({"id": wid, "path": "README.md", "maxBytes": 8}),
        )
        .await;
    assert_eq!(
        (f["truncated"].as_bool(), f["text"].as_str()),
        (Some(true), Some("# demo\n\n"))
    );
    for bad in ["../outside", "/etc/passwd", "src"] {
        let e = env
            .call_err("workspace.readFile", json!({"id": wid, "path": bad}))
            .await;
        assert_eq!(e.code, -32602, "{bad}");
    }
    let e = env
        .call_err(
            "workspace.readFile",
            json!({"id": wid, "path": "missing.txt"}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn attachments_are_saved_sent_and_removed() {
    let env = TestEnv::start().await;
    let (ws, sid) = env.ready_session().await;
    let root = PathBuf::from(&ws.path);
    let img = env
        .call(
            "workspace.addAttachment",
            json!({"id": ws.id, "name": "Screen Shot.png",
                   "source": {"kind": "data", "dataB64": "iVBORw0KGgo=", "mime": "image/png"}}),
        )
        .await;
    assert_eq!(img["kind"], "image");
    assert_eq!(img["size"], 8);
    let rel = img["path"].as_str().unwrap();
    assert!(rel.starts_with(".multiplex/attachments/"));
    assert!(root.join(rel).is_file());
    let text = env
        .call(
            "workspace.addAttachment",
            json!({"id": ws.id, "name": "x", "source": {"kind": "text", "text": "plain words\nmore"}}),
        )
        .await;
    assert_eq!(text["name"], "pasted-text-1.txt");
    let outside = env.base().join("spec.pdf");
    std::fs::write(&outside, b"%PDF-1.7").unwrap();
    let file = env
        .call(
            "workspace.addAttachment",
            json!({"id": ws.id, "name": "", "source": {"kind": "path", "path": outside}}),
        )
        .await;
    assert_eq!(
        (file["name"].as_str(), file["kind"].as_str()),
        (Some("spec.pdf"), Some("file"))
    );
    // A folder is refused (the app mentions it with @path instead).
    let e = env
        .call_err(
            "workspace.addAttachment",
            json!({"id": ws.id, "name": "", "source": {"kind": "path", "path": env.base()}}),
        )
        .await;
    assert_eq!(e.code, -32602);
    // Attachments never show as changes.
    let st = env.call("workspace.gitStatus", json!({"id": ws.id})).await;
    assert_eq!(st["uncommitted"]["untracked"], 0, "{st}");

    // Sent with a message, they are listed on the user item.
    let r = env
        .call(
            "session.send",
            json!({"sessionId": sid, "text": "t:plain look", "clientMessageId": "c1",
                   "attachments": [rel]}),
        )
        .await;
    assert_eq!(r["delivery"], "started");
    env.wait_turns(&sid, 1).await;
    let items = env.items(&sid).await;
    let atts = items.iter().find_map(|i| match i {
        ChatItem::User { attachments, .. } => attachments.clone(),
        _ => None,
    });
    assert_eq!(atts, Some(vec![rel.to_owned()]));

    let file_id = file["id"].as_str().unwrap();
    env.call(
        "workspace.removeAttachment",
        json!({"id": ws.id, "attachmentId": file_id}),
    )
    .await;
    assert!(!root.join(file["path"].as_str().unwrap()).exists());
    let e = env
        .call_err(
            "workspace.removeAttachment",
            json!({"id": ws.id, "attachmentId": file_id}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_scan_then_come_from_the_live_agent() {
    let env = TestEnv::start().await;
    std::fs::create_dir_all(env.repo.join(".claude/commands/frontend")).unwrap();
    std::fs::write(
        env.repo.join(".claude/commands/frontend/test.md"),
        "---\ndescription: Run the frontend tests\nargument-hint: <suite>\n---\nRun them.\n",
    )
    .unwrap();
    git(&env.repo, &["add", "-A"]);
    git(&env.repo, &["commit", "-q", "-m", "commands"]);
    let (ws, sid) = env.ready_session().await;
    let r = env.call("workspace.commands", json!({"id": ws.id})).await;
    assert_eq!(r["source"], "scan", "{r}");
    let cmds = r["commands"].as_array().unwrap();
    assert!(
        cmds.iter()
            .any(|c| c["name"] == "compact" && c["scope"] == "builtin")
    );
    let t = cmds
        .iter()
        .find(|c| c["name"] == "frontend:test")
        .expect("project command");
    assert_eq!(t["scope"], "project");
    assert_eq!(t["description"], "Run the frontend tests");
    assert_eq!(t["argumentHint"], "<suite>");
    // Once the agent runs, its own list.
    env.send(&sid, "t:plain hi", None).await;
    env.wait_turns(&sid, 1).await;
    let r = env.call("workspace.commands", json!({"id": ws.id})).await;
    assert_eq!(r["source"], "agent", "{r}");
    assert_eq!(r["commands"][1]["name"], "scripted-cmd");
}

#[tokio::test(flavor = "multi_thread")]
async fn git_status_commit_push_and_sync() {
    let env = TestEnv::start().await;
    let origin = with_origin(&env);
    let (ws, sid) = env.ready_session().await;
    let wid = ws.id.clone();
    let root = PathBuf::from(&ws.path);

    let st = env.call("workspace.gitStatus", json!({"id": wid})).await;
    assert_eq!(st["branch"], ws.branch.as_str());
    assert_eq!(st["targetRef"], "origin/main");
    assert_eq!(st["hasRemote"], true);
    assert_eq!(st["aheadOfTarget"], 0);
    assert!(st.get("upstream").is_none());
    assert_eq!(st["uncommitted"]["files"], json!([]), "{st}");

    std::fs::write(root.join("feature.txt"), "feature\n").unwrap();
    let st = env.call("workspace.gitStatus", json!({"id": wid})).await;
    assert_eq!(st["uncommitted"]["untracked"], 1);
    let e = env
        .call_err("workspace.commit", json!({"id": wid, "message": "  "}))
        .await;
    assert_eq!(e.code, -32602);
    let c = env
        .call(
            "workspace.commit",
            json!({"id": wid, "message": "Add the feature\n\nWith details."}),
        )
        .await;
    assert_eq!(c["summary"], "Add the feature");
    assert_eq!(c["stats"]["files"], 1);
    assert_eq!(c["commit"], git(&root, &["rev-parse", "HEAD"]).as_str());
    let e = env
        .call_err("workspace.commit", json!({"id": wid, "message": "again"}))
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    let st = env.call("workspace.gitStatus", json!({"id": wid})).await;
    assert_eq!(st["aheadOfTarget"], 1);
    assert_eq!(st["commits"][0]["subject"], "Add the feature");

    // Push: upstream set, commits counted.
    let p = env.call("workspace.push", json!({"id": wid})).await;
    assert_eq!(p["pushed"], 1);
    assert_eq!(p["upstream"], format!("origin/{}", ws.branch).as_str());
    let st = env.call("workspace.gitStatus", json!({"id": wid})).await;
    assert_eq!(st["upstream"], format!("origin/{}", ws.branch).as_str());

    // Someone else pushes to the branch: a plain push is rejected...
    let other = clone(&env, &origin, "other");
    git(&other, &["checkout", "-q", &ws.branch]);
    commit_file(&other, "theirs.txt", "t\n", "theirs");
    git(&other, &["push", "-q", "origin", &ws.branch]);
    commit_file(&root, "mine.txt", "m\n", "mine");
    let e = env.call_err("workspace.push", json!({"id": wid})).await;
    assert_eq!(reason(&e), Some(ErrorReason::GitFailed));
    assert_eq!(kind(&e).as_deref(), Some("rejected"), "{e:?}");
    // ...a fetch shows it behind, and a lease push then goes through.
    let st = env
        .call("workspace.gitStatus", json!({"id": wid, "fetch": true}))
        .await;
    assert!(st["fetchedAt"].as_i64().is_some(), "{st}");
    assert_eq!(st["behind"], 1);
    let p = env
        .call("workspace.push", json!({"id": wid, "forceWithLease": true}))
        .await;
    assert_eq!(p["pushed"], 1);

    // Sync with the target: a clean merge...
    commit_file(&other, "x.txt", "x\n", "unrelated");
    git(&other, &["checkout", "-q", "main"]);
    commit_file(&other, "upstream.txt", "u\n", "upstream change");
    git(&other, &["push", "-q", "origin", "main"]);
    let r = env
        .call(
            "workspace.sync",
            json!({"id": wid, "source": "target", "strategy": "merge"}),
        )
        .await;
    assert_eq!(r["outcome"], "updated", "{r}");
    assert!(root.join("upstream.txt").is_file());
    // ...and a conflicting rebase that is aborted, leaving everything as it was.
    commit_file(&other, "README.md", "theirs\n", "theirs readme");
    git(&other, &["push", "-q", "origin", "main"]);
    commit_file(&root, "README.md", "mine\n", "my readme");
    let head = git(&root, &["rev-parse", "HEAD"]);
    let r = env
        .call(
            "workspace.sync",
            json!({"id": wid, "source": "target", "strategy": "rebase"}),
        )
        .await;
    assert_eq!(r["outcome"], "conflicts", "{r}");
    assert_eq!(r["conflictedFiles"], json!(["README.md"]));
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "mine\n"
    );
    let st = env.call("workspace.gitStatus", json!({"id": wid})).await;
    assert!(st.get("operation").is_none());

    // Not while the agent works.
    env.send(&sid, "t:slow", None).await;
    env.wait_status(&sid, SessionStatus::Working).await;
    let e = env
        .call_err("workspace.sync", json!({"id": wid, "source": "target"}))
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    env.wait_turns(&sid, 1).await;

    // A merge in progress: GIT_BUSY, and the status says so.
    let gitdir = PathBuf::from(git(&root, &["rev-parse", "--absolute-git-dir"]));
    std::fs::write(gitdir.join("MERGE_HEAD"), &head).unwrap();
    std::fs::write(root.join("y.txt"), "y").unwrap();
    let e = env
        .call_err("workspace.commit", json!({"id": wid, "message": "y"}))
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::GitBusy));
    let st = env.call("workspace.gitStatus", json!({"id": wid})).await;
    assert_eq!(st["operation"], "merge");
    std::fs::remove_file(gitdir.join("MERGE_HEAD")).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn push_without_a_remote_is_typed() {
    let env = TestEnv::start().await;
    let (wid, _) = ready_workspace(&env).await;
    let e = env.call_err("workspace.push", json!({"id": wid})).await;
    assert_eq!(reason(&e), Some(ErrorReason::GitFailed));
    assert_eq!(kind(&e).as_deref(), Some("noRemote"));
    let e = env
        .call_err("workspace.sync", json!({"id": wid, "source": "upstream"}))
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    let st = env
        .call("workspace.gitStatus", json!({"id": wid, "fetch": true}))
        .await;
    assert_eq!(st["hasRemote"], false);
    assert!(st.get("fetchedAt").is_none());
}

/// A fake gh: `pr view` reports PR #7 whose head is what origin has for the
/// branch (none before a push); `pr merge` marks it merged.
fn fake_gh(dir: &Path, origin: &Path) -> PathBuf {
    let gh = dir.join("bin/gh");
    std::fs::create_dir_all(gh.parent().unwrap()).unwrap();
    let log = dir.join("gh.log");
    let merged = dir.join("merged");
    let body = format!(
        r#"#!/bin/sh
for a in "$@"; do printf '%s\n' "$a" >> '{log}'; done; echo -- >> '{log}'
case "$1 $2" in
  "repo view") echo '{{"squashMergeAllowed":true,"rebaseMergeAllowed":false,"mergeCommitAllowed":true}}' ;;
  "pr view")
    sha=$(git --git-dir='{origin}' rev-parse --verify --quiet "refs/heads/$3") || {{ echo "no pull requests found for branch \"$3\"" >&2; exit 1; }}
    state=OPEN; [ -f '{merged}' ] && state=MERGED
    printf '{{"number":7,"url":"https://github.com/o/r/pull/7","title":"Fix","state":"%s","isDraft":false,"baseRefName":"main","headRefName":"%s","headRefOid":"%s","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","reviewDecision":"APPROVED","additions":1,"deletions":0,"updatedAt":"2025-01-02T03:04:05Z","statusCheckRollup":[{{"__typename":"CheckRun","name":"ci","status":"COMPLETED","conclusion":"SUCCESS","workflowName":"CI"}}]}}\n' "$state" "$3" "$sha" ;;
  "pr merge") touch '{merged}' ;;
  "api --method") ;;
  *) echo "unexpected: gh $*" >&2; exit 2 ;;
esac
"#,
        log = log.display(),
        origin = origin.display(),
        merged = merged.display()
    );
    std::fs::write(&gh, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    gh
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_status_poller_and_merge_with_a_fake_gh() {
    // The fake needs origin's path before the daemon starts: lay it out
    // under a dir we pick, then point the daemon at it.
    let fake_dir = tempfile::Builder::new()
        .prefix("mxgh")
        .tempdir_in("/tmp")
        .unwrap();
    let fake_root = std::fs::canonicalize(fake_dir.path()).unwrap();
    let origin = fake_root.join("origin.git");
    let gh = fake_gh(&fake_root, &origin);
    let env = TestEnv::start_with(
        SCRIPT,
        vec![
            (
                "MULTIPLEX_GH_PATH".into(),
                gh.to_string_lossy().into_owned(),
            ),
            ("MULTIPLEX_PR_POLL_SECS".into(), "1".into()),
        ],
    )
    .await;
    git(
        &fake_root,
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
    let (wid, root) = ready_workspace(&env).await;

    // Before a push: no PR.
    let r = env.call("workspace.prStatus", json!({"id": wid})).await;
    assert_eq!(r["pr"], Value::Null, "{r}");
    commit_file(&root, "f.txt", "f\n", "feature");
    env.call("workspace.push", json!({"id": wid})).await;

    // The poller finds the PR on its own and fills Workspace.pr / prUrl.
    let ws = env
        .until("the poller to find the PR", || async {
            let w = env.workspace(&wid).await;
            w.pr.is_some().then_some(w)
        })
        .await;
    let pr = ws.pr.unwrap();
    assert_eq!(pr.number, 7);
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(ws.pr_url.as_deref(), Some("https://github.com/o/r/pull/7"));

    let r = env
        .call("workspace.prStatus", json!({"id": wid, "refresh": true}))
        .await;
    let pr = &r["pr"];
    assert_eq!(pr["checksSummary"], "passing");
    assert_eq!(pr["checks"][0]["workflow"], "CI");
    assert_eq!(pr["allowedMergeMethods"], json!(["squash", "merge"]));
    assert_eq!(pr["headSha"], git(&root, &["rev-parse", "HEAD"]).as_str());

    // A local commit not pushed: the head does not match.
    commit_file(&root, "g.txt", "g\n", "unpushed");
    let e = env.call_err("workspace.mergePr", json!({"id": wid})).await;
    assert_eq!(reason(&e), Some(ErrorReason::GhFailed));
    assert_eq!(kind(&e).as_deref(), Some("headMismatch"));
    env.call("workspace.push", json!({"id": wid})).await;
    // A method the repo disallows is invalid params.
    let e = env
        .call_err("workspace.mergePr", json!({"id": wid, "method": "rebase"}))
        .await;
    assert_eq!(e.code, -32602);
    let r = env
        .call(
            "workspace.mergePr",
            json!({"id": wid, "deleteBranch": true}),
        )
        .await;
    assert_eq!(r["pr"]["state"], "merged", "{r}");
    let head = git(&root, &["rev-parse", "HEAD"]);
    let log = std::fs::read_to_string(fake_root.join("gh.log")).unwrap();
    assert!(
        log.contains(&format!(
            "pr\nmerge\n7\n--squash\n--match-head-commit\n{head}\n"
        )),
        "{log}"
    );
    assert!(log.contains("api\n--method\nDELETE\n"), "{log}");
    assert!(!log.contains("--delete-branch"));
    // The local branch stays until archive.
    assert_eq!(
        git(&root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        env.workspace(&wid).await.branch
    );
    let ws = env.workspace(&wid).await;
    assert_eq!(ws.pr.unwrap().state, PrState::Merged);
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_status_without_gh() {
    let env = TestEnv::start().await;
    let (wid, _) = ready_workspace(&env).await;
    let e = env.call_err("workspace.prStatus", json!({"id": wid})).await;
    assert_eq!(reason(&e), Some(ErrorReason::GhMissing));
}

#[tokio::test(flavor = "multi_thread")]
async fn effort_context_usage_and_tool_output() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": sid, "effort": "max"}),
        )
        .await;
    assert_eq!(s["effort"], "max");
    // No agent yet: context usage is INVALID_STATE (clients fall back).
    let e = env
        .call_err("session.contextUsage", json!({"sessionId": sid}))
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));

    env.send(&sid, "t:bash run the tests", None).await;
    let (iid, _) = env.pending(&sid).await;
    env.resolve(&sid, &iid, "allow", json!({})).await;
    env.wait_turns(&sid, 1).await;
    // Live now: effort changes go to the agent, null clears.
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": sid, "effort": null}),
        )
        .await;
    assert!(s.get("effort").is_none(), "{s}");
    assert_eq!(env.session(&sid).await.effort, None);
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": sid, "effort": "low"}),
        )
        .await;
    assert_eq!(s["effort"], "low");
    // A model without effort control drops it.
    env.call("models.list", json!({})).await;
    let s = env
        .call(
            "session.setConfig",
            json!({"sessionId": sid, "model": "scripted-fast"}),
        )
        .await;
    assert!(s.get("effort").is_none(), "{s}");
    assert_eq!(s["model"], "scripted-fast");

    let u = env
        .call("session.contextUsage", json!({"sessionId": sid}))
        .await;
    assert_eq!(u["maxTokens"], 200000);
    assert!(u["totalTokens"].as_u64().unwrap() > 0);
    assert_eq!(u["categories"][2]["kind"], "free");

    // Tool items carry durations; the full output is fetchable.
    let items = env.items(&sid).await;
    let (tool_id, duration) = items
        .iter()
        .find_map(|i| match i {
            ChatItem::Tool {
                id,
                name,
                duration_ms,
                ..
            } if name == "Bash" => Some((id.clone(), *duration_ms)),
            _ => None,
        })
        .expect("a Bash item");
    assert!(duration.is_some());
    let out = env
        .call(
            "session.toolOutput",
            json!({"sessionId": sid, "toolUseId": tool_id}),
        )
        .await;
    assert_eq!(out, json!({"output": "12 passing", "truncated": false}));
    let e = env
        .call_err(
            "session.toolOutput",
            json!({"sessionId": sid, "toolUseId": "toolu_nope"}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn thinking_gets_a_duration() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.send(&sid, "t:plain hi", None).await;
    env.wait_turns(&sid, 1).await;
    let items = env.items(&sid).await;
    let d = items.iter().find_map(|i| match i {
        ChatItem::Thinking { duration_ms, .. } => Some(*duration_ms),
        _ => None,
    });
    assert!(matches!(d, Some(Some(_))), "{items:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_messages_edit_and_promote() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    // While the agent waits on a permission, two messages queue.
    env.send(&sid, "t:hold", None).await;
    let (iid, _) = env.pending(&sid).await;
    let a = env.send(&sid, "first queued", Some("queue")).await;
    let b = env.send(&sid, "second queued", Some("queue")).await;
    assert_eq!(a.delivery, mx_proto::local::SendDelivery::Queued);
    env.call(
        "session.updateQueued",
        json!({"sessionId": sid, "messageId": a.message_id, "text": "first, edited"}),
    )
    .await;
    let items = env.items(&sid).await;
    assert!(
        items
            .iter()
            .any(|i| matches!(i, ChatItem::User { text, .. } if text == "first, edited"))
    );
    let e = env
        .call_err(
            "session.updateQueued",
            json!({"sessionId": sid, "messageId": a.message_id, "text": " "}),
        )
        .await;
    assert_eq!(e.code, -32602);
    // A pending request: send-now moves it to the front.
    let r = env
        .call(
            "session.promoteQueued",
            json!({"sessionId": sid, "messageId": b.message_id}),
        )
        .await;
    assert_eq!(r["delivery"], "queued");
    let queued: Vec<String> = env
        .items(&sid)
        .await
        .into_iter()
        .filter_map(|i| match i {
            ChatItem::User {
                id,
                delivery: mx_proto::UserDelivery::Queued,
                ..
            } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(queued, vec![b.message_id.clone(), a.message_id.clone()]);
    // Resolving lets the turn end; the promoted one runs next, then the other.
    env.resolve(&sid, &iid, "allow", json!({})).await;
    env.wait_turns(&sid, 3).await;
    let users: Vec<String> = env
        .items(&sid)
        .await
        .into_iter()
        .filter_map(|i| match i {
            ChatItem::User { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(
        users[1..],
        ["second queued".to_owned(), "first, edited".to_owned()]
    );
    // Sent messages can no longer be edited.
    let e = env
        .call_err(
            "session.updateQueued",
            json!({"sessionId": sid, "messageId": a.message_id, "text": "late"}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));

    // While a turn runs and can be steered, send-now steers.
    env.send(&sid, "t:steer", None).await;
    env.wait_status(&sid, SessionStatus::Working).await;
    let c = env.send(&sid, "follow-up", Some("queue")).await;
    assert_eq!(c.delivery, mx_proto::local::SendDelivery::Queued);
    let r = env
        .call(
            "session.promoteQueued",
            json!({"sessionId": sid, "messageId": c.message_id}),
        )
        .await;
    assert_eq!(r["delivery"], "steer");
    env.wait_turns(&sid, 4).await;
    let texts = TestEnv::assistant_texts(&env.items(&sid).await);
    assert!(
        texts.iter().any(|t| t == "Got your follow-up."),
        "{texts:?}"
    );
}

const SLASH_SCRIPT: &str = r##"{
  "turns": [
    {"match": "^/compact$", "steps": [{"assistant": "Compacted verbatim."}]},
    {"match": "<system_instruction>", "steps": [{"assistant": "Instructed."}]}
  ],
  "fallback": {"steps": [{"assistant": "Plain."}]}
}"##;

#[tokio::test(flavor = "multi_thread")]
async fn slash_commands_pass_through_verbatim() {
    let env = TestEnv::start_with(SLASH_SCRIPT, vec![]).await;
    let (ws, sid) = env.ready_session().await;
    // First message is a slash command: no instruction, no attachment list.
    env.send(&sid, "/compact", None).await;
    env.wait_turns(&sid, 1).await;
    // The next ordinary message gets the instruction.
    env.send(&sid, "hello", None).await;
    env.wait_turns(&sid, 2).await;
    let texts = TestEnv::assistant_texts(&env.items(&sid).await);
    assert_eq!(texts, vec!["Compacted verbatim.", "Instructed."]);
    // A slash command can't carry attachments.
    let att = env
        .call(
            "workspace.addAttachment",
            json!({"id": ws.id, "name": "n", "source": {"kind": "text", "text": "x"}}),
        )
        .await;
    let e = env
        .call_err(
            "session.send",
            json!({"sessionId": sid, "text": "/review", "clientMessageId": "s1",
                   "attachments": [att["path"]]}),
        )
        .await;
    assert_eq!(e.code, -32602);
}

#[tokio::test(flavor = "multi_thread")]
async fn new_conversation_replaces_the_active_session() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let ws = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "task": "t:plain first", "model": "opus", "effort": "high"}),
        )
        .await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let first = env
        .until("the task's session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    let s1 = env.session(&first).await;
    assert_eq!(s1.effort, Some(Effort::High));
    assert_eq!(s1.model.as_deref(), Some("opus"));
    env.wait_turns(&first, 1).await;

    let s2 = env
        .call("session.create", json!({"workspaceId": wid}))
        .await;
    let second = s2["id"].as_str().unwrap().to_owned();
    assert_eq!(s2["model"], "opus", "copied from the previous session");
    assert_eq!(s2["effort"], "high");
    assert_eq!(
        env.workspace(&wid).await.active_session_id.as_deref(),
        Some(second.as_str())
    );
    // The old conversation stays readable.
    assert!(!env.items(&first).await.is_empty());

    // Not while the active session works.
    env.send(&second, "t:slow", None).await;
    env.wait_status(&second, SessionStatus::Working).await;
    let e = env
        .call_err(
            "session.create",
            json!({"workspaceId": wid, "model": "sonnet", "effort": "low"}),
        )
        .await;
    assert_eq!(reason(&e), Some(ErrorReason::InvalidState));
    env.wait_turns(&second, 1).await;
    let s3 = env
        .call(
            "session.create",
            json!({"workspaceId": wid, "model": "sonnet", "effort": "low", "permissionMode": "plan"}),
        )
        .await;
    assert_eq!(
        (
            s3["model"].as_str(),
            s3["effort"].as_str(),
            s3["permissionMode"].as_str()
        ),
        (Some("sonnet"), Some("low"), Some("plan"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn needs_input_notifications_name_the_interaction() {
    let env = TestEnv::start().await;
    let (_ws, sid) = env.ready_session().await;
    env.call("subscribe", json!({"topics": ["notifications"]}))
        .await;
    env.send(&sid, "t:question", None).await;
    let ev = env
        .until("a needsInput notification", || async {
            let ev = env.client.next_event(Duration::from_millis(200)).await?;
            match (&ev.topic, &ev.body) {
                (Topic::Notifications, EventBody::Notify { interaction, .. }) => Some(*interaction),
                _ => None,
            }
        })
        .await;
    assert_eq!(ev, Some(mx_proto::InteractionKind::Question));
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_take_the_m2_keys() {
    let env = TestEnv::start().await;
    let s = env
        .call(
            "settings.update",
            json!({"defaultEffort": "xhigh", "notifyOnNeedsInput": false, "notificationSound": "Glass"}),
        )
        .await;
    assert_eq!(s["defaultEffort"], "xhigh");
    assert_eq!(s["notifyOnNeedsInput"], false);
    assert_eq!(s["notifyOnError"], true);
    assert_eq!(s["notificationSound"], "Glass");
    let s = env
        .call("settings.update", json!({"defaultEffort": null}))
        .await;
    assert!(s.get("defaultEffort").is_none());
    // A workspace created without an effort takes the default.
    env.call("settings.update", json!({"defaultEffort": "medium"}))
        .await;
    let repo = env.repo_id().await;
    let ws = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "task": "t:plain"}),
        )
        .await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    let sid = env
        .until("the task's session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    assert_eq!(env.session(&sid).await.effort, Some(Effort::Medium));

    // Without a task, an effort other than the default is kept on an idle
    // session made right away; the default alone makes no session.
    let ws = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "title": "No task", "effort": "low"}),
        )
        .await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    let sid = env
        .until("the idle session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    assert_eq!(env.session(&sid).await.effort, Some(Effort::Low));
    let ws = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "title": "Default effort", "effort": "medium"}),
        )
        .await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&wid, mx_proto::WorkspaceState::Ready)
        .await;
    assert_eq!(env.workspace(&wid).await.active_session_id, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_shutdown_answers_then_exits() {
    let mut env = TestEnv::start().await;
    let r = env.call("daemon.shutdown", json!({})).await;
    assert_eq!(r, json!({}));
    assert!(
        env.wait_exit(Duration::from_secs(15)),
        "multiplexd kept running"
    );
}
