//! M4 git (protocols §6.4.2) against a real multiplexd on a temp data dir,
//! temp repos with bare `origin`s, the scripted sidecar and a fake `gh`
//! that keeps its pull requests in a JSON file: stacks (get, submit,
//! restack, conflicts, detach, parent merged), every `stack.*` error kind,
//! per-member git of a project workspace, the merge queue in `PrSummary`.

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use mx_proto::{EventBody, Topic, WorkspaceState};
use serde_json::{Value, json};

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// A fake gh in Python. Pull requests live in `<dir>/gh.json`
/// (`{"next": n, "prs": [{repo, number, branch, base, state, title, body,
/// draft, queue}]}`), keyed by the repository (`origin`'s folder name).
/// Every call is logged to `<dir>/gh.log`, one JSON array per line.
fn fake_gh(dir: &Path) -> PathBuf {
    let gh = dir.join("bin/gh");
    std::fs::create_dir_all(gh.parent().unwrap()).unwrap();
    let body = format!(
        r#"#!/usr/bin/python3 -I
import json, os, subprocess, sys
D = {dir:?}
args = sys.argv[1:]
with open(os.path.join(D, "gh.log"), "a") as f:
    f.write(json.dumps(args) + "\n")
state_path = os.path.join(D, "gh.json")
try:
    S = json.load(open(state_path))
except Exception:
    S = {{"next": 1, "prs": []}}
def save():
    json.dump(S, open(state_path, "w"))
def git(*a):
    r = subprocess.run(["git", *a], capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else ""
REPO = os.path.basename(git("config", "--get", "remote.origin.url")).removesuffix(".git")
def url(p): return "https://github.com/o/%s/pull/%d" % (p["repo"], p["number"])
def find(ref):
    mine = [p for p in S["prs"] if p["repo"] == REPO]
    if ref.startswith("https://"): ref = ref.rstrip("/").rsplit("/", 1)[-1]
    if ref.isdigit():
        return next((p for p in mine if p["number"] == int(ref)), None)
    live = [p for p in mine if p["branch"] == ref]
    live.sort(key=lambda p: p["state"] != "OPEN")
    return live[0] if live else None
def view(p):
    sha = git("rev-parse", "--verify", "--quiet", "refs/remotes/origin/" + p["branch"]) or "0" * 40
    return {{"number": p["number"], "url": url(p), "title": p["title"], "state": p["state"],
            "isDraft": p.get("draft", False), "baseRefName": p["base"], "headRefName": p["branch"],
            "headRefOid": sha, "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN",
            "statusCheckRollup": [], "additions": 1, "deletions": 0}}
def opt(name):
    for a in args:
        if a.startswith("--" + name + "="): return a.split("=", 1)[1]
    return None
cmd = " ".join(args[:2])
if cmd == "repo view":
    if "nameWithOwner" in " ".join(args): print(json.dumps({{"nameWithOwner": "o/" + REPO}}))
    else: print(json.dumps({{"squashMergeAllowed": True, "rebaseMergeAllowed": False, "mergeCommitAllowed": True}}))
elif cmd == "pr view":
    p = find(args[2])
    if p is None:
        sys.stderr.write('no pull requests found for branch "%s"\n' % args[2]); sys.exit(1)
    fields = args[args.index("--json") + 1]
    print(json.dumps({{"body": p["body"]}} if fields == "body" else view(p)))
elif cmd == "pr create":
    head, base = opt("head"), opt("base")
    existing = find(head)
    if existing and existing["state"] == "OPEN":
        sys.stderr.write("a pull request for branch already exists:\n" + url(existing) + "\n"); sys.exit(1)
    p = {{"repo": REPO, "number": S["next"], "branch": head, "base": base, "state": "OPEN",
         "title": opt("title") or "", "body": sys.stdin.read(), "draft": "--draft" in args}}
    S["next"] += 1; S["prs"].append(p); save()
    print(url(p))
elif cmd == "pr edit":
    p = find(args[2])
    if p is None: sys.stderr.write("no such pull request\n"); sys.exit(1)
    if opt("base"): p["base"] = opt("base")
    if opt("title"): p["title"] = opt("title")
    if "--body-file=-" in args: p["body"] = sys.stdin.read()
    save()
elif cmd == "pr list":
    base = args[args.index("--base") + 1]
    print(json.dumps([{{"number": p["number"]}} for p in S["prs"]
                      if p["repo"] == REPO and p["base"] == base and p["state"] == "OPEN"]))
elif cmd == "api graphql":
    q = next((a for a in args if a.startswith("number=")), "number=0")
    n = int(q.split("=")[1])
    p = next((p for p in S["prs"] if p["repo"] == REPO and p["number"] == n), None)
    entry = p.get("queue") if p else None
    print(json.dumps({{"data": {{"repository": {{"pullRequest": {{"mergeQueueEntry": entry}}}}}}}}))
elif cmd == "api user":
    if os.path.exists(os.path.join(D, "signed-out")):
        sys.stderr.write("To get started with GitHub CLI, please run:  gh auth login\n"); sys.exit(4)
    print("HTTP/2.0 200 OK\nX-Oauth-Scopes: repo\n\n" + json.dumps({{"login": "me"}}))
elif cmd == "api rate_limit":
    print(json.dumps({{"resources": {{"core": {{"remaining": 5000, "reset": 0}}}}}}))
else:
    sys.stderr.write("unexpected: gh %s\n" % " ".join(args)); sys.exit(2)
"#,
        dir = dir.to_string_lossy(),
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

impl GhEnv {
    fn prs(&self) -> Vec<Value> {
        let v: Value = std::fs::read_to_string(self.root.join("gh.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({"prs": []}));
        v["prs"].as_array().cloned().unwrap_or_default()
    }

    fn pr(&self, branch: &str) -> Option<Value> {
        self.prs()
            .into_iter()
            .find(|p| p["branch"] == branch && p["state"] == "OPEN")
    }

    /// Changes the fake's PR of `branch` (e.g. merges it).
    fn edit_pr(&self, branch: &str, f: impl Fn(&mut Value)) {
        let path = self.root.join("gh.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for p in v["prs"].as_array_mut().unwrap() {
            if p["branch"] == branch {
                f(p);
            }
        }
        std::fs::write(&path, v.to_string()).unwrap();
    }

    /// Changes the fake's PR of `branch` in repository `repo` only.
    fn edit_pr_in(&self, repo: &str, branch: &str, f: impl Fn(&mut Value)) {
        let path = self.root.join("gh.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for p in v["prs"].as_array_mut().unwrap() {
            if p["branch"] == branch && p["repo"] == repo {
                f(p);
            }
        }
        std::fs::write(&path, v.to_string()).unwrap();
    }

    /// A bare `origin` for a repo.
    fn origin_for(&self, repo: &Path, name: &str) {
        let origin = self.root.join(format!("{name}.git"));
        git(
            &self.root,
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
    }
}

async fn with_fake_gh() -> GhEnv {
    let fake = tempfile::Builder::new()
        .prefix("mxgh4")
        .tempdir_in("/tmp")
        .unwrap();
    let root = std::fs::canonicalize(fake.path()).unwrap();
    let gh = fake_gh(&root);
    let env = TestEnv::start_with(
        SCRIPT,
        vec![
            (
                "MULTIPLEX_GH_PATH".to_owned(),
                gh.to_string_lossy().into_owned(),
            ),
            ("MULTIPLEX_PR_POLL_SECS".to_owned(), "1".to_owned()),
        ],
    )
    .await;
    let g = GhEnv {
        env,
        _fake: fake,
        root,
    };
    g.origin_for(&g.env.repo.clone(), "demo");
    g
}

fn commit_file(dir: &Path, file: &str, content: &str, msg: &str) {
    std::fs::write(dir.join(file), content).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
}

async fn create(env: &TestEnv, params: Value) -> (String, PathBuf, String) {
    let ws = env.call("workspace.create", params).await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    (wid, PathBuf::from(&ws.path), ws.branch)
}

/// Waits for a job to end; returns it.
async fn job(env: &TestEnv, job: &Value) -> Value {
    let id = job["id"].as_str().unwrap().to_owned();
    env.until_for(&format!("job {id}"), Duration::from_secs(60), || async {
        let v = env.call("job.list", json!({"includeFinished": true})).await;
        v["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == id.as_str() && j["state"] != "running")
            .cloned()
    })
    .await
}

fn has(env: &TestEnv, feature: &str) -> bool {
    env.hello.features.iter().any(|f| f == feature)
}

#[tokio::test(flavor = "multi_thread")]
async fn features_are_listed() {
    let env = TestEnv::start().await;
    for f in ["memberGit", "stacks", "prMergeQueue"] {
        assert!(has(&env, f), "{f} missing from {:?}", env.hello.features);
    }
}

/// A 3-deep stack: get, submit (chained bases, the managed block in every
/// body, re-submit keeps the author's text), restack of two descendants,
/// a conflict that leaves every worktree clean, and the parent merged.
#[tokio::test(flavor = "multi_thread")]
async fn stack_submit_restack_and_parent_merge() {
    let g = with_fake_gh().await;
    let env = &g.env;
    let repo = env.repo_id().await;
    let (a, a_path, a_branch) = create(env, json!({"repoId": repo, "title": "Parser"})).await;
    commit_file(&a_path, "parser.txt", "parse\n", "parser");
    let (b, b_path, b_branch) = create(
        env,
        json!({"repoId": repo, "title": "Use parser", "source": {"kind": "stack", "parentWorkspaceId": a}}),
    )
    .await;
    commit_file(&b_path, "use.txt", "use\n", "use parser");
    let (c, c_path, c_branch) = create(
        env,
        json!({"repoId": repo, "title": "Docs", "source": {"kind": "stack", "parentWorkspaceId": b}}),
    )
    .await;
    commit_file(&c_path, "docs.txt", "docs\n", "docs");
    assert!(c_path.join("parser.txt").is_file() && c_path.join("use.txt").is_file());

    // stack.get: root first, the parent branches chained.
    let s = env.call("stack.get", json!({"workspaceId": c})).await;
    let e = s["entries"].as_array().unwrap();
    assert_eq!(
        e.iter()
            .map(|x| x["workspaceId"].clone())
            .collect::<Vec<_>>(),
        vec![json!(a), json!(b), json!(c)]
    );
    assert_eq!(e[0]["parentBranch"], "main");
    assert_eq!(e[1]["parentBranch"], a_branch.as_str());
    assert_eq!(e[2]["parentBranch"], b_branch.as_str());
    assert!(
        e.iter()
            .all(|x| x["needsRestack"] == false && x["state"] == "open")
    );
    assert_eq!(e[2]["ahead"], 1);
    // A lone workspace is a stack of one.
    let (lone, _, _) = create(env, json!({"repoId": repo})).await;
    let s = env.call("stack.get", json!({"workspaceId": lone})).await;
    assert_eq!(s["entries"].as_array().unwrap().len(), 1);

    // Submit from the middle: three PRs with chained bases.
    let j = job(
        env,
        &env.call("stack.submit", json!({"workspaceId": b})).await,
    )
    .await;
    assert_eq!(j["state"], "succeeded", "{j}");
    assert_eq!(j["kind"], "stackSubmit");
    let prs = j["result"]["prs"].as_array().unwrap();
    assert_eq!(prs.len(), 3);
    assert!(prs.iter().all(|p| p["created"] == true));
    let (pa, pb, pc) = (
        g.pr(&a_branch).unwrap(),
        g.pr(&b_branch).unwrap(),
        g.pr(&c_branch).unwrap(),
    );
    assert_eq!(pa["base"], "main");
    assert_eq!(pb["base"], a_branch.as_str());
    assert_eq!(pc["base"], b_branch.as_str());
    for (p, me) in [(&pa, "Parser"), (&pb, "Use parser"), (&pc, "Docs")] {
        let body = p["body"].as_str().unwrap();
        assert!(body.contains("<!-- multiplex-stack -->"), "{body}");
        assert!(body.contains("<!-- /multiplex-stack -->"), "{body}");
        assert!(
            body.contains(&format!("{me}** ← this pull request")),
            "{body}"
        );
        assert_eq!(body.matches("← this pull request").count(), 1);
    }
    let nb = pb["number"].as_u64().unwrap();
    assert!(
        pa["body"]
            .as_str()
            .unwrap()
            .contains(&format!("#{nb} Use parser"))
    );

    // The author writes around the block; a re-submit keeps it.
    g.edit_pr(&b_branch, |p| {
        let body = p["body"].as_str().unwrap().to_owned();
        p["body"] = json!(format!("My notes.\n\n{body}\n\nThanks!"));
    });
    let j = job(
        env,
        &env.call("stack.submit", json!({"workspaceId": c})).await,
    )
    .await;
    assert_eq!(j["state"], "succeeded", "{j}");
    assert!(
        j["result"]["prs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["created"] == false)
    );
    assert_eq!(g.prs().len(), 3, "no new PRs");
    let body = g.pr(&b_branch).unwrap()["body"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        body.starts_with("My notes.\n\n<!-- multiplex-stack -->"),
        "{body}"
    );
    assert!(
        body.ends_with("<!-- /multiplex-stack -->\n\nThanks!"),
        "{body}"
    );
    assert_eq!(body.matches("<!-- multiplex-stack -->").count(), 1);

    // The root moves: both descendants need a restack, and get one.
    commit_file(&a_path, "parser2.txt", "more\n", "parser 2");
    let s = env.call("stack.get", json!({"workspaceId": a})).await;
    assert_eq!(s["entries"][1]["needsRestack"], true);
    let j = job(
        env,
        &env.call("stack.restack", json!({"workspaceId": a})).await,
    )
    .await;
    assert_eq!(j["state"], "succeeded", "{j}");
    assert_eq!(j["kind"], "restack");
    assert_eq!(j["result"]["restacked"], json!([b, c]));
    assert!(c_path.join("parser2.txt").is_file());
    assert_eq!(
        git(
            &c_path,
            &["rev-list", "--count", &format!("{b_branch}..HEAD")]
        ),
        "1"
    );
    let s = env.call("stack.get", json!({"workspaceId": a})).await;
    assert!(
        s["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["needsRestack"] == false)
    );

    // Uncommitted work anywhere in the stack refuses a restack.
    std::fs::write(b_path.join("wip.txt"), "wip").unwrap();
    let err = env
        .call_err("stack.restack", json!({"workspaceId": a}))
        .await;
    assert_eq!(kind(&err).as_deref(), Some("dirty"));
    assert_eq!(err.data.as_ref().unwrap()["workspaceIds"], json!([b]));
    std::fs::remove_file(b_path.join("wip.txt")).unwrap();

    // A conflict stops at the conflicting workspace and changes nothing.
    commit_file(&c_path, "shared.txt", "child\n", "child edits shared");
    commit_file(&a_path, "shared.txt", "root\n", "root edits shared");
    let c_head = git(&c_path, &["rev-parse", "HEAD"]);
    let j = job(
        env,
        &env.call("stack.restack", json!({"workspaceId": a})).await,
    )
    .await;
    assert_eq!(j["state"], "failed", "{j}");
    assert_eq!(j["error"]["reason"], "GIT_FAILED", "{j}");
    assert_eq!(j["error"]["kind"], "conflict", "{j}");
    assert!(
        j["error"]["message"]
            .as_str()
            .unwrap()
            .contains("shared.txt"),
        "{j}"
    );
    assert_eq!(j["result"]["conflict"]["workspaceId"], c.as_str());
    assert_eq!(j["result"]["conflict"]["files"], json!(["shared.txt"]));
    assert_eq!(j["result"]["restacked"], json!([b]));
    assert_eq!(git(&c_path, &["rev-parse", "HEAD"]), c_head);
    assert_eq!(git(&c_path, &["status", "--porcelain"]), "");
    assert_eq!(git(&b_path, &["status", "--porcelain"]), "");

    // The root's PR merges: its child moves to the trunk, its PR is
    // retargeted, and a toast offers Restack.
    env.call("subscribe", json!({"topics": ["notifications"]}))
        .await;
    g.edit_pr(&a_branch, |p| p["state"] = json!("MERGED"));
    env.until("the child re-parented", || async {
        let w = env.workspace(&b).await;
        (w.stack_parent_id.is_none() && w.target_branch == "main").then_some(())
    })
    .await;
    env.until("the child's PR retargeted", || async {
        (g.pr(&b_branch)?["base"] == "main").then_some(())
    })
    .await;
    let toast = env
        .until("a Restack toast", || async {
            let ev = env.client.next_event(Duration::from_millis(200)).await?;
            match (&ev.topic, ev.body) {
                (Topic::Notifications, EventBody::Toast { toast })
                    if toast.workspace_id.as_deref() == Some(b.as_str()) =>
                {
                    Some(toast)
                }
                _ => None,
            }
        })
        .await;
    let action = toast.action.unwrap();
    assert_eq!(action.label, "Restack");
    assert_eq!(action.url, format!("multiplex://workspace/{b}/restack"));
    // The grandchild still sits on the child.
    assert_eq!(
        env.workspace(&c).await.stack_parent_id.as_deref(),
        Some(b.as_str())
    );
}

/// Every `stack.*` error kind, detach and archive re-parenting, and the
/// lifecycle refusals (cycle-free depth limit) of `source: stack`.
#[tokio::test(flavor = "multi_thread")]
async fn stack_errors_detach_and_archive() {
    let g = with_fake_gh().await;
    let env = &g.env;
    let repo = env.repo_id().await;
    let (a, _, a_branch) = create(env, json!({"repoId": repo})).await;
    let (b, _, b_branch) = create(
        env,
        json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": a}}),
    )
    .await;
    let (c, _, _) = create(
        env,
        json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": b}}),
    )
    .await;

    // NOT_FOUND for an unknown workspace.
    for m in ["stack.get", "stack.restack", "stack.submit", "stack.detach"] {
        let e = env.call_err(m, json!({"workspaceId": "nope"})).await;
        assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound), "{m}");
    }
    // notStacked: the root.
    let e = env
        .call_err("stack.detach", json!({"workspaceId": a}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("notStacked"));

    // sessionWorking: an agent mid-turn in the stack.
    let s = env.call("session.create", json!({"workspaceId": c})).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    env.send(&s, "t:steer", None).await;
    env.wait_status(&s, mx_proto::SessionStatus::Working).await;
    let e = env
        .call_err("stack.restack", json!({"workspaceId": a}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("sessionWorking"));
    assert_eq!(e.data.as_ref().unwrap()["workspaceIds"], json!([c]));
    env.call("session.interrupt", json!({"sessionId": s})).await;

    // Detach the middle: it leaves for the trunk; its child moves up to
    // its parent.
    let w = env.call("stack.detach", json!({"workspaceId": b})).await;
    assert!(w.get("stackParentId").is_none() || w["stackParentId"].is_null());
    assert_eq!(w["targetBranch"], "main");
    let wc = env.workspace(&c).await;
    assert_eq!(wc.stack_parent_id.as_deref(), Some(a.as_str()));
    assert_eq!(wc.target_branch, a_branch);
    let _ = b_branch;

    // Archiving a parent re-parents its children to the grandparent (here:
    // off the stack, onto the parent's target).
    env.call("workspace.archive", json!({"id": a})).await;
    env.until("re-parented after archive", || async {
        let w = env.workspace(&c).await;
        (w.stack_parent_id.is_none() && w.target_branch == "main").then_some(())
    })
    .await;

    // Depth: 8 deep is the limit.
    let (mut parent, _, _) = create(env, json!({"repoId": repo})).await;
    for _ in 0..7 {
        let (id, _, _) = create(
            env,
            json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": parent}}),
        )
        .await;
        parent = id;
    }
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": parent}}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("stackDepth"));
}

/// A cycle in stored parents (only a damaged database can have one) is
/// refused by `stack.get` and by `workspace.create {source: stack}`.
#[tokio::test(flavor = "multi_thread")]
async fn stack_cycle_is_refused() {
    let mut env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let (a, _, _) = create(&env, json!({"repoId": repo})).await;
    let (b, _, _) = create(
        &env,
        json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": a}}),
    )
    .await;
    env.kill();
    let db = env.data.join("multiplex.db");
    let conn = rusqlite_open(&db);
    conn(&format!(
        "UPDATE workspaces SET stack_parent_id = '{b}' WHERE id = '{a}'"
    ));
    env.restart().await;
    let e = env.call_err("stack.get", json!({"workspaceId": b})).await;
    assert_eq!(kind(&e).as_deref(), Some("cycle"));
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": b}}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("cycle"));
}

/// Runs SQL on the daemon's database with the sqlite3 CLI (the daemon is
/// stopped).
fn rusqlite_open(db: &Path) -> impl Fn(&str) {
    let db = db.to_path_buf();
    move |sql: &str| {
        let out = std::process::Command::new("sqlite3")
            .arg(&db)
            .arg(sql)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Per-member git in a project workspace of two repos: status, diff,
/// commit, push and createPr per member, member PRs in `members[].pr`, the
/// sibling line in both PR bodies, `NOT_FOUND kind: "member"`, and stacks
/// refused.
#[tokio::test(flavor = "multi_thread")]
async fn project_member_git() {
    let g = with_fake_gh().await;
    let env = &g.env;
    let api = env.repo_id().await;
    let web_path = env.base().join("repos").join("web");
    make_repo(&web_path);
    g.origin_for(&web_path, "web");
    let web = env
        .call("repo.add", json!({"path": web_path.to_string_lossy()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let pid = env
        .call(
            "project.create",
            json!({"name": "Shop", "repoIds": [api, web]}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (wid, _, branch) = create(env, json!({"projectId": pid})).await;
    let ws = env.workspace(&wid).await;
    let members = ws.members.clone().unwrap();
    let (api_path, web_wt) = (
        PathBuf::from(&members[0].path),
        PathBuf::from(&members[1].path),
    );

    // Edits in the web member only.
    std::fs::write(web_wt.join("web.txt"), "web\n").unwrap();
    let st = env
        .call("workspace.gitStatus", json!({"id": wid, "repoId": web}))
        .await;
    assert_eq!(st["branch"], branch.as_str());
    assert_eq!(st["uncommitted"]["untracked"], 1, "{st}");
    let primary = env.call("workspace.gitStatus", json!({"id": wid})).await;
    assert_eq!(primary["uncommitted"]["untracked"], 0, "{primary}");
    let d = env
        .call(
            "workspace.diff",
            json!({"id": wid, "repoId": web, "scope": "uncommitted"}),
        )
        .await;
    assert_eq!(d["files"][0]["path"], "web.txt");

    // Commit and push in the member.
    let c = env
        .call(
            "workspace.commit",
            json!({"id": wid, "repoId": web, "message": "Add web"}),
        )
        .await;
    assert_eq!(c["stats"]["files"], 1);
    assert_eq!(git(&web_wt, &["log", "-1", "--format=%s"]), "Add web");
    assert_eq!(git(&api_path, &["log", "-1", "--format=%s"]), "initial");
    let p = env
        .call("workspace.push", json!({"id": wid, "repoId": web}))
        .await;
    assert_eq!(p["upstream"], format!("origin/{branch}"));
    let origin = g.root.join("web.git");
    assert!(!git(&origin, &["rev-parse", "--verify", &branch]).is_empty());

    // A PR per member: web first, then the primary.
    let r = env
        .call(
            "workspace.createPr",
            json!({"id": wid, "repoId": web, "title": "Web side", "body": "Web body", "draft": false}),
        )
        .await;
    assert_eq!(r["url"], "https://github.com/o/web/pull/1");
    let s = env
        .call("workspace.prStatus", json!({"id": wid, "repoId": web}))
        .await;
    assert_eq!(s["pr"]["number"], 1);
    assert_eq!(s["pr"]["head"], branch.as_str());
    env.until("members[1].pr", || async {
        let w = env.workspace(&wid).await;
        let m = w.members?;
        (m[1].pr.as_ref()?.number == 1 && m[1].pr_url.is_some()).then_some(())
    })
    .await;
    commit_file(&api_path, "api.txt", "api\n", "Add api");
    env.call(
        "workspace.createPr",
        json!({"id": wid, "title": "API side", "body": "API body", "draft": false}),
    )
    .await;
    let api_pr = env.call("workspace.prStatus", json!({"id": wid})).await;
    assert_eq!(api_pr["pr"]["url"], "https://github.com/o/demo/pull/2");
    assert_eq!(env.workspace(&wid).await.pr.unwrap().number, 2);
    // Each body names its sibling.
    env.until("multi-repo lines in both bodies", || async {
        let prs = g.prs();
        let body = |repo: &str| {
            prs.iter()
                .find(|p| p["repo"] == repo)
                .and_then(|p| p["body"].as_str().map(str::to_owned))
                .unwrap_or_default()
        };
        let (a, w) = (body("demo"), body("web"));
        (a.contains("Part of a multi-repo change: [web](https://github.com/o/web/pull/1)")
            && a.starts_with("API body")
            && w.contains("Part of a multi-repo change: [demo](https://github.com/o/demo/pull/2)")
            && w.starts_with("Web body"))
        .then_some(())
    })
    .await;
    // Stats per member; the sidebar sums them.
    env.until("member stats", || async {
        let w = env.workspace(&wid).await;
        let m = w.members?;
        (m[1].stats?.files == 1 && m[0].stats?.files == 1).then_some(())
    })
    .await;

    // Not a member.
    for (m, p) in [
        ("workspace.gitStatus", json!({"id": wid, "repoId": "nope"})),
        ("workspace.prStatus", json!({"id": wid, "repoId": "nope"})),
        (
            "workspace.diff",
            json!({"id": wid, "repoId": "nope", "scope": "branch"}),
        ),
        ("workspace.mergeCheck", json!({"id": wid, "repoId": "nope"})),
    ] {
        let e = env.call_err(m, p).await;
        assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound), "{m}");
        assert_eq!(kind(&e).as_deref(), Some("member"), "{m}");
    }
    // Stacks are single-repository.
    let e = env.call_err("stack.get", json!({"workspaceId": wid})).await;
    assert_eq!(kind(&e).as_deref(), Some("projectWorkspace"));
}

/// A single-repo workspace refuses another repository's id.
#[tokio::test(flavor = "multi_thread")]
async fn single_repo_refuses_other_members() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let (wid, _, _) = create(&env, json!({"repoId": repo})).await;
    let e = env
        .call_err("workspace.gitStatus", json!({"id": wid, "repoId": "other"}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("member"));
    // Its own repo id is the workspace itself.
    env.call("workspace.gitStatus", json!({"id": wid, "repoId": repo}))
        .await;
}

/// L10: the poller copies the merge queue entry into `Workspace.pr`.
#[tokio::test(flavor = "multi_thread")]
async fn merge_queue_reaches_the_summary() {
    let g = with_fake_gh().await;
    let env = &g.env;
    let repo = env.repo_id().await;
    let (wid, path, branch) = create(env, json!({"repoId": repo})).await;
    commit_file(&path, "q.txt", "q\n", "queue me");
    env.call(
        "workspace.createPr",
        json!({"id": wid, "title": "Queue", "body": "", "draft": false}),
    )
    .await;
    g.edit_pr(&branch, |p| {
        p["queue"] = json!({"state": "QUEUED", "position": 2});
    });
    env.until("mergeQueue in Workspace.pr", || async {
        let w = env.workspace(&wid).await;
        let q = w.pr?.merge_queue?;
        (q.position == Some(2)).then_some(())
    })
    .await;
}

/// A project workspace of `demo` (the env's repo, primary) and `web`.
/// Returns `(workspace id, web repo id, demo worktree, web worktree,
/// branch)`.
async fn project_workspace(g: &GhEnv) -> (String, String, PathBuf, PathBuf, String) {
    let env = &g.env;
    let api = env.repo_id().await;
    let web_path = env.base().join("repos").join("web");
    make_repo(&web_path);
    g.origin_for(&web_path, "web");
    let web = env
        .call("repo.add", json!({"path": web_path.to_string_lossy()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let pid = env
        .call(
            "project.create",
            json!({"name": "Shop", "repoIds": [api, web]}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (wid, _, branch) = create(env, json!({"projectId": pid})).await;
    let members = env.workspace(&wid).await.members.unwrap();
    (
        wid,
        web,
        PathBuf::from(&members[0].path),
        PathBuf::from(&members[1].path),
        branch,
    )
}

/// Archive on merge of a project workspace waits for every member PR, also
/// right after a restart when the poller has not read the members yet.
#[tokio::test(flavor = "multi_thread")]
async fn project_archive_waits_for_member_prs_after_restart() {
    let mut g = with_fake_gh().await;
    g.env
        .call("settings.update", json!({"archiveOnMerge": true}))
        .await;
    let (wid, web, api_wt, web_wt, branch) = project_workspace(&g).await;
    let env = &g.env;
    commit_file(&web_wt, "web.txt", "web\n", "Add web");
    commit_file(&api_wt, "api.txt", "api\n", "Add api");
    for repo in [Some(web.as_str()), None] {
        let mut p = json!({"id": wid, "title": "Side", "body": "", "draft": false});
        if let Some(r) = repo {
            p["repoId"] = json!(r);
        }
        env.call("workspace.createPr", p).await;
    }
    env.until("both PRs known", || async {
        let w = env.workspace(&wid).await;
        (w.pr.is_some() && w.members?[1].pr_url.is_some()).then_some(())
    })
    .await;

    // The primary merges while the daemon is down; web stays open.
    g.env.kill();
    g.edit_pr_in("demo", &branch, |p| p["state"] = json!("MERGED"));
    g.env.restart().await;
    let env = &g.env;
    env.until("the primary's merge seen", || async {
        let w = env.workspace(&wid).await;
        (w.pr?.state == mx_proto::PrState::Merged).then_some(())
    })
    .await;
    env.until("web's open PR seen", || async {
        let w = env.workspace(&wid).await;
        (w.members?[1].pr.as_ref()?.state == mx_proto::PrState::Open).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(env.workspace(&wid).await.state, WorkspaceState::Ready);

    // Web merges too: now it is archived.
    g.edit_pr_in("web", &branch, |p| p["state"] = json!("MERGED"));
    env.wait_ws_state(&wid, WorkspaceState::Archived).await;
}

/// `workspace.prUnlink` of a member survives a restart: the poller does not
/// find the unlinked PR by its branch again.
#[tokio::test(flavor = "multi_thread")]
async fn member_unlink_survives_restart() {
    let mut g = with_fake_gh().await;
    let (wid, web, _, web_wt, _) = project_workspace(&g).await;
    let env = &g.env;
    commit_file(&web_wt, "web.txt", "web\n", "Add web");
    env.call(
        "workspace.createPr",
        json!({"id": wid, "repoId": web, "title": "Web", "body": "", "draft": false}),
    )
    .await;
    env.until("members[1].prUrl", || async {
        env.workspace(&wid).await.members?[1]
            .pr_url
            .as_ref()
            .map(|_| ())
    })
    .await;
    env.call("workspace.prUnlink", json!({"id": wid, "repoId": web}))
        .await;
    let m = env.workspace(&wid).await.members.unwrap();
    assert!(m[1].pr_url.is_none() && m[1].pr.is_none());

    g.env.restart().await;
    let env = &g.env;
    // Several poller periods (1 s) and an explicit read.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let s = env
        .call(
            "workspace.prStatus",
            json!({"id": wid, "repoId": web, "refresh": true}),
        )
        .await;
    assert!(s.get("pr").is_none() || s["pr"].is_null(), "{s}");
    let m = env.workspace(&wid).await.members.unwrap();
    assert!(m[1].pr_url.is_none(), "{:?}", m[1]);
    assert!(m[1].pr.is_none(), "{:?}", m[1]);
}

/// Deleting a stacked parent (here a failed one) leaves its child on the
/// repository's default branch, not on the deleted branch.
#[tokio::test(flavor = "multi_thread")]
async fn deleted_parent_moves_children_to_the_trunk() {
    let mut env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let (a, _, a_branch) = create(&env, json!({"repoId": repo})).await;
    let (b, _, _) = create(
        &env,
        json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": a}}),
    )
    .await;
    assert_eq!(env.workspace(&b).await.target_branch, a_branch);
    env.kill();
    let db = env.data.join("multiplex.db");
    let conn = rusqlite_open(&db);
    conn(&format!(
        "UPDATE workspaces SET state = 'failed' WHERE id = '{a}'"
    ));
    env.restart().await;
    env.call("workspace.delete", json!({"id": a})).await;
    env.until("the orphan on the trunk", || async {
        let w = env.workspace(&b).await;
        (w.stack_parent_id.is_none() && w.target_branch == "main").then_some(())
    })
    .await;
}

/// Submit skips an entry without commits (its child still gets a PR and
/// every PR the block), merging a child into its open parent's branch is
/// refused, and a signed-out gh is refused before the job starts.
#[tokio::test(flavor = "multi_thread")]
async fn stack_submit_skips_empty_entries_and_merge_waits_for_parent() {
    let g = with_fake_gh().await;
    let env = &g.env;
    let repo = env.repo_id().await;
    let (a, a_path, a_branch) = create(env, json!({"repoId": repo, "title": "Base"})).await;
    commit_file(&a_path, "base.txt", "base\n", "base");
    let (b, _, b_branch) = create(
        env,
        json!({"repoId": repo, "title": "Empty", "source": {"kind": "stack", "parentWorkspaceId": a}}),
    )
    .await;
    let (c, c_path, c_branch) = create(
        env,
        json!({"repoId": repo, "title": "Top", "source": {"kind": "stack", "parentWorkspaceId": b}}),
    )
    .await;
    commit_file(&c_path, "top.txt", "top\n", "top");

    let j = job(
        env,
        &env.call("stack.submit", json!({"workspaceId": a})).await,
    )
    .await;
    assert_eq!(j["state"], "succeeded", "{j}");
    let prs = j["result"]["prs"].as_array().unwrap();
    assert_eq!(
        prs.iter()
            .map(|p| p["workspaceId"].clone())
            .collect::<Vec<_>>(),
        vec![json!(a), json!(c)]
    );
    assert_eq!(j["result"]["skipped"][0]["workspaceId"], b.as_str(), "{j}");
    assert_eq!(j["result"]["skipped"][0]["kind"], "noCommits", "{j}");
    assert!(g.pr(&b_branch).is_none());
    let pc = g.pr(&c_branch).unwrap();
    assert_eq!(pc["base"], b_branch.as_str());
    assert!(pc["body"].as_str().unwrap().contains("(no PR yet) Empty"));
    assert!(
        g.pr(&a_branch).unwrap()["body"]
            .as_str()
            .unwrap()
            .contains("<!-- multiplex-stack -->")
    );

    // c's PR is based on b's branch while b is open: no merge.
    let e = env.call_err("workspace.mergePr", json!({"id": c})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    assert_eq!(kind(&e).as_deref(), Some("stackParentOpen"));

    // Signed out: refused up front.
    std::fs::write(g.root.join("signed-out"), "").unwrap();
    let e = env
        .call_err("stack.submit", json!({"workspaceId": a}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("auth"), "{e:?}");
}
