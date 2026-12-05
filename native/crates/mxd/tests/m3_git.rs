//! M3 git (protocols.md §5.4.4) against a real multiplexd on a temp data
//! dir, temp repos, the scripted sidecar and a fake `gh`: review comments,
//! discard, diff options and the commit scope, merge check, commit message
//! suggestions, AI review, PR link/unlink and actions, check logs,
//! archive-on-merge rules and GitHub token injection.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use mx_proto::{ErrorReason, EventBody, Topic, WorkspaceState};
use serde_json::{Value, json};

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

async fn ready_workspace(env: &TestEnv) -> (String, PathBuf) {
    let repo = env.repo_id().await;
    let ws = env.call("workspace.create", json!({"repoId": repo})).await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    (wid, PathBuf::from(ws.path))
}

fn commit_file(dir: &Path, file: &str, content: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), content).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A fake gh. `pr view <branch>` answers PR #7 once origin has the branch
/// (state MERGED when `merged-<branch>` exists, `_` for `/`); `pr list`
/// lists one dependent PR when `deps-<branch>` exists; `api user -i`
/// accepts only GH_TOKEN=tok123 (or no token, as gh's own login "me").
/// Every call logs its args and `GH_TOKEN` / `GIT_CONFIG_COUNT`.
fn fake_gh(dir: &Path, origin: &Path) -> PathBuf {
    let gh = dir.join("bin/gh");
    std::fs::create_dir_all(gh.parent().unwrap()).unwrap();
    let body = format!(
        r#"#!/bin/sh
D='{dir}'
for a in "$@"; do printf '%s\n' "$a" >> "$D/gh.log"; done
echo "token=$GH_TOKEN config=$GIT_CONFIG_COUNT" >> "$D/gh.log"; echo -- >> "$D/gh.log"
key() {{ printf '%s' "$1" | tr '/' '_'; }}
case "$1 $2" in
  "repo view")
    case "$*" in
      *nameWithOwner*) echo '{{"nameWithOwner":"o/r"}}' ;;
      *) echo '{{"squashMergeAllowed":true,"rebaseMergeAllowed":false,"mergeCommitAllowed":true}}' ;;
    esac ;;
  "pr view")
    if [ "$3" = "https://github.com/other/repo/pull/5" ]; then
      echo '{{"number":5,"url":"https://github.com/other/repo/pull/5","title":"Elsewhere","state":"OPEN","isDraft":false,"baseRefName":"main","headRefName":"y","headRefOid":"abc","mergeable":"MERGEABLE"}}'; exit 0
    fi
    if [ "$3" = "42" ] || [ "$3" = "https://github.com/o/r/pull/42" ]; then
      echo '{{"number":42,"url":"https://github.com/o/r/pull/42","title":"Other","state":"OPEN","isDraft":false,"baseRefName":"main","headRefName":"x","headRefOid":"abc","mergeable":"MERGEABLE"}}'; exit 0
    fi
    sha=$(git --git-dir='{origin}' rev-parse --verify --quiet "refs/heads/$3") || {{ echo "no pull requests found for branch \"$3\"" >&2; exit 1; }}
    state=OPEN; [ -f "$D/merged-$(key "$3")" ] && state=MERGED
    printf '{{"number":7,"url":"https://github.com/o/r/pull/7","title":"Fix","state":"%s","isDraft":false,"baseRefName":"main","headRefName":"%s","headRefOid":"%s","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","statusCheckRollup":[{{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"FAILURE","workflowName":"CI","detailsUrl":"https://x/1"}}]}}\n' "$state" "$3" "$sha" ;;
  "pr list") if [ -f "$D/deps-$(key "$4")" ]; then echo '[{{"number":9}}]'; else echo '[]'; fi ;;
  "pr ready"|"pr edit") ;;
  "pr merge")
    if [ -f "$D/noauto" ]; then echo 'GraphQL: Auto merge is not allowed for this repository (enablePullRequestAutoMerge)' >&2; exit 1; fi ;;
  "api --method") echo '{{"message":"Unprocessable Entity","errors":["Can not approve your own pull request"]}}'; echo 'gh: Can not approve your own pull request (HTTP 422)' >&2; exit 1 ;;
  "api repos/{{owner}}/{{repo}}/assignees?per_page=100") echo '[{{"login":"ann","name":"Ann Lee"}},{{"login":"bob"}}]' ;;
  "api graphql")
    case "$*" in
      *threadId=T_missing*) echo '{{"data":{{"resolveReviewThread":null}}}}' ;;
      *threadId=T_1*) echo '{{"data":{{"resolveReviewThread":{{"thread":{{"id":"T_1","path":"f.txt","line":1,"diffSide":"RIGHT","isResolved":true,"isOutdated":false,"comments":{{"nodes":[{{"id":"C1","body":"nit","createdAt":"2025-01-02T03:04:05Z","author":{{"login":"ann"}}}}]}}}}}}}}}}' ;;
      *reviewThreads*) echo '{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"nodes":[{{"id":"T_1","path":"f.txt","line":1,"diffSide":"RIGHT","isResolved":false,"isOutdated":false,"comments":{{"nodes":[{{"id":"C1","body":"nit","createdAt":"2025-01-02T03:04:05Z","author":{{"login":"ann"}}}}]}}}}]}}}}}}}}}}' ;;
      *) echo '{{"data":{{"repository":{{"pullRequest":{{"commits":{{"nodes":[{{"commit":{{"statusCheckRollup":{{"contexts":{{"nodes":[{{"__typename":"CheckRun","name":"build","databaseId":77,"isRequired":true,"checkSuite":{{"workflowRun":{{"databaseId":5}}}}}}]}}}}}}}}]}}}}}}}}}}' ;;
    esac ;;
  "run view") printf 'build\tTest\t2025-01-02T03:04:05.0000000Z error: boom\n' ;;
  "run rerun") ;;
  "api user")
    if [ -z "$GH_TOKEN" ]; then printf 'HTTP/2.0 200 OK\r\nX-Oauth-Scopes: repo\r\n\r\n{{"login":"me"}}'; exit 0; fi
    if [ "$GH_TOKEN" = "tok123" ]; then printf 'HTTP/2.0 200 OK\r\nX-Oauth-Scopes: repo, workflow\r\n\r\n{{"login":"octo"}}'; exit 0; fi
    echo 'HTTP 401: Bad credentials' >&2; exit 1 ;;
  "api rate_limit") echo '{{"resources":{{"core":{{"remaining":5000,"reset":0}}}}}}' ;;
  *) echo "unexpected: gh $*" >&2; exit 2 ;;
