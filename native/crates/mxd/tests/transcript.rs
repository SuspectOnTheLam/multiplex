//! M3 transcript (protocols §5.3) end to end: the daemon stores the SDK
//! messages items are derived from (API retries, compaction status and
//! boundary, background tasks) and serves turn details, compaction and
//! system items over `session.items` and `session:<id>`. Uses the scripted
//! fake agent.

mod common;

use common::TestEnv;
use mx_proto::ChatItem;
use mx_proto::m3::transcript::{CompactionStatus, CompactionTrigger, SystemEvent};
use serde_json::json;

const SCRIPT: &str = r##"{
  "model": "claude-opus-4-5-20251101",
  "turns": [
    {"match": "t:retry", "steps": [
      {"emit": {"type": "system", "subtype": "api_retry", "attempt": 1, "max_retries": 10, "retry_delay_ms": 500, "error_status": 529, "error": "overloaded"}},
      {"emit": {"type": "system", "subtype": "init", "model": "claude-opus-4-5-20251101", "tools": []}},
      {"assistant": "Answered after a retry."}
    ]},
    {"match": "t:compact", "steps": [
      {"emit": {"type": "system", "subtype": "status", "status": "compacting"}},
      {"emit": {"type": "system", "subtype": "status", "status": "requesting"}},
      {"emit": {"type": "system", "subtype": "compact_boundary", "compact_metadata": {"trigger": "manual", "pre_tokens": 64000}}},
      {"emit": {"type": "user", "parent_tool_use_id": null, "isSynthetic": true, "message": {"role": "user", "content": "This session is being continued from a previous conversation. The summary."}}},
      {"assistant": "Compacted."}
    ]},
    {"match": "t:bg", "steps": [
      {"emit": {"type": "system", "subtype": "task_started", "task_id": "bash_7", "description": "npm run dev", "task_type": "local_bash", "is_backgrounded": true}},
      {"assistant": "The server runs in the background."},
      {"emit": {"type": "system", "subtype": "task_notification", "task_id": "bash_7", "status": "failed", "output_file": "/tmp/x", "summary": "exit 1"}}
    ]}
  ],
  "fallback": {"steps": [{"assistant": "OK"}]}
}"##;

#[tokio::test(flavor = "multi_thread")]
async fn turn_details_and_system_items() {
    let env = TestEnv::start_with(SCRIPT, Vec::new()).await;
    for f in mx_proto::features::m3::TRANSCRIPT {
        assert!(env.hello.features.iter().any(|x| x == f), "missing {f}");
    }
    let (_ws, sid) = env.ready_session().await;

    // An API retry, then the answer: one finished retry row, and the turn
    // knows its model, start time and usage.
    env.send(&sid, "t:retry", None).await;
    env.wait_turns(&sid, 1).await;
    let items = env.items(&sid).await;
    let retry = items
        .iter()
        .find_map(|i| match i {
            ChatItem::System {
                event: SystemEvent::ApiRetry,
                text,
                data,
                ..
            } => Some((text.clone(), data.clone())),
            _ => None,
        })
        .expect("an apiRetry row");
    assert_eq!(retry.0, "Retried the request once");
    assert_eq!(retry.1.unwrap()["errorStatus"], json!(529));
    let ChatItem::Turn {
        model,
        started_at,
        usage,
        ts,
        ..
    } = items.last().unwrap()
    else {
        panic!("the turn ends the list: {items:?}")
    };
    // The fake agent answers as the session's model.
    assert!(model.as_deref().is_some_and(|m| !m.is_empty()));
    assert!(started_at.is_some_and(|s| s <= *ts));
    assert!(usage.is_some(), "the result's usage");
    // `init` and `requesting` status messages are not stored.
    assert!(!items.iter().any(|i| matches!(i, ChatItem::Notice { .. })));

    // Compaction: running, then done with its summary; the summary is not
    // a user item.
    env.send(&sid, "t:compact", None).await;
    env.wait_turns(&sid, 2).await;
    let items = env.items(&sid).await;
    let compactions: Vec<&ChatItem> = items
        .iter()
        .filter(|i| matches!(i, ChatItem::Compaction { .. }))
        .collect();
    assert_eq!(compactions.len(), 1, "{items:?}");
    let ChatItem::Compaction {
        trigger,
        status,
        pre_tokens,
        summary,
        ..
    } = compactions[0]
    else {
        unreachable!()
    };
    assert_eq!(*trigger, CompactionTrigger::Manual);
    assert_eq!(*status, CompactionStatus::Done);
    assert_eq!(*pre_tokens, Some(64000));
    assert!(
        summary
            .as_deref()
            .is_some_and(|s| s.ends_with("The summary."))
    );
    let users: Vec<&str> = items
        .iter()
        .filter_map(|i| match i {
            ChatItem::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["t:retry", "t:compact"]);

    // A background task: a started row and a failed row.
    env.send(&sid, "t:bg", None).await;
    env.wait_turns(&sid, 3).await;
    let rows: Vec<String> = env
        .until("both background task rows", || async {
            let texts: Vec<String> = env
                .items(&sid)
                .await
                .into_iter()
                .filter_map(|i| match i {
                    ChatItem::System {
                        event: SystemEvent::BackgroundTask,
                        text,
                        ..
                    } => Some(text),
                    _ => None,
                })
                .collect();
            (texts.len() == 2).then_some(texts)
        })
        .await;
    assert_eq!(
        rows,
        [
            "Started in the background: npm run dev",
            "Background task failed: npm run dev"
        ]
    );
}
