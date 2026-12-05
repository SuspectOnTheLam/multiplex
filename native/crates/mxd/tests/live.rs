//! LIVE smoke test against the real compiled sidecar and Claude, gated by
//! `MX_LIVE=1` (costs a little money; model claude-haiku-5-5, tiny prompt).
//!
//! `MX_LIVE=1 cargo test -p mxd --test live -- --nocapture`

mod common;

use std::path::Path;
use std::time::Duration;

use common::TestEnv;
use mx_proto::{ChatItem, InteractionStatus, SessionStatus, TurnOutcome, WorkspaceState};
use serde_json::json;

const MODEL: &str = "claude-haiku-5-5";

#[tokio::test(flavor = "multi_thread")]
async fn live_agent_creates_a_file() {
    if std::env::var("MX_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: set MX_LIVE=1 to run the live smoke test");
        return;
    }
    let env = TestEnv::start_live(Vec::new()).await;
    assert!(env.hello.sidecar.ok, "{:?}", env.hello.sidecar);
    env.call(
        "settings.update",
        json!({"defaultModel": MODEL, "defaultPermissionMode": "acceptEdits"}),
    )
    .await;
    let repo = env.repo_id().await;
    let ws = env
        .call(
            "workspace.create",
            json!({
                "repoId": repo,
                "task": "Create a file named hello.txt in the current directory whose entire content is the word hi. Do nothing else. Reply with one word.",
                "permissionMode": "acceptEdits",
                "model": MODEL,
            }),
        )
        .await;
    let wid = ws["id"].as_str().unwrap().to_owned();
    let ws = env.wait_ws_state(&wid, WorkspaceState::Ready).await;
    let sid = env
        .until("the task session", || async {
            env.workspace(&wid).await.active_session_id
        })
        .await;
    // Approve anything the agent asks for (it should not need to).
    let turns = env
        .until_for("the live turn to end", Duration::from_secs(240), || async {
            for item in env.items(&sid).await {
                if let ChatItem::Interaction {
                    id,
                    status: InteractionStatus::Pending,
                    ..
                } = item
                {
                    let _ = env
                        .client
                        .call_value(
                            "session.resolve",
                            json!({"sessionId": sid, "interactionId": id, "decision": "allow"}),
                        )
                        .await;
                }
            }
            let turns = env.turns(&sid).await;
            let s = env.session(&sid).await;
            (!turns.is_empty() && matches!(s.status, SessionStatus::Idle | SessionStatus::Error))
                .then_some(turns)
        })
        .await;
    let items = env.items(&sid).await;
    for i in &items {
        eprintln!("{}", mxd::session::items_text(i));
    }
    let ChatItem::Turn {
        outcome,
        stats,
        cost_usd,
        ..
    } = &turns[0]
    else {
        unreachable!()
    };
    assert_eq!(*outcome, TurnOutcome::Success, "{items:#?}");
    let file = Path::new(&ws.path).join("hello.txt");
    let content = std::fs::read_to_string(&file).expect("hello.txt was created");
    assert_eq!(content.trim(), "hi");
    assert!(stats.files >= 1, "{stats:?}");
    let session = env.session(&sid).await;
    eprintln!(
        "live: cost ${:.4} (turn {:?}), context {:?}/{:?}, sdk session {:?}",
        session.cost_usd,
        cost_usd,
        session.context_tokens,
        session.context_window,
        session.sdk_session_id
    );
    assert!(session.sdk_session_id.is_some());
    assert!(session.cost_usd > 0.0);
}