esac
"#,
        dir = dir.display(),
        origin = origin.display(),
    );
    std::fs::write(&gh, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    gh
}

struct GhEnv {
    env: TestEnv,
    _fake: tempfile::TempDir,
    root: PathBuf,
}

/// A daemon with the fake gh and an `origin` for the test repo.
async fn with_fake_gh(extra: Vec<(String, String)>) -> GhEnv {
    let fake = tempfile::Builder::new()
        .prefix("mxgh")
        .tempdir_in("/tmp")
        .unwrap();
    let root = std::fs::canonicalize(fake.path()).unwrap();
    let origin = root.join("origin.git");
    let gh = fake_gh(&root, &origin);
    let mut env_vars = vec![
        (
            "MULTIPLEX_GH_PATH".to_owned(),
            gh.to_string_lossy().into_owned(),
        ),
        ("MULTIPLEX_PR_POLL_SECS".to_owned(), "1".to_owned()),
    ];
    env_vars.extend(extra);
    let env = TestEnv::start_with(SCRIPT, env_vars).await;
    git(
        &root,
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
    GhEnv {
        env,
        _fake: fake,
        root,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn features_are_listed() {
    let env = TestEnv::start().await;
    for f in [
        "prActions",
        "checkLogs",
        "rerunChecks",
        "reviewThreads",
        "reviewComments",
        "discard",
        "diffOptions",
        "mergeCheck",
        "agentReview",
        "archiveOnMerge",
        "githubAuth",
    ] {
        assert!(
            env.hello.features.iter().any(|x| x == f),
            "{f} missing from {:?}",
            env.hello.features
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn review_comments_crud_and_events() {
    let env = TestEnv::start().await;
    let (wid, _) = ready_workspace(&env).await;
    env.call("subscribe", json!({"topics": [format!("workspace:{wid}")]}))
        .await;
    let c = env
        .call(
            "reviewComments.add",
            json!({"workspaceId": wid, "path": "a.txt", "line": 3, "side": "new",
                   "lineText": "let x = 1", "body": "Rename x", "contentHash": "h1"}),
        )
        .await;
    assert_eq!(c["author"], "user");
    assert_eq!(c["state"], "draft");
    assert_eq!(c["contentHash"], "h1");
    let id = c["id"].as_str().unwrap().to_owned();
    let comments = env
        .until("a reviewComments event", || async {
            let ev = env.client.next_event(Duration::from_millis(200)).await?;
            match (&ev.topic, ev.body) {
                (Topic::Workspace(w), EventBody::ReviewComments { comments }) if *w == wid => {
                    (!comments.is_empty()).then_some(comments)
                }
                _ => None,
            }
        })
        .await;
    assert_eq!(comments[0].id, id);

    let u = env
        .call(
            "reviewComments.update",
            json!({"id": id, "body": "Rename x to count"}),
        )
        .await;
    assert_eq!(u["body"], "Rename x to count");
    env.call("reviewComments.markSent", json!({"ids": [id]}))
        .await;
    let l = env
        .call("reviewComments.list", json!({"workspaceId": wid}))
        .await;
    assert_eq!(l["comments"][0]["state"], "sent");
    // An unknown id fails the whole call with NOT_FOUND and changes nothing.
    let e = env
        .call_err("reviewComments.delete", json!({"ids": [id, "unknown"]}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let e = env
        .call_err("reviewComments.markSent", json!({"ids": ["nope"]}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let l = env
        .call("reviewComments.list", json!({"workspaceId": wid}))
        .await;
    assert_eq!(l["comments"][0]["id"], json!(id));
    env.call("reviewComments.delete", json!({"ids": [id]}))
        .await;
    let l = env
        .call("reviewComments.list", json!({"workspaceId": wid}))
        .await;
    assert_eq!(l["comments"], json!([]));
    // An empty list is a no-op.
    env.call("reviewComments.delete", json!({"ids": []})).await;
    let e = env
        .call_err("reviewComments.delete", json!({"ids": [id]}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));

    // Errors.
    let e = env
        .call_err(
            "reviewComments.add",
            json!({"workspaceId": wid, "path": "a", "line": 1, "side": "new", "lineText": "", "body": "  "}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err("reviewComments.update", json!({"id": "nope", "body": "x"}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let e = env
        .call_err("reviewComments.list", json!({"workspaceId": "nope"}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
}

/// Files edited outside an agent turn (an editor, a terminal) reach
/// `Workspace.stats` through the next `workspace.gitStatus`, so the
/// inspector's "Changes N" and the Artifacts card agree with the header's
/// uncommitted count.
#[tokio::test(flavor = "multi_thread")]
async fn git_status_refreshes_stale_stats() {
    let env = TestEnv::start().await;
    let (wid, root) = ready_workspace(&env).await;
    let files = |ws: &mx_proto::Workspace| ws.stats.map_or(0, |s| s.files);
    assert_eq!(files(&env.workspace(&wid).await), 0);

    std::fs::write(root.join("README.md"), "edited outside a turn\n").unwrap();
    std::fs::write(root.join("notes.txt"), "new\n").unwrap();
    let st = env.call("workspace.gitStatus", json!({"id": wid})).await;
    assert_eq!(
        st["uncommitted"]["files"].as_array().unwrap().len(),
        2,
        "{st}"
    );
    let ws = env
        .until("stats to follow the status", || async {
            let ws = env.workspace(&wid).await;
            (files(&ws) == 2).then_some(ws)
        })
        .await;
    let stats = ws.stats.unwrap();
    assert!(stats.additions >= 2, "{stats:?}");

    // Reverting the edits outside a turn clears them the same way.
    git(&root, &["checkout", "--", "README.md"]);
    std::fs::remove_file(root.join("notes.txt")).unwrap();
    env.call("workspace.gitStatus", json!({"id": wid})).await;
    env.until("stats to clear", || async {
        (files(&env.workspace(&wid).await) == 0).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn discard_files_checkpoints_first() {
    let env = TestEnv::start().await;
    let (wid, root) = ready_workspace(&env).await;
    std::fs::write(root.join("README.md"), "changed\n").unwrap();
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    std::fs::write(root.join("keep.txt"), "keep\n").unwrap();
    let before = std::fs::read_to_string(env.repo.join("README.md")).unwrap();
    let r = env
        .call(
            "workspace.discardFiles",
            json!({"id": wid, "paths": ["README.md", "./new.txt"]}),
        )
        .await;
    let cp = r["checkpoint"].as_str().unwrap().to_owned();
    assert!(cp.starts_with("discard-"), "{cp}");
    assert_eq!(r["discarded"], json!(["README.md", "new.txt"]));
    let note = r["note"].as_str().unwrap();
    assert!(note.contains("`README.md`, `new.txt`"), "{note}");
    assert!(note.contains(&cp), "{note}");
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        before
    );
    assert!(!root.join("new.txt").exists());
    assert!(root.join("keep.txt").exists());
    // The checkpoint has the discarded contents.
    let saved = git(
        &root,
        &[
            "show",
            &format!("refs/multiplex/checkpoints/{cp}:README.md"),
        ],
    );
    assert_eq!(saved, "changed");

    // A file whose changes are committed has nothing to discard: no
    // checkpoint, no note, untouched. With an uncommitted edit on top, only
    // that edit goes.
    commit_file(&root, "c.txt", "committed\n", "add c");
    let r = env
        .call(
            "workspace.discardFiles",
            json!({"id": wid, "paths": ["c.txt"]}),
        )
        .await;
    assert!(r.get("checkpoint").is_none_or(Value::is_null), "{r}");
    assert!(r.get("note").is_none_or(Value::is_null), "{r}");
    assert_eq!(r["discarded"], json!([]));
    assert_eq!(
        std::fs::read_to_string(root.join("c.txt")).unwrap(),
        "committed\n"
    );
    std::fs::write(root.join("c.txt"), "edited\n").unwrap();
    std::fs::write(root.join("u.txt"), "untracked\n").unwrap();
    let r = env
        .call(
            "workspace.discardFiles",
            json!({"id": wid, "paths": ["c.txt", "keep.txt", "u.txt"]}),
        )
        .await;
    // keep.txt was committed with c.txt: nothing to discard there.
    assert_eq!(r["discarded"], json!(["c.txt", "u.txt"]));
    assert!(root.join("keep.txt").exists());
    assert!(!root.join("u.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("c.txt")).unwrap(),
        "committed\n"
    );

    for bad in [json!([]), json!(["../x"]), json!([".git/config"])] {
        let e = env
            .call_err("workspace.discardFiles", json!({"id": wid, "paths": bad}))
            .await;
        assert_eq!(e.code, -32602, "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn diff_commit_scope_whitespace_and_context() {
    let env = TestEnv::start().await;
    let (wid, root) = ready_workspace(&env).await;
    let lines: String = (1..=12).map(|i| format!("line {i}\n")).collect();
    commit_file(&root, "f.txt", &lines, "add f");
    let changed = lines
        .replace("line 1\n", "line  1\n")
        .replace("line 12", "LINE 12");
    let sha = commit_file(&root, "f.txt", &changed, "edit f");

    let d = env
        .call(
            "workspace.diff",
            json!({"id": wid, "scope": "commit", "commit": sha}),
        )
        .await;
    assert_eq!(d["files"][0]["path"], "f.txt");
    assert_eq!(d["stats"]["additions"], 2);
    assert_eq!(d["baseRef"].as_str().unwrap().len(), 7);
    let d = env
        .call(
            "workspace.diff",
            json!({"id": wid, "scope": "commit", "commit": sha, "ignoreWhitespace": true}),
        )
        .await;
    assert_eq!(d["stats"]["additions"], 1);
    let d = env
        .call(
            "workspace.diff",
            json!({"id": wid, "scope": "commit", "commit": sha, "ignoreWhitespace": true, "context": 20}),
        )
        .await;
    assert!(d["files"][0]["hunks"][0]["lines"].as_array().unwrap().len() >= 12);

    // The branch scope names its base.
    let d = env
        .call("workspace.diff", json!({"id": wid, "scope": "branch"}))
        .await;
    assert_eq!(d["baseRef"], "main");

    let e = env
        .call_err("workspace.diff", json!({"id": wid, "scope": "commit"}))
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err(
            "workspace.diff",
            json!({"id": wid, "scope": "branch", "context": 500}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err(
            "workspace.diff",
            json!({"id": wid, "scope": "commit", "commit": "0000000000000000000000000000000000000000"}),
        )
        .await;
    assert_ne!(e.code, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_check_finds_conflicts() {
    let env = TestEnv::start().await;
    let (wid, root) = ready_workspace(&env).await;
    let r = env.call("workspace.mergeCheck", json!({"id": wid})).await;
    assert_eq!(r["state"], "clean");
    commit_file(&root, "README.md", "mine\n", "mine");
    commit_file(&env.repo, "README.md", "theirs\n", "theirs");
    let r = env.call("workspace.mergeCheck", json!({"id": wid})).await;
    assert_eq!(r["state"], "conflicts", "{r}");
    assert_eq!(r["files"], json!(["README.md"]));
    assert_eq!(r["targetRef"], "main");
}

#[tokio::test(flavor = "multi_thread")]
async fn suggest_commit_message_and_review_tab() {
    let env = TestEnv::start().await;
    let (wid, root) = ready_workspace(&env).await;
    let e = env
        .call_err("workspace.suggestCommitMessage", json!({"id": wid}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::InvalidState));
    std::fs::write(root.join("x.txt"), "x\n").unwrap();
    let r = env
        .call("workspace.suggestCommitMessage", json!({"id": wid}))
        .await;
    assert_eq!(r["message"], "Scripted title");

    let r = env.call("workspace.review", json!({"id": wid})).await;
    let sid = r["sessionId"].as_str().unwrap().to_owned();
    let ws = env.workspace(&wid).await;
    assert_eq!(ws.active_session_id.as_deref(), Some(sid.as_str()));
    env.wait_turns(&sid, 1).await;
    let text = serde_json::to_string(&env.items(&sid).await).unwrap();
    assert!(text.contains("GetWorkspaceDiff"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_link_unlink_logs_and_rerun() {
    let g = with_fake_gh(Vec::new()).await;
    let env = &g.env;
    let (wid, root) = ready_workspace(env).await;
    commit_file(&root, "f.txt", "f\n", "feature");
    env.call("workspace.push", json!({"id": wid})).await;
    let r = env
        .call("workspace.prStatus", json!({"id": wid, "refresh": true}))
        .await;
    assert_eq!(r["pr"]["number"], 7);
    // Extras fill required, run and job ids.
    assert_eq!(r["pr"]["checks"][0]["required"], true);
    assert_eq!(r["pr"]["checks"][0]["runId"], 5);
    let ws = env.workspace(&wid).await;
    assert_eq!(ws.linked_pr.as_ref().map(|l| l.number), Some(7));

    let log = env
        .call(
            "workspace.checkLogs",
            json!({"id": wid, "checkName": "build"}),
        )
        .await;
    assert_eq!(log["source"], "actions");
    assert_eq!(log["text"], "error: boom");
    let e = env
        .call_err(
            "workspace.checkLogs",
            json!({"id": wid, "checkName": "nope"}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let r = env.call("workspace.rerunChecks", json!({"id": wid})).await;
    assert_eq!(r["rerun"], 1);

    // Link another PR by number; then unlink: branch matching skips #42.
    let ws = env
        .call("workspace.prLink", json!({"id": wid, "pr": 42}))
        .await;
    assert_eq!(ws["linkedPr"]["number"], 42);
    assert_eq!(ws["linkedPr"]["provenance"], "user");
    let r = env
        .call("workspace.prStatus", json!({"id": wid, "refresh": true}))
        .await;
    assert_eq!(r["pr"]["number"], 42);
    let ws = env.call("workspace.prUnlink", json!({"id": wid})).await;
    assert!(ws.get("linkedPr").is_none_or(Value::is_null), "{ws}");
    let r = env
        .call("workspace.prStatus", json!({"id": wid, "refresh": true}))
        .await;
    // #7 (the branch's PR) is found again since #42 was the unlinked one.
    assert_eq!(r["pr"]["number"], 7);

    let e = env
        .call_err("workspace.prLink", json!({"id": wid, "pr": "not a pr"}))
        .await;
    assert_ne!(e.code, 0);
    // A URL of another repository's PR is refused; this repository's is
    // linked.
    let e = env
        .call_err(
            "workspace.prLink",
            json!({"id": wid, "pr": "https://github.com/other/repo/pull/5"}),
        )
        .await;
    assert_eq!(e.code, -32602, "{e:?}");
    assert!(e.message.contains("other/repo"), "{}", e.message);
    let ws = env
        .call(
            "workspace.prLink",
            json!({"id": wid, "pr": "https://github.com/o/r/pull/42"}),
        )
        .await;
    assert_eq!(ws["linkedPr"]["number"], 42);
    env.call("workspace.prUnlink", json!({"id": wid})).await;
    let log = std::fs::read_to_string(g.root.join("gh.log")).unwrap();
    assert!(log.contains("run\nrerun\n5\n--failed\n"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_on_merge_rules() {
    let g = with_fake_gh(Vec::new()).await;
    let env = &g.env;
    env.call("settings.update", json!({"archiveOnMerge": true}))
        .await;
    env.call("subscribe", json!({"topics": ["notifications"]}))
        .await;
    let (a, root_a) = ready_workspace(env).await;
    let (b, root_b) = ready_workspace(env).await;
    for (id, root) in [(&a, &root_a), (&b, &root_b)] {
        commit_file(root, "f.txt", "f\n", "feature");
        env.call("workspace.push", json!({"id": id})).await;
    }
    for id in [&a, &b] {
        env.until("the poller to find the PR", || async {
            env.workspace(id).await.pr.map(|_| ())
        })
        .await;
    }
    let key_a = env.workspace(&a).await.branch.replace('/', "_");
    let key_b = env.workspace(&b).await.branch.replace('/', "_");
    // B has a PR based on its branch: it stays.
    std::fs::write(g.root.join(format!("deps-{key_b}")), "").unwrap();
    for k in [&key_a, &key_b] {
        std::fs::write(g.root.join(format!("merged-{k}")), "").unwrap();
    }
    env.wait_ws_state(&a, WorkspaceState::Archived).await;
    let toast = env
        .until("the archive toast", || async {
            let ev = env.client.next_event(Duration::from_millis(200)).await?;
            match ev.body {
                EventBody::Toast { toast } => Some(toast),
                _ => None,
            }
        })
        .await;
    assert_eq!(toast.title, "PR merged and workspace archived");
    assert_eq!(toast.workspace_id.as_deref(), Some(a.as_str()));
    env.until("B's merge to be seen", || async {
        let w = env.workspace(&b).await;
        (w.pr.map(|p| p.state) == Some(mx_proto::PrState::Merged)).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(env.workspace(&b).await.state, WorkspaceState::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn github_token_injection() {
    let g = with_fake_gh(Vec::new()).await;
    let env = &g.env;
    let s = env.call("github.authStatus", json!({})).await;
    assert_eq!(s["mode"], "gh");
    assert_eq!(s["gh"]["loggedIn"], true);
    assert_eq!(s["gh"]["user"], "me");
    assert_eq!(s["token"]["set"], false);

    let e = env
        .call_err("github.setToken", json!({"token": "wrong"}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::GhFailed));
    assert_eq!(kind(&e).as_deref(), Some("auth"));

    let s = env
        .call("github.setToken", json!({"token": "tok123"}))
        .await;
    assert_eq!(s["mode"], "token");
    assert_eq!(s["token"]["user"], "octo");
    assert_eq!(s["token"]["scopes"], json!(["repo", "workflow"]));
    let st = env.state().await;
    assert_eq!(
        st.settings.m3.github_auth,
        mx_proto::m3::git::GithubAuthMode::Token
    );

    // gh and network git now carry the token and the credential helper.
    let (wid, root) = ready_workspace(env).await;
    commit_file(&root, "f.txt", "f\n", "feature");
    env.call("workspace.push", json!({"id": wid})).await;
    env.call("workspace.prStatus", json!({"id": wid, "refresh": true}))
        .await;
    let log = std::fs::read_to_string(g.root.join("gh.log")).unwrap();
    assert!(log.contains("pr\nview\n"), "{log}");
    let view_call = log
        .split("--\n")
        .find(|c| c.starts_with("pr\nview\n"))
        .unwrap();
    assert!(view_call.contains("token=tok123 config=2"), "{view_call}");

    let s = env.call("github.setToken", json!({"token": null})).await;
    assert_eq!(s["mode"], "gh");
    assert_eq!(s["token"]["set"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_actions_reviewers_and_threads() {
    let g = with_fake_gh(Vec::new()).await;
    let env = &g.env;
    // Without a PR: INVALID_STATE.
    let (bare, _) = ready_workspace(env).await;
    for (method, params) in [
        ("workspace.prReady", json!({"id": bare, "ready": true})),
        ("workspace.prEdit", json!({"id": bare, "title": "T"})),
        (
            "workspace.prAutoMerge",
            json!({"id": bare, "enabled": true}),
        ),
        ("workspace.prApprove", json!({"id": bare})),
        (
            "workspace.prRequestReview",
            json!({"id": bare, "reviewers": ["ann"]}),
        ),
        ("workspace.reviewThreads", json!({"id": bare})),
    ] {
        let e = env.call_err(method, params).await;
        assert_eq!(e.reason(), Some(ErrorReason::InvalidState), "{method}");
    }

    let (wid, root) = ready_workspace(env).await;
    commit_file(&root, "f.txt", "f\n", "feature");
    env.call("workspace.push", json!({"id": wid})).await;

    let r = env
        .call("workspace.prReady", json!({"id": wid, "ready": false}))
        .await;
    assert_eq!(r["pr"]["number"], 7);
    let r = env
        .call(
            "workspace.prEdit",
            json!({"id": wid, "title": "Better title", "base": "main"}),
        )
        .await;
    assert_eq!(r["pr"]["number"], 7);
    let e = env
        .call_err("workspace.prEdit", json!({"id": wid, "title": "  "}))
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err("workspace.prEdit", json!({"id": wid, "base": "bad..name"}))
        .await;
    assert_eq!(e.code, -32602);

    env.call(
        "workspace.prAutoMerge",
        json!({"id": wid, "enabled": true, "method": "squash"}),
    )
    .await;
    env.call(
        "workspace.prAutoMerge",
        json!({"id": wid, "enabled": false}),
    )
    .await;
    let e = env
        .call_err(
            "workspace.prAutoMerge",
            json!({"id": wid, "enabled": true, "method": "rebase"}),
        )
        .await;
    assert_eq!(e.code, -32602, "rebase is not allowed in this repository");
    std::fs::write(g.root.join("noauto"), "").unwrap();
    let e = env
        .call_err("workspace.prAutoMerge", json!({"id": wid, "enabled": true}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::GhFailed));
    assert_eq!(kind(&e).as_deref(), Some("notAllowed"));

    let e = env
        .call_err("workspace.prApprove", json!({"id": wid}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::GhFailed));
    assert_eq!(kind(&e).as_deref(), Some("notAllowed"));

    let r = env
        .call(
            "workspace.prReviewerCandidates",
            json!({"id": wid, "query": "lee"}),
        )
        .await;
    assert_eq!(r["users"], json!([{"login": "ann", "name": "Ann Lee"}]));
    let r = env
        .call("workspace.prReviewerCandidates", json!({"id": wid}))
        .await;
    assert_eq!(r["users"].as_array().map(Vec::len), Some(2));
    env.call(
        "workspace.prRequestReview",
        json!({"id": wid, "reviewers": ["ann", "bob"]}),
    )
    .await;
    let e = env
        .call_err(
            "workspace.prRequestReview",
            json!({"id": wid, "reviewers": []}),
        )
        .await;
    assert_eq!(e.code, -32602);
    let e = env
        .call_err(
            "workspace.prRequestReview",
            json!({"id": wid, "reviewers": ["no spaces"]}),
        )
        .await;
    assert_eq!(e.code, -32602);

    let r = env
        .call("workspace.reviewThreads", json!({"id": wid}))
        .await;
    assert_eq!(r["threads"][0]["id"], "T_1");
    assert_eq!(r["threads"][0]["comments"][0]["author"], "ann");
    let t = env
        .call(
            "workspace.resolveThread",
            json!({"id": wid, "threadId": "T_1", "resolved": true}),
        )
        .await;
    assert_eq!(t["isResolved"], true);
    let e = env
        .call_err(
            "workspace.resolveThread",
            json!({"id": wid, "threadId": "T_missing", "resolved": true}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let e = env
        .call_err(
            "workspace.resolveThread",
            json!({"id": wid, "threadId": " ", "resolved": true}),
        )
        .await;
    assert_eq!(e.code, -32602);

    let log = std::fs::read_to_string(g.root.join("gh.log")).unwrap();
    assert!(log.contains("pr\nready\n7\n--undo\n"), "{log}");
    assert!(log.contains("--title=Better title\n--base=main\n"), "{log}");
    assert!(log.contains("pr\nmerge\n7\n--auto\n--squash\n"), "{log}");
    assert!(log.contains("pr\nmerge\n7\n--disable-auto\n"), "{log}");
    assert!(log.contains("--add-reviewer\nann,bob\n"), "{log}");
    assert!(log.contains("event=APPROVE"), "{log}");
}
