//! M4 foundation (m4-plan §5 F3), updated at M4 integration: every M4
//! method is routed and built (none answers `kind: "notImplemented"`), every
//! M4 feature is listed, the `browser` and `team` topics are accepted,
//! `state.get` carries `projects`, M3 workspaces and sessions carry no M4
//! fields, and `source: {kind: "stack"}` is live. Against a real multiplexd
//! on a temp data dir.

mod common;

use common::TestEnv;
use mx_proto::ErrorReason;
use mxd::client::ClientError;
use serde_json::{Value, json};

fn kind(e: &mx_proto::ErrorObject) -> Option<String> {
    e.data
        .as_ref()
        .and_then(|d| d.get("kind"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_m4_method_is_routed_and_built() {
    let env = TestEnv::start().await;
    for m in mx_proto::m4::all_methods() {
        // Empty params: most methods refuse them (-32602, or UNAUTHENTICATED
        // while signed out); a few list methods answer. None may be a stub.
        match env.client.call_value(m, json!({})).await {
            Ok(_) => {}
            Err(ClientError::Rpc(e)) => {
                assert_ne!(e.code, -32601, "{m} is not routed");
                assert_ne!(
                    kind(&e).as_deref(),
                    Some("notImplemented"),
                    "{m} is still a stub: {e:?}"
                );
            }
            Err(e) => panic!("{m}: {e:?}"),
        }
    }
    // Still unknown: a made-up method.
    let e = env.call_err("project.teleport", json!({})).await;
    assert_eq!(e.code, -32601);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_m4_feature_is_listed() {
    let env = TestEnv::start().await;
    for f in mx_proto::features::m4::all() {
        assert!(
            env.hello.features.iter().any(|x| x == f),
            "{f} is not in hello.features: {:?}",
            env.hello.features
        );
    }
    // The M3 features are still there.
    assert!(env.hello.features.iter().any(|x| x == "sections"));
}

#[tokio::test(flavor = "multi_thread")]
async fn browser_and_team_topics_are_accepted() {
    let env = TestEnv::start().await;
    env.call("subscribe", json!({"topics": ["browser", "team"]}))
        .await;
    env.call("unsubscribe", json!({"topics": ["browser", "team"]}))
        .await;
    let e = env
        .call_err("subscribe", json!({"topics": ["teams"]}))
        .await;
    assert_eq!(e.code, -32602, "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn m3_entities_are_unchanged() {
    let env = TestEnv::start().await;
    let raw = env.call("state.get", json!({})).await;
    // `projects` is omitted while empty (M3 snapshots are unchanged).
    assert!(raw.get("projects").is_none(), "{raw}");
    assert!(env.state().await.projects.is_empty());
    // M4 settings keys carry their defaults; `managed` is absent.
    let s = &raw["settings"];
    assert_eq!(s["allowAgentsUsePreviews"], false);
    assert_eq!(s["codexSandbox"], "workspaceWrite");
    assert_eq!(s["presenceSharing"], true);
    assert_eq!(s["teamNotifications"]["pokes"], true);
    assert!(s.get("managed").is_none());

    // A new workspace and its chat: no M4 fields on the wire.
    let repo = env.repo_id().await;
    let (ws, _sid) = env.ready_session().await;
    let id = ws.id.clone();
    let raw = env.call("state.get", json!({})).await;
    let w = raw["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == id.as_str())
        .unwrap();
    for k in ["projectId", "members", "stackParentId"] {
        assert!(w.get(k).is_none(), "{k} on an M3 workspace");
    }
    assert_eq!(w["intro"]["fetch"], "skipped");
    assert!(w["intro"].get("members").is_none());
    let sessions = raw["sessions"].as_array().unwrap();
    assert!(!sessions.is_empty());
    for s in sessions {
        assert_eq!(s["agent"], "claude");
        assert!(s.get("compacting").is_none());
    }

    // The M4 git `repoId` is accepted by the M2 method (ignored until git
    // builds members): the primary repo answers as before.
    let st = env
        .call("workspace.gitStatus", json!({"id": id, "repoId": repo}))
        .await;
    assert!(st.get("branch").is_some(), "{st}");

    // M4 settings keys are writable and round-trip.
    let s = env
        .call(
            "settings.update",
            json!({"codexSandbox": "readOnly", "presenceSharing": false,
                   "teamNotifications": {"pokes": false, "mentions": true,
                                         "watched": true, "comments": true}}),
        )
        .await;
    assert_eq!(s["codexSandbox"], "readOnly");
    assert_eq!(s["presenceSharing"], false);
    assert_eq!(s["teamNotifications"]["pokes"], false);
    // `managed` is read-only: an attempt to write it is ignored.
    let s = env
        .call(
            "settings.update",
            json!({"managed": {"orgId": "o", "orgName": "O", "keys": ["x"]}}),
        )
        .await;
    assert!(s.get("managed").is_none(), "{s}");
}

#[tokio::test(flavor = "multi_thread")]
async fn stack_source_with_an_unknown_parent_is_not_found() {
    let env = TestEnv::start().await;
    let repo = env.repo_id().await;
    let e = env
        .call_err(
            "workspace.create",
            json!({"repoId": repo, "source": {"kind": "stack", "parentWorkspaceId": "w"}}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound), "{e:?}");
    assert_ne!(kind(&e).as_deref(), Some("notImplemented"));
}
