//! M3 shell (protocols §5.4.5): sidebar sections, organize (status,
//! section, manual order), bulk organize and diagnostics, against a real
//! multiplexd on a temp data dir.

mod common;

use common::TestEnv;
use mx_proto::{ErrorReason, WorkspaceState};
use serde_json::{Value, json};

async fn new_workspace(env: &TestEnv) -> String {
    let repo = env.repo_id().await;
    let ws = env.call("workspace.create", json!({"repoId": repo})).await;
    let id = ws["id"].as_str().unwrap().to_owned();
    env.wait_ws_state(&id, WorkspaceState::Ready).await;
    id
}

fn names(sections: &[mx_proto::m3::Section]) -> Vec<String> {
    sections.iter().map(|s| s.name.clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn features_are_listed() {
    let env = TestEnv::start().await;
    for f in ["sections", "organize", "diagnostics"] {
        assert!(
            env.hello.features.iter().any(|x| x == f),
            "{f} missing from {:?}",
            env.hello.features
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sections_crud_and_reorder() {
    let env = TestEnv::start().await;
    let a = env
        .call("section.create", json!({"name": "  Today  "}))
        .await;
    assert_eq!(a["name"], "Today");
    assert_eq!(a["sortOrder"], 0);
    let b = env.call("section.create", json!({"name": "Later"})).await;
    assert_eq!(b["sortOrder"], 1);
    let c = env.call("section.create", json!({"name": "Ideas"})).await;
    let (a_id, b_id, c_id) = (
        a["id"].as_str().unwrap().to_owned(),
        b["id"].as_str().unwrap().to_owned(),
        c["id"].as_str().unwrap().to_owned(),
    );

    // Names: 1–60 characters after trimming.
    for bad in ["", "   ", &"x".repeat(61)] {
        let e = env.call_err("section.create", json!({"name": bad})).await;
        assert_eq!(e.code, -32602, "{bad:?}");
    }
    let ok = env
        .call("section.create", json!({"name": "é".repeat(60)}))
        .await;
    env.call("section.delete", json!({"id": ok["id"]})).await;

    // Rename; no fields leaves it as is; unknown id is NOT_FOUND.
    let r = env
        .call("section.update", json!({"id": b_id, "name": "Next week"}))
        .await;
    assert_eq!(r["name"], "Next week");
    let same = env.call("section.update", json!({"id": b_id})).await;
    assert_eq!(same["name"], "Next week");
    let e = env
        .call_err("section.update", json!({"id": "nope", "name": "x"}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let e = env
        .call_err("section.update", json!({"id": b_id, "name": ""}))
        .await;
    assert_eq!(e.code, -32602);

    // Reorder: listed first, the rest keep their order after them.
    env.call("section.reorder", json!({"ids": [c_id]})).await;
    let st = env.state().await;
    assert_eq!(names(&st.sections), ["Ideas", "Today", "Next week"]);
    env.call("section.reorder", json!({"ids": [b_id, a_id, c_id]}))
        .await;
    let st = env.state().await;
    assert_eq!(names(&st.sections), ["Next week", "Today", "Ideas"]);
    let e = env
        .call_err("section.reorder", json!({"ids": [a_id, "nope"]}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));

    // Delete; deleting again is NOT_FOUND.
    env.call("section.delete", json!({"id": c_id})).await;
    let st = env.state().await;
    assert_eq!(names(&st.sections), ["Next week", "Today"]);
    let e = env.call_err("section.delete", json!({"id": c_id})).await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
}

#[tokio::test(flavor = "multi_thread")]
async fn organize_sets_and_clears_status_section_and_order() {
    let env = TestEnv::start().await;
    let ws = new_workspace(&env).await;
    let s = env.call("section.create", json!({"name": "Today"})).await;
    let sid = s["id"].as_str().unwrap().to_owned();

    let w = env
        .call(
            "workspace.organize",
            json!({"id": ws, "status": "inReview", "sectionId": sid, "sortOrder": 3}),
        )
        .await;
    assert_eq!(w["status"], "inReview");
    assert_eq!(w["sectionId"], sid.as_str());
    assert_eq!(w["sortOrder"], 3);

    // Absent fields stay; null clears.
    let w = env
        .call("workspace.organize", json!({"id": ws, "status": "done"}))
        .await;
    assert_eq!(w["status"], "done");
    assert_eq!(w["sectionId"], sid.as_str());
    let w = env
        .call(
            "workspace.organize",
            json!({"id": ws, "status": null, "sortOrder": null}),
        )
        .await;
    assert!(w.get("status").is_none_or(Value::is_null), "{w}");
    assert!(w.get("sortOrder").is_none_or(Value::is_null), "{w}");
    assert_eq!(w["sectionId"], sid.as_str());

    // The state snapshot agrees.
    let st = env.workspace(&ws).await;
    assert_eq!(st.section_id.as_deref(), Some(sid.as_str()));

    // Errors: unknown section, unknown workspace, bad status.
    let e = env
        .call_err(
            "workspace.organize",
            json!({"id": ws, "sectionId": "missing"}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let e = env
        .call_err(
            "workspace.organize",
            json!({"id": "missing", "status": "done"}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    let e = env
        .call_err("workspace.organize", json!({"id": ws, "status": "someday"}))
        .await;
    assert_eq!(e.code, -32602);

    // Deleting the section clears it from the workspace.
    env.call("section.delete", json!({"id": sid})).await;
    let st = env.workspace(&ws).await;
    assert_eq!(st.section_id, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn organize_many_is_all_or_nothing() {
    let env = TestEnv::start().await;
    let a = new_workspace(&env).await;
    let b = new_workspace(&env).await;
    let s = env.call("section.create", json!({"name": "Review"})).await;
    let sid = s["id"].as_str().unwrap().to_owned();

    env.call(
        "workspace.organizeMany",
        json!({"ids": [a, b], "status": "backlog", "sectionId": sid}),
    )
    .await;
    for id in [&a, &b] {
        let w = env.workspace(id).await;
        assert_eq!(w.section_id.as_deref(), Some(sid.as_str()));
        assert!(w.status.is_some());
    }

    // An unknown id changes nothing.
    let e = env
        .call_err(
            "workspace.organizeMany",
            json!({"ids": [a, "missing"], "sectionId": null}),
        )
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    assert_eq!(
        env.workspace(&a).await.section_id.as_deref(),
        Some(sid.as_str())
    );

    // Clear both; no fields is a no-op.
    env.call(
        "workspace.organizeMany",
        json!({"ids": [a, b], "status": null, "sectionId": null}),
    )
    .await;
    env.call("workspace.organizeMany", json!({"ids": [a]}))
        .await;
    for id in [&a, &b] {
        let w = env.workspace(id).await;
        assert_eq!(w.section_id, None);
        assert_eq!(w.status, None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reorder_numbers_a_group_in_one_call() {
    let env = TestEnv::start().await;
    let a = new_workspace(&env).await;
    let b = new_workspace(&env).await;
    let c = new_workspace(&env).await;

    env.call("workspace.reorder", json!({"ids": [c, a, b]}))
        .await;
    assert_eq!(env.workspace(&c).await.sort_order, Some(0));
    assert_eq!(env.workspace(&a).await.sort_order, Some(1));
    assert_eq!(env.workspace(&b).await.sort_order, Some(2));

    // An unknown id changes nothing; repeated ids are refused.
    let e = env
        .call_err("workspace.reorder", json!({"ids": [b, "missing"]}))
        .await;
    assert_eq!(e.reason(), Some(ErrorReason::NotFound));
    assert_eq!(env.workspace(&b).await.sort_order, Some(2));
    env.call_err("workspace.reorder", json!({"ids": [a, a]}))
        .await;
    env.call("workspace.reorder", json!({"ids": []})).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn diagnostics_report_and_redaction() {
    let env = TestEnv::start().await;
    let r = env.call("daemon.diagnostics", json!({})).await;
    assert!(r["generatedAt"].as_i64().unwrap() > 0);
    let titles: Vec<&str> = r["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Multiplex", "Shell", "PATH", "Tools", "System"]);
    let text = r["text"].as_str().unwrap();
    assert!(text.starts_with("Multiplex diagnostics"));
    assert!(text.contains("Data folder"));

    let home = std::env::var("HOME").unwrap();
    let redacted = env
        .call("daemon.diagnostics", json!({"redact": true}))
        .await;
    let t = redacted["text"].as_str().unwrap();
    assert!(
        !t.contains(&home),
        "home folder left in the redacted report"
    );
    let e = env
        .call_err("daemon.diagnostics", json!({"redact": "yes"}))
        .await;
    assert_eq!(e.code, -32602);
}
