//! M4 lifecycle (protocols §6.4.1): fork-to-workspace restores the turn's
//! files (L1), the intro's pending fetch (L9), the `stack` source, and
//! multi-repo projects (project.*, project workspaces created, set up,
//! archived, restored and deleted across every member). A real multiplexd
//! on a temp data dir, temp git repos and the scripted sidecar.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{TestEnv, git, make_repo};
use mx_proto::{ChatItem, SessionStatus, WorkspaceState};
use serde_json::{Value, json};

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(|k| k.as_str())
        .map(str::to_owned)
}

async fn create(env: &TestEnv, p: Value) -> String {
    env.call("workspace.create", p).await["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A bare origin for `repo` with `main` pushed and fetched.
fn add_origin(base: &Path, repo: &Path, name: &str) -> PathBuf {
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
    origin
}

fn last_turn_id(items: &[ChatItem]) -> String {
    items
        .iter()
        .rev()
        .find_map(|i| match i {
            ChatItem::Turn { id, .. } => Some(id.clone()),
            _ => None,
        })
        .expect("a turn")
}

// ---- L1: fork-to-workspace ------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn fork_to_workspace_restores_the_turns_files() {
    let env = TestEnv::start().await;
    let (ws, sid) = env.ready_session().await;
    let src = PathBuf::from(&ws.path);
    // A turn that edits files while it runs (the fake agent's tools don't
    // touch the disk): a staged edit, an unstaged one and a new file.
    env.send(&sid, "t:slow edit", None).await;
    env.wait_status(&sid, SessionStatus::Working).await;
    std::fs::write(src.join("README.md"), "# demo\n\nstaged by the turn\n").unwrap();
    git(&src, &["add", "README.md"]);
    std::fs::write(src.join("README.md"), "# demo\n\nedited by the turn\n").unwrap();
    std::fs::write(src.join("notes.txt"), "new in the turn\n").unwrap();
    let turns = env.wait_turns(&sid, 1).await;
    let turn = last_turn_id(&turns);
    env.wait_status(&sid, SessionStatus::Idle).await;

    // Through chat's session.fork (lifecycle's `checkpoint` source).
    let r = env
        .call(
            "session.fork",
            json!({"sessionId": sid, "turnId": turn, "target": "workspace"}),
        )
        .await;
    let fid = r["workspace"]["id"]
        .as_str()
        .or_else(|| r["id"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| panic!("a workspace in {r}"));
    let forked = env.wait_ws_state(&fid, WorkspaceState::Ready).await;
    assert!(forked.failure.is_none(), "{:?}", forked.failure);
    assert!(forked.branch.ends_with("-fork"), "{}", forked.branch);
    let fp = PathBuf::from(&forked.path);
    assert_eq!(
        git(&fp, &["symbolic-ref", "--short", "HEAD"]),
        forked.branch,
        "the fork stays on its own branch"
    );
    assert_eq!(
        std::fs::read_to_string(fp.join("README.md")).unwrap(),
        "# demo\n\nedited by the turn\n"
    );
    assert_eq!(
        std::fs::read_to_string(fp.join("notes.txt")).unwrap(),
        "new in the turn\n"
    );
    assert_eq!(
        git(&fp, &["show", ":README.md"]),
        "# demo\n\nstaged by the turn"
    );
    // The source keeps its branch checked out.
    assert_eq!(git(&src, &["symbolic-ref", "--short", "HEAD"]), ws.branch);

    // And through workspace.create {source: checkpoint} directly.
    let wid = create(
        &env,
        json!({"repoId": ws.repo_id, "source": {"kind": "checkpoint", "workspaceId": ws.id,
            "sessionId": sid, "turnId": turn}}),
    )
    .await;
    let w2 = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert!(w2.failure.is_none(), "{:?}", w2.failure);
    assert_eq!(
        std::fs::read_to_string(Path::new(&w2.path).join("notes.txt")).unwrap(),
        "new in the turn\n"
    );
}

// ---- L9: pending fetch ----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn intro_fetch_is_pending_until_the_fetch_ends() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    add_origin(&env.base(), &env.repo, "demo");
    let ws = env.call("workspace.create", json!({"repoId": repo})).await;
    assert_eq!(ws["intro"]["fetch"], "pending", "{ws}");
    let wid = ws["id"].as_str().unwrap();
    let ready = env.wait_ws_state(wid, WorkspaceState::Ready).await;
    let intro = serde_json::to_value(ready.intro.unwrap()).unwrap();
    assert_eq!(intro["fetch"], "ok");
    // V9: the base is shown remote-qualified.
    assert_eq!(intro["branchedFrom"], "origin/main");
    // Without a fetch: skipped from the start.
    let ws = env
        .call("workspace.create", json!({"repoId": repo, "fetch": false}))
        .await;
    assert_eq!(ws["intro"]["fetch"], "skipped");
}

// ---- stack source -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn stack_source_branches_from_the_parent_tip() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    assert!(env.hello.features.iter().any(|f| f == "stackSource"));
    let parent = create(&env, json!({"repoId": repo, "title": "Parent work"})).await;
    let parent = env.wait_ws_state(&parent, WorkspaceState::Ready).await;
    let pp = PathBuf::from(&parent.path);
    std::fs::write(pp.join("parent.txt"), "parent\n").unwrap();
    git(&pp, &["add", "parent.txt"]);
    git(&pp, &["commit", "-q", "-m", "parent commit"]);
    let tip = git(&pp, &["rev-parse", "HEAD"]);

    let child = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "title": "Child", "source": {"kind": "stack", "parentWorkspaceId": parent.id}}),
        )
        .await;
    assert_eq!(child["stackParentId"], parent.id.as_str());
    assert_eq!(child["targetBranch"], parent.branch.as_str());
    assert_eq!(child["intro"]["branchedFrom"], parent.branch.as_str());
    assert_eq!(child["intro"]["fetch"], "skipped", "no fetch for a stack");
    assert_eq!(child["source"]["kind"], "stack");
    let cid = child["id"].as_str().unwrap();
    let c = env.wait_ws_state(cid, WorkspaceState::Ready).await;
    assert_eq!(git(Path::new(&c.path), &["rev-parse", "HEAD"]), tip);
    assert!(Path::new(&c.path).join("parent.txt").is_file());

    // Errors.
    let other = env.base().join("repos").join("other");
    make_repo(&other);
    let other_id = env
        .call("repo.add", json!({"path": other.to_string_lossy()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": other_id, "source": {"kind": "stack", "parentWorkspaceId": parent.id}}),
        )
        .await;
    assert_eq!(e.code, -32602);
    assert_eq!(kind(&e).as_deref(), Some("otherRepo"));
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": "nope"}}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
    // A chain of 8 is full.
    let mut top = cid.to_owned();
    for _ in 0..6 {
        top = create(
            &env,
            json!({"repoId": repo, "fetch": false, "source": {"kind": "stack", "parentWorkspaceId": top}}),
        )
        .await;
    }
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": top}}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("stackDepth"), "{e:?}");
    // An archived parent.
    env.call("workspace.archive", json!({"id": parent.id}))
        .await;
    env.wait_ws_state(&parent.id, WorkspaceState::Archived)
        .await;
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": parent.id}}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("parentArchived"));
}

// ---- multi-repo projects --------------------------------------------------------------

struct Two {
    api: String,
    web: String,
    web_path: PathBuf,
}

/// A second repo `web` (the test repo is `demo`, shown as `api` here by
/// its display name).
async fn two_repos(env: &TestEnv) -> Two {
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
    Two { api, web, web_path }
}

#[tokio::test(flavor = "multi_thread")]
async fn project_methods_and_errors() {
    let env = TestEnv::start().await;
    assert!(env.hello.features.iter().any(|f| f == "projects"));
    let t = two_repos(&env).await;
    let e = env
        .call_err(
            "project.create",
            json!({"name": "Shop", "repoIds": [t.api]}),
        )
        .await;
    assert_eq!(e.code, -32602);
    assert_eq!(kind(&e).as_deref(), Some("tooFewRepos"));
    let e = env
        .call_err(
            "project.create",
            json!({"name": "Shop", "repoIds": [t.api, "missing"]}),
        )
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
    let p = env
        .call(
            "project.create",
            json!({"name": "Shop", "repoIds": [t.api, t.web]}),
        )
        .await;
    let pid = p["id"].as_str().unwrap().to_owned();
    assert_eq!(p["repoIds"], json!([t.api, t.web]));
    let e = env
        .call_err(
            "project.create",
            json!({"name": "shop", "repoIds": [t.web, t.api]}),
        )
        .await;
    assert_eq!(kind(&e).as_deref(), Some("duplicateName"));
    // In state.
    let st = env.call("state.get", json!({})).await;
    assert_eq!(st["projects"][0]["name"], "Shop");
    // Update: rename and reorder.
    let p = env
        .call(
            "project.update",
            json!({"id": pid, "name": "Storefront", "repoIds": [t.web, t.api]}),
        )
        .await;
    assert_eq!(p["name"], "Storefront");
    assert_eq!(p["repoIds"][0], t.web.as_str());
    env.call(
        "project.update",
        json!({"id": pid, "repoIds": [t.api, t.web]}),
    )
    .await;
    // Effective settings.
    env.call(
        "repo.update",
        json!({"id": t.api, "settings": {"setupScript": "make deps", "prompts": {"general": "Use Go."}}}),
    )
    .await;
    env.call(
        "env.set",
        json!({"scope": "repo", "repoId": t.api, "vars": [{"key": "SHARED", "value": "api"}]}),
    )
    .await;
    env.call(
        "env.set",
        json!({"scope": "repo", "repoId": t.web, "vars": [{"key": "SHARED", "value": "web"}, {"key": "WEB_ONLY", "value": "w"}]}),
    )
    .await;
    let eff = env
        .call("project.effectiveSettings", json!({"id": pid}))
        .await;
    // Member folders are named after the repository folders.
    assert_eq!(eff["setupScripts"][0]["dir"], "demo");
    assert_eq!(eff["prompts"]["general"], "In the demo repository: Use Go.");
    assert!(
        eff["conflicts"][0]
            .as_str()
            .unwrap()
            .starts_with("SHARED is set by demo and web"),
        "{eff}"
    );
    // A project workspace only starts from `new`.
    let e = env
        .call_err(
            "workspace.create",
            json!({"projectId": pid, "source": {"kind": "branch", "branch": "main"}}),
        )
        .await;
    assert_eq!(e.code, -32602);
    assert_eq!(kind(&e).as_deref(), Some("projectSource"));
    // Delete.
    env.call("project.delete", json!({"id": pid})).await;
    let st = env.call("state.get", json!({})).await;
    assert!(
        st.get("projects")
            .and_then(Value::as_array)
            .is_none_or(|a| a.is_empty()),
        "{st}"
    );
    let e = env.call_err("project.delete", json!({"id": pid})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn project_workspace_lifecycle() {
    let env = TestEnv::start().await;
    let t = two_repos(&env).await;
    add_origin(&env.base(), &env.repo, "api");
    add_origin(&env.base(), &t.web_path, "web");
    env.call(
        "repo.update",
        json!({"id": t.api, "settings": {"setupScript": "echo api-setup $MULTIPLEX_MEMBER_DIRS; pwd", "archiveScript": "echo api-archive"}}),
    )
    .await;
    env.call(
        "repo.update",
        json!({"id": t.web, "settings": {"setupScript": "echo web-setup; exit 2"}}),
    )
    .await;
    env.call(
        "env.set",
        json!({"scope": "repo", "repoId": t.api, "vars": [{"key": "API_KEY", "value": "a"}, {"key": "SHARED", "value": "api"}]}),
    )
    .await;
    env.call(
        "env.set",
        json!({"scope": "repo", "repoId": t.web, "vars": [{"key": "WEB_KEY", "value": "w"}, {"key": "SHARED", "value": "web"}]}),
    )
    .await;
    let pid = env
        .call(
            "project.create",
            json!({"name": "Shop", "repoIds": [t.api, t.web]}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let ws = env
        .call(
            "workspace.create",
            json!({"projectId": pid, "task": "t:plain go"}),
        )
        .await;
    assert_eq!(ws["projectId"], pid.as_str());
    assert_eq!(ws["repoId"], t.api.as_str());
    assert_eq!(ws["intro"]["fetch"], "pending");
    assert_eq!(ws["members"].as_array().unwrap().len(), 2);
    assert_eq!(ws["members"][0]["state"], "creating");
    let wid = ws["id"].as_str().unwrap().to_owned();
    let ready = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert!(ready.failure.is_none(), "{:?}", ready.failure);
    let folder = PathBuf::from(&ready.path);
    assert_eq!(
        folder.parent().unwrap().file_name().unwrap(),
        "shop",
        "<root>/<project-slug>/<city>"
    );
    assert!(folder.join(".multiplex/todos.md").is_file());
    let members = ready.members.clone().unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].dir, "demo");
    assert_eq!(members[1].dir, "web");
    for m in &members {
        assert_eq!(m.state, mx_proto::m4::MemberState::Ready);
        assert_eq!(m.branch, ready.branch, "one branch name");
        assert_eq!(PathBuf::from(&m.path), folder.join(&m.dir));
        assert_eq!(
            git(Path::new(&m.path), &["symbolic-ref", "--short", "HEAD"]),
            ready.branch
        );
    }
    let intro = serde_json::to_value(ready.intro.clone().unwrap()).unwrap();
    assert_eq!(intro["fetch"], "ok");
    assert_eq!(intro["members"][0]["branchedFrom"], "origin/main");
    assert_eq!(intro["members"][1]["dir"], "web");

    // Setup: one run, a header per member, continues after web's failure.
    let ws = env
        .until("setup ends", || async {
            let w = env.workspace(&wid).await;
            w.setup
                .as_ref()
                .is_some_and(|s| serde_json::to_value(s.state).unwrap() != json!("running"))
                .then_some(w)
        })
        .await;
    assert_eq!(
        serde_json::to_value(ws.setup.unwrap().state).unwrap(),
        json!("failed")
    );
    let log = env.call("workspace.setupLog", json!({"id": wid})).await;
    let text = log["text"].as_str().unwrap();
    assert!(text.contains("==> demo: setup script"), "{text}");
    assert!(text.contains("api-setup demo,web"), "{text}");
    assert!(
        text.contains(&format!("{}/demo", folder.display())),
        "{text}"
    );
    assert!(text.contains("==> web: setup script"), "{text}");
    assert!(text.contains("web-setup"), "{text}");
    assert!(text.contains("==> web: failed with exit code 2"), "{text}");

    // Env: both repos' vars, the primary first.
    let r = env.call("env.resolve", json!({"workspaceId": wid})).await;
    let var = |k: &str| {
        r["vars"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == k)
            .and_then(|v| v["value"].as_str())
            .map(str::to_owned)
    };
    assert_eq!(var("API_KEY").as_deref(), Some("a"));
    assert_eq!(var("WEB_KEY").as_deref(), Some("w"));
    assert_eq!(var("SHARED").as_deref(), Some("api"));
    assert_eq!(var("MULTIPLEX_PROJECT_ID").as_deref(), Some(pid.as_str()));
    assert_eq!(var("MULTIPLEX_MEMBER_DIRS").as_deref(), Some("demo,web"));

    // The task ran in the folder.
    let sid = env
        .until("the task's session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    env.wait_turns(&sid, 1).await;

    // project.delete is refused while the workspace is live.
    let e = env.call_err("project.delete", json!({"id": pid})).await;
    assert_eq!(kind(&e).as_deref(), Some("hasWorkspaces"));

    // Archive: every member.
    let api_wt = PathBuf::from(&members[0].path);
    let web_wt = PathBuf::from(&members[1].path);
    std::fs::write(web_wt.join("wip.txt"), "uncommitted\n").unwrap();
    std::fs::write(folder.join(".multiplex/plans/plan.md"), "# plan\n").unwrap();
    env.call("workspace.archive", json!({"id": wid})).await;
    env.wait_ws_state(&wid, WorkspaceState::Archived).await;
    assert!(!api_wt.exists() && !web_wt.exists());
    assert!(!folder.exists(), "the empty folder goes too");
    let log = env
        .call("workspace.setupLog", json!({"id": wid, "which": "archive"}))
        .await;
    assert!(
        log["text"]
            .as_str()
            .unwrap_or_default()
            .contains("api-archive")
            || env.data.join(format!("archived/{wid}/scratch")).is_dir(),
        "{log}"
    );
    // Restore: original branches only.
    let e = env
        .call_err("workspace.restore", json!({"id": wid, "newBranch": true}))
        .await;
    assert_eq!(kind(&e).as_deref(), Some("projectRestore"));
    env.call("workspace.restore", json!({"id": wid})).await;
    let back = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert!(back.failure.is_none(), "{:?}", back.failure);
    assert_eq!(
        std::fs::read_to_string(web_wt.join("wip.txt")).unwrap(),
        "uncommitted\n"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join(".multiplex/plans/plan.md")).unwrap(),
        "# plan\n"
    );
    assert!(
        back.members
            .unwrap()
            .iter()
            .all(|m| m.state == mx_proto::m4::MemberState::Ready)
    );

    // Archive again, then delete for good.
    env.call("workspace.archive", json!({"id": wid})).await;
    env.wait_ws_state(&wid, WorkspaceState::Archived).await;
    env.call("workspace.delete", json!({"id": wid})).await;
    let st = env.state().await;
    assert!(st.workspaces.iter().all(|w| w.id != wid));
    assert!(!folder.exists());
    assert_eq!(
        git(&env.repo, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
    assert_eq!(
        git(&t.web_path, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
    // Now the project can go.
    env.call("project.delete", json!({"id": pid})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_member_fails_the_workspace_and_cleans_up() {
    let env = TestEnv::start().await;
    let t = two_repos(&env).await;
    let pid = env
        .call(
            "project.create",
            json!({"name": "Broken", "repoIds": [t.api, t.web]}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // `git worktree add` can't write its admin files in web.
    let admin = t.web_path.join(".git/worktrees");
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::set_permissions(&admin, std::fs::Permissions::from_mode(0o555)).unwrap();

    let wid = create(&env, json!({"projectId": pid, "fetch": false})).await;
    let failed = env.wait_ws_state(&wid, WorkspaceState::Failed).await;
    let f = failed.failure.clone().unwrap();
    assert_eq!(f.phase, "worktree");
    assert!(f.message.starts_with("web: "), "{}", f.message);
    let members = failed.members.clone().unwrap();
    assert_eq!(members[1].state, mx_proto::m4::MemberState::Failed);
    assert!(members[1].error.is_some());
    assert_eq!(members[0].state, mx_proto::m4::MemberState::Creating);
    // api's worktree and its new branch are gone again.
    assert!(!Path::new(&members[0].path).exists());
    assert!(
        git(&env.repo, &["branch", "--list", &failed.branch]).is_empty(),
        "the new branch was removed"
    );

    // Fixed: a retry creates both.
    if admin.exists() {
        std::fs::set_permissions(&admin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    env.call("workspace.retry", json!({"id": wid})).await;
    let ready = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    assert!(
        ready
            .members
            .unwrap()
            .iter()
            .all(|m| m.state == mx_proto::m4::MemberState::Ready && Path::new(&m.path).is_dir())
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
}

// ---- review fixes ---------------------------------------------------------------------

/// L9: a create that fails after its fetch (here: the remote branch is
/// gone) records the fetch outcome; the intro never stays `pending`.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_create_never_leaves_the_fetch_pending() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    add_origin(&env.base(), &env.repo, "demo");
    let ws = env
        .call(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "remoteBranch", "branch": "origin/gone"}}),
        )
        .await;
    let wid = ws["id"].as_str().unwrap();
    let failed = env.wait_ws_state(wid, WorkspaceState::Failed).await;
    let intro = serde_json::to_value(failed.intro.unwrap()).unwrap();
    assert_ne!(intro["fetch"], "pending", "{intro}");
    assert_eq!(intro["fetch"], "ok");
}

/// A stacked child's target follows its parent's branch rename.
#[tokio::test(flavor = "multi_thread")]
async fn stacked_children_follow_a_parent_rename() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let parent = create(&env, json!({"repoId": repo, "fetch": false})).await;
    let parent = env.wait_ws_state(&parent, WorkspaceState::Ready).await;
    let child = create(
        &env,
        json!({"repoId": repo, "fetch": false, "source": {"kind": "stack", "parentWorkspaceId": parent.id}}),
    )
    .await;
    let child = env.wait_ws_state(&child, WorkspaceState::Ready).await;
    assert_eq!(child.target_branch, parent.branch);
    env.call(
        "workspace.renameBranch",
        json!({"id": parent.id, "branch": "renamed-parent"}),
    )
    .await;
    let renamed = env.workspace(&parent.id).await;
    assert_eq!(renamed.branch, "renamed-parent");
    let child = env.workspace(&child.id).await;
    assert_eq!(child.target_branch, "renamed-parent");
}

/// `repo.remove` of a project member: refused while a project lists it
/// (`inProject`) or a live project workspace has a worktree in it; with
/// `archiveWorkspaces` that workspace is archived and then deleted across
/// every member. Forking a project workspace is refused (`projectSource`).
#[tokio::test(flavor = "multi_thread")]
async fn removing_a_member_repo_respects_projects() {
    let env = TestEnv::start().await;
    let t = two_repos(&env).await;
    let third_path = env.base().join("repos").join("docs");
    make_repo(&third_path);
    let third = env
        .call("repo.add", json!({"path": third_path.to_string_lossy()}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let pid = env
        .call(
            "project.create",
            json!({"name": "Store", "repoIds": [t.api, t.web]}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let wid = create(&env, json!({"projectId": pid, "fetch": false})).await;
    let ready = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let web_wt = PathBuf::from(&ready.members.as_ref().unwrap()[1].path);

    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": t.api, "source": {"kind": "checkpoint", "workspaceId": wid, "sessionId": "s", "turnId": "t"}}),
        )
        .await;
    assert_eq!(e.code, -32602);
    assert_eq!(kind(&e).as_deref(), Some("projectSource"));

    let e = env.call_err("repo.remove", json!({"id": t.web})).await;
    assert_eq!(kind(&e).as_deref(), Some("inProject"), "{e:?}");
    let st = env.state().await;
    assert!(st.repos.iter().any(|r| r.id == t.web));

    // The project moves on to docs; the live workspace still uses web.
    env.call(
        "project.update",
        json!({"id": pid, "repoIds": [t.api, third]}),
    )
    .await;
    let e = env.call_err("repo.remove", json!({"id": t.web})).await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::InvalidState));
    assert!(web_wt.is_dir());

    env.call(
        "repo.remove",
        json!({"id": t.web, "archiveWorkspaces": true}),
    )
    .await;
    let st = env.state().await;
    assert!(st.repos.iter().all(|r| r.id != t.web));
    assert!(
        st.workspaces.iter().all(|w| w.id != wid),
        "the archived project workspace was deleted with every member"
    );
    assert!(!web_wt.exists());
    assert_eq!(
        git(&env.repo, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
    assert!(
        git(&env.repo, &["for-each-ref", "refs/multiplex/"])
            .lines()
            .all(|l| !l.contains(&wid)),
        "api's archive refs are gone"
    );
}

// ---- delete ends a team share ---------------------------------------------------------

/// A fake Worker for the share calls: sign-in, the user's orgs, and the
/// shared-workspace endpoints; it records every request.
mod share_cloud {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    pub type Requests = Arc<Mutex<Vec<(String, String)>>>;

    pub async fn start() -> (String, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests: Requests = Arc::default();
        let r = requests.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                tokio::spawn(serve(sock, r.clone()));
            }
        });
        (url, requests)
    }

    async fn serve(mut sock: TcpStream, requests: Requests) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 16384];
        let (head, body) = loop {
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
                break (head, buf[i + 4..].to_vec());
            }
        };
        let mut first = head.lines().next().unwrap_or("").split_whitespace();
        let method = first.next().unwrap_or("").to_owned();
        let path = first.next().unwrap_or("").to_owned();
        requests
            .lock()
            .unwrap()
            .push((method.clone(), path.clone()));
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let route = path.split('?').next().unwrap_or("").to_owned();
        let segs: Vec<&str> = route.split('/').collect();
        let (status, resp) = match (method.as_str(), segs.as_slice()) {
            ("POST", ["", "v1", "auth", "token" | "refresh"]) => (
                200,
                json!({
                    "accessToken": "access-1", "refreshToken": "mxr_refresh_token_1", "expiresIn": 900,
                    "tokenType": "Bearer", "deviceId": "device-session-1",
                    "user": {"id": "user-1", "login": "octo", "name": "Octo Cat", "avatarUrl": null}
                }),
            ),
            ("GET", ["", "v1", "me"]) => (
                200,
                json!({"user": {"id": "user-1", "login": "octo"},
                       "orgs": [{"id": "user-1", "name": "octo", "kind": "personal", "plan": "free", "role": "owner"},
                                {"id": "org-1", "name": "Acme", "kind": "team", "plan": "team", "role": "owner"}],
                       "devices": []}),
            ),
            ("POST", ["", "v1", "sync", "push"]) => (200, json!({"accepted": 0, "revision": 1})),
            ("GET", ["", "v1", "sync", "pull"]) => {
                (200, json!({"changes": [], "revision": 1, "hasMore": false}))
            }
            ("POST" | "GET", ["", "v1", "orgs", "org-1", "presence"]) => {
                (200, json!({"members": []}))
            }
            ("POST", ["", "v1", "orgs", "org-1", "shared-workspaces"]) => {
                let ws = body["workspaceId"].as_str().unwrap_or("");
                (
                    201,
                    json!({
                        "id": format!("share-{ws}"), "orgId": "org-1", "ownerId": "user-1", "ownerLogin": "octo",
                        "workspaceId": ws, "deviceId": "device-session-1", "title": body["title"],
                        "branch": body["data"]["branch"], "status": body["data"]["status"],
                        "access": body["access"], "watching": false, "watchers": 0, "mine": true,
                        "createdAt": 1, "updatedAt": 1
                    }),
                )
            }
            ("GET", ["", "v1", "orgs", "org-1", "shared-workspaces"]) => {
                (200, json!({"workspaces": []}))
            }
            ("DELETE" | "PATCH", ["", "v1", "shared-workspaces", _]) => (200, json!({})),
            ("PUT", ["", "v1", "shared-workspaces", _, "snapshot"]) => {
                (200, json!({"snapshotAt": 1}))
            }
            _ => (
                404,
                json!({"error": {"code": "NOT_FOUND", "message": "not found"}}),
            ),
        };
        let resp = resp.to_string();
        let reply = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}",
            resp.len()
        );
        let _ = sock.write_all(reply.as_bytes()).await;
        let _ = sock.shutdown().await;
    }
}

/// `workspace.delete` of a shared workspace that failed (here: its archive
/// couldn't save the checkpoint, so the share outlived the archive) ends
/// the share in the cloud. `team_shares` cascades on the workspace row, so
/// the team hook has to run before the row goes.
#[tokio::test(flavor = "multi_thread")]
async fn delete_of_a_failed_shared_workspace_revokes_the_share() {
    let (url, requests) = share_cloud::start().await;
    let env =
        TestEnv::start_with(common::SCRIPT, vec![("MULTIPLEX_API_URL".to_owned(), url)]).await;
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
    env.call("settings.update", json!({"activeOrgId": "org-1"}))
        .await;
    let (ws, _sid) = env.ready_session().await;
    let share = env
        .call("team.share", json!({"workspaceId": ws.id, "access": "org"}))
        .await;
    let share_id = share["id"].as_str().unwrap().to_owned();
    let revoked = |requests: &share_cloud::Requests| {
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p)| m == "DELETE" && *p == format!("/v1/shared-workspaces/{share_id}"))
    };

    // Break the worktree's link to the repository: the archive fails before
    // it ends the share.
    let dot_git = Path::new(&ws.path).join(".git");
    let link = std::fs::read_to_string(&dot_git).unwrap();
    std::fs::write(&dot_git, "gitdir: /nonexistent/multiplex-test\n").unwrap();
    env.call("workspace.archive", json!({"id": ws.id})).await;
    env.wait_ws_state(&ws.id, WorkspaceState::Failed).await;
    assert!(!revoked(&requests), "a failed archive keeps the share");
    // Mend the link so the delete can remove the worktree safely.
    std::fs::write(&dot_git, link).unwrap();

    env.call("workspace.delete", json!({"id": ws.id})).await;
    env.until("the share deleted in the cloud", || async {
        revoked(&requests).then_some(())
    })
    .await;
    let e = env
        .call_err("team.unshare", json!({"workspaceId": ws.id}))
        .await;
    assert_eq!(e.reason(), Some(mx_proto::ErrorReason::NotFound));
}
