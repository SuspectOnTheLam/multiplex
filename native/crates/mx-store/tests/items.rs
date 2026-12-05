//! `items_from_events` against realistic fixtures, and the incremental
//! builder against the full recompute.

use std::path::PathBuf;

use mx_proto::m3::transcript::{CompactionStatus, CompactionTrigger, SystemEvent};
use mx_proto::{ChatItem, DiffStats, SessionEvent, ToolStatus, TurnOutcome, UserDelivery};
use mx_store::items::{
    ItemsBuilder, ItemsDelta, apply_delta, is_queued_item, items_from_events, model_display_name,
    multiplex_system_message, page_items, queue_delta, queued_item, stores_system_message,
    with_queue,
};
use mx_store::{
    NewRepo, NewSession, NewWorkspace, Queries, QueueState, QueuedMessage, SessionEventRow, Store,
    StoreOptions,
};
use serde_json::{Value, json};

struct Fixture {
    root: String,
    rows: Vec<SessionEventRow>,
    raw: Value,
}

fn fixture(name: &str) -> Fixture {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let raw: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let root = raw["root"].as_str().unwrap().to_owned();
    let rows = raw["events"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let mut e = e.clone();
            let obj = e.as_object_mut().unwrap();
            let event_id = obj.remove("eventId").unwrap().as_str().unwrap().to_owned();
            let ts = obj.remove("ts").unwrap().as_i64().unwrap();
            let event: SessionEvent = serde_json::from_value(e)
                .unwrap_or_else(|err| panic!("{name} event {event_id}: {err}"));
            SessionEventRow::new("s1", i as u64, event_id, ts, event)
        })
        .collect();
    Fixture { root, rows, raw }
}

fn expected(f: &Fixture, key: &str) -> Vec<ChatItem> {
    serde_json::from_value(f.raw[key].clone()).unwrap()
}

/// Compares item lists one by one so a failure names the first difference.
fn assert_items(actual: &[ChatItem], expected: &[ChatItem]) {
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(
            serde_json::to_value(a).unwrap(),
            serde_json::to_value(e).unwrap(),
            "item {i} differs"
        );
    }
    assert_eq!(
        actual.iter().map(ChatItem::id).collect::<Vec<_>>(),
        expected.iter().map(ChatItem::id).collect::<Vec<_>>(),
        "item ids differ"
    );
    assert_eq!(actual, expected);
}

/// Feeds rows one at a time; after each, a client list maintained only from
/// the deltas must equal the full recompute of the prefix.
fn assert_incremental_matches(rows: &[SessionEventRow], root: &str) -> Vec<usize> {
    let mut builder = ItemsBuilder::new(root);
    let mut client: Vec<ChatItem> = Vec::new();
    let mut resets = Vec::new();
    for k in 0..rows.len() {
        let delta = builder.push(&rows[k]);
        let full = items_from_events(&rows[..=k], root);
        if delta == ItemsDelta::Reset {
            resets.push(k);
        }
        apply_delta(&mut client, &delta, || full.clone());
        assert_eq!(builder.items(), &full[..], "builder state after event {k}");
        assert_eq!(client, full, "client list after event {k}");
        // Every upserted item is the builder's current version.
        if let ItemsDelta::Upsert(items) = &delta {
            for item in items {
                assert_eq!(builder.item(item.id()), Some(item));
            }
        }
    }
    resets
}

#[test]
fn basic_turn_matches_fixture() {
    let f = fixture("items_basic_turn.json");
    assert_items(
        &items_from_events(&f.rows, &f.root),
        &expected(&f, "expected"),
    );
}

#[test]
fn subagent_and_rollback_match_fixture() {
    let f = fixture("items_subagent_rollback.json");
    assert_items(
        &items_from_events(&f.rows, &f.root),
        &expected(&f, "expected"),
    );
    // Just before the rollback: turn 2 is visible, interrupted, with its
    // running Write marked error and its pending permission cancelled.
    let rollback_at = f
        .rows
        .iter()
        .position(|r| r.event_id == f.raw["rollbackEventId"])
        .unwrap();
    assert_items(
        &items_from_events(&f.rows[..rollback_at], &f.root),
        &expected(&f, "expectedBeforeRollback"),
    );
}

#[test]
fn incremental_equals_full_recompute() {
    let f = fixture("items_basic_turn.json");
    assert!(assert_incremental_matches(&f.rows, &f.root).is_empty());

    let f = fixture("items_subagent_rollback.json");
    let resets = assert_incremental_matches(&f.rows, &f.root);
    let rollback_at = f
        .rows
        .iter()
        .position(|r| r.event_id == f.raw["rollbackEventId"])
        .unwrap();
    assert_eq!(resets, vec![rollback_at]);
}

/// Marking the rolled-back events reverted (what the daemon does before it
/// appends the rollback event) gives the same items as letting the rollback
/// event drop them.
#[test]
fn reverted_flags_and_rollback_event_agree() {
    let f = fixture("items_subagent_rollback.json");
    let from = f
        .rows
        .iter()
        .position(|r| r.event_id == f.raw["rollbackFromEventId"])
        .unwrap();
    // The rollback starts at the turn's prompt, just before turn_started.
    let turn_start = f
        .rows
        .iter()
        .position(|r| r.event_id == f.raw["rollbackTurnStartEventId"])
        .unwrap();
    assert_eq!(from + 1, turn_start);
    assert!(matches!(
        f.rows[from].event,
        SessionEvent::UserMessage { .. }
    ));
    let to = f
        .rows
        .iter()
        .position(|r| r.event_id == f.raw["rollbackEventId"])
        .unwrap();
    let mut rows = f.rows.clone();
    for r in &mut rows[from..to] {
        r.reverted_at = Some(9999);
    }
    assert_items(
        &items_from_events(&rows, &f.root),
        &expected(&f, "expected"),
    );
    // Incrementally, the rollback event is then a plain upsert (no reset).
    assert!(assert_incremental_matches(&rows, &f.root).is_empty());
    // Dropping reverted rows entirely is the same as flagging them.
    let kept: Vec<_> = rows
        .iter()
        .filter(|r| r.reverted_at.is_none())
        .cloned()
        .collect();
    assert_eq!(
        items_from_events(&kept, &f.root),
        items_from_events(&rows, &f.root)
    );
}

fn row(idx: u64, event: SessionEvent) -> SessionEventRow {
    SessionEventRow::new("s", idx, format!("ev{idx}"), 100 + idx as i64, event)
}

fn sdk(message: Value) -> SessionEvent {
    SessionEvent::Sdk { message }
}

fn tool_use(uuid: &str, id: &str, name: &str, input: Value) -> SessionEvent {
    sdk(json!({
        "type": "assistant", "uuid": uuid, "session_id": "x", "parent_tool_use_id": null,
        "message": {"role": "assistant", "content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}
    }))
}

fn tool_result(uuid: &str, id: &str, content: Value, is_error: bool) -> SessionEvent {
    sdk(json!({
        "type": "user", "uuid": uuid, "session_id": "x", "parent_tool_use_id": null,
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error}]}
    }))
}

fn turn_ended(turn_id: &str, outcome: TurnOutcome) -> SessionEvent {
    SessionEvent::TurnEnded {
        turn_id: turn_id.into(),
        outcome,
        end_checkpoint: format!("{turn_id}-end"),
        stats: DiffStats::default(),
        duration_ms: 1,
        cost_usd: None,
        error: None,
        files: None,
        files_truncated: false,
    }
}

#[test]
fn tool_output_is_truncated_to_8000_chars() {
    let long = "é".repeat(9000);
    let rows = vec![
        row(0, tool_use("a", "t1", "Bash", json!({"command": "yes"}))),
        row(1, tool_result("u", "t1", json!(long), false)),
    ];
    let items = items_from_events(&rows, "/w");
    let ChatItem::Tool { output, status, .. } = &items[0] else {
        panic!("not a tool: {:?}", items[0]);
    };
    assert_eq!(*status, ToolStatus::Done);
    let output = output.as_ref().unwrap();
    assert_eq!(output.chars().count(), 8000);
    assert!(output.ends_with('…'));
}

#[test]
fn reverted_events_are_ignored() {
    let mut rows = vec![
        row(
            0,
            SessionEvent::UserMessage {
                message_id: "m1".into(),
                text: "hi".into(),
                delivery: UserDelivery::Sent,
                attachments: vec![],
                origin: None,
            },
        ),
        row(
            1,
            SessionEvent::UserMessage {
                message_id: "m2".into(),
                text: "gone".into(),
                delivery: UserDelivery::Queued,
                attachments: vec![],
                origin: None,
            },
        ),
    ];
    rows[1].reverted_at = Some(5);
    let items = items_from_events(&rows, "/w");
    assert_eq!(items.iter().map(ChatItem::id).collect::<Vec<_>>(), ["m1"]);
}

#[test]
fn duplicates_and_orphans_are_harmless() {
    let rows = vec![
        // A result for a tool we never saw.
        row(0, tool_result("u0", "ghost", json!("x"), false)),
        row(1, tool_use("a1", "t1", "Glob", json!({"pattern": "**/*.rs"}))),
        // The same tool_use delivered again (e.g. after a resume).
        row(2, tool_use("a1b", "t1", "Glob", json!({"pattern": "**/*.rs"}))),
        row(3, tool_result("u1", "t1", json!([{"type": "text", "text": "a.rs"}]), false)),
        row(4, tool_use("a1c", "t1", "Glob", json!({"pattern": "**/*.rs"}))),
        // A resolution for an unknown interaction.
        row(
            5,
            SessionEvent::InteractionResolved {
                interaction_id: "nope".into(),
                resolution: serde_json::from_value(json!({"decision": "deny", "by": {"clientKind": "app", "name": "Mac"}, "at": 1})).unwrap(),
            },
        ),
    ];
    let items = items_from_events(&rows, "/w");
    assert_eq!(items.len(), 1);
    let ChatItem::Tool {
        status,
        output,
        ts,
        summary,
        ..
    } = &items[0]
    else {
        panic!()
    };
    assert_eq!(*status, ToolStatus::Done, "re-delivery keeps the result");
    assert_eq!(output.as_deref(), Some("a.rs"));
    assert_eq!(*ts, 101, "keeps the first ts");
    assert_eq!(summary, "**/*.rs");
    assert_incremental_matches(&rows, "/w");
}

#[test]
fn turn_indexes_and_unmatched_turn_end() {
    let rows = vec![
        row(
            0,
            SessionEvent::TurnStarted {
                turn_id: "t1".into(),
                start_checkpoint: "s1".into(),
                message_ids: Vec::new(),
            },
        ),
        row(1, turn_ended("t1", TurnOutcome::Success)),
        // Repeated turn_ended: same item, same index.
        row(2, turn_ended("t1", TurnOutcome::Success)),
        // turn_ended without a turn_started (e.g. after a daemon crash).
        row(3, turn_ended("t2", TurnOutcome::Error)),
        row(
            4,
            SessionEvent::TurnStarted {
                turn_id: "t3".into(),
                start_checkpoint: "s3".into(),
                message_ids: Vec::new(),
            },
        ),
        // A turn still running produces no turn item yet.
    ];
    let items = items_from_events(&rows, "/w");
    let turns: Vec<(String, u32, String)> = items
        .iter()
        .filter_map(|i| match i {
            ChatItem::Turn {
                id,
                index,
                start_checkpoint,
                ..
            } => Some((id.clone(), *index, start_checkpoint.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        turns,
        vec![
            ("t1".to_owned(), 1, "s1".to_owned()),
            ("t2".to_owned(), 2, String::new())
        ]
    );
    let mut b = ItemsBuilder::from_events(&rows, "/w");
    assert_eq!(b.turn_count(), 3);
    b.push(&row(5, turn_ended("t3", TurnOutcome::Success)));
    assert!(matches!(
        b.item("t3"),
        Some(ChatItem::Turn { index: 3, .. })
    ));
    assert_incremental_matches(&rows, "/w");
}

#[test]
fn server_tool_results_and_string_content() {
    let rows = vec![
        row(
            0,
            sdk(json!({
                "type": "assistant", "uuid": "a", "parent_tool_use_id": null,
                "message": {"role": "assistant", "content": [
                    {"type": "server_tool_use", "id": "srv1", "name": "web_search", "input": {"query": "rust"}},
                    {"type": "web_search_tool_result", "tool_use_id": "srv1", "content": [
                        {"type": "web_search_result", "title": "Rust", "url": "https://rust-lang.org"}
                    ]},
                    {"type": "redacted_thinking", "data": "xx"},
                    {"type": "thinking", "thinking": "", "signature": "s"}
                ]}
            })),
        ),
        row(
            1,
            sdk(
                json!({"type": "assistant", "uuid": "b", "parent_tool_use_id": null,
                "message": {"role": "assistant", "content": "plain string content"}}),
            ),
        ),
        row(
            2,
            sdk(json!({"type": "result", "subtype": "error_max_turns", "is_error": true})),
        ),
        row(
            3,
            sdk(json!({"type": "system", "subtype": "api_retry", "attempt": 1})),
        ),
    ];
    let items = items_from_events(&rows, "/w");
    // M3: the trailing api_retry is a system row (outside a turn it stays
    // open).
    assert_eq!(items.len(), 3);
    assert!(matches!(&items[2], ChatItem::System { text, .. } if text == "Retrying (attempt 1)…"));
    match &items[0] {
        ChatItem::Tool {
            status,
            output,
            summary,
            ..
        } => {
            assert_eq!(*status, ToolStatus::Done);
            assert_eq!(output.as_deref(), Some("Rust (https://rust-lang.org)"));
            assert_eq!(summary, r#"{"query":"rust"}"#);
        }
        other => panic!("{other:?}"),
    }
    assert!(
        matches!(&items[1], ChatItem::Assistant { id, text, .. } if id == "b:0" && text == "plain string content")
    );
}

#[test]
fn deltas_list_only_touched_items_in_order() {
    let mut b = ItemsBuilder::new("/w");
    let d = b.push(&row(
        0,
        tool_use("a", "t1", "Read", json!({"file_path": "/w/x"})),
    ));
    let ItemsDelta::Upsert(items) = &d else {
        panic!()
    };
    assert_eq!(items.len(), 1);
    assert_eq!(d.to_event_body().map(|_| ()), Some(()));
    // An SDK message that changes nothing yields an empty delta.
    let d = b.push(&row(1, sdk(json!({"type": "system", "subtype": "init"}))));
    assert!(d.is_empty());
    assert!(d.to_event_body().is_none());
    // A turn end touches the running tool (error) and then the turn item.
    b.push(&row(
        2,
        SessionEvent::TurnStarted {
            turn_id: "T".into(),
            start_checkpoint: "c".into(),
            message_ids: Vec::new(),
        },
    ));
    let d = b.push(&row(3, turn_ended("T", TurnOutcome::Interrupted)));
    let ItemsDelta::Upsert(items) = d else {
        panic!()
    };
    assert_eq!(
        items.iter().map(ChatItem::id).collect::<Vec<_>>(),
        ["t1", "T"]
    );
    assert!(matches!(
        items[0],
        ChatItem::Tool {
            status: ToolStatus::Error,
            ..
        }
    ));
}

#[test]
fn paging_over_derived_items() {
    let f = fixture("items_basic_turn.json");
    let items = items_from_events(&f.rows, &f.root);
    let last = page_items(&items, None, Some(4));
    assert_eq!(last.items, items[items.len() - 4..].to_vec());
    assert!(last.has_more);
    let before = page_items(&items, Some((items.len() - 4) as u64), Some(100));
    assert_eq!(before.items, items[..items.len() - 4].to_vec());
    assert!(!before.has_more);
}

fn open_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(
        dir.path().join("multiplex.db"),
        StoreOptions {
            readers: 2,
            default_settings: mx_store::default_settings("/Users/me"),
        },
    )
    .unwrap();
    (dir, store)
}

/// The daemon's real rollback flow against SQLite: append, revert the turn's
/// events, append the rollback event, continue. `session_items` and an
/// in-memory builder fed the same rows agree with the fixture.
#[test]
fn store_round_trip_with_daemon_rollback_flow() {
    let f = fixture("items_subagent_rollback.json");
    let (_dir, store) = open_store();
    let root = f.root.clone();
    let session_id = store
        .write(move |w| {
            let repo = w.create_repo(NewRepo {
                name: "app".into(),
                path: "/src/app".into(),
                default_branch: "main".into(),
                ..Default::default()
            })?;
            let ws = w.create_workspace(NewWorkspace {
                repo_id: repo.id,
                dir_name: "porto".into(),
                title: "Auth".into(),
                branch: "auth".into(),
                target_branch: "main".into(),
                base_commit: "abc".into(),
                path: root,
                ..Default::default()
            })?;
            Ok(w.create_session(NewSession {
                workspace_id: ws.id,
                title: "Auth".into(),
                ..Default::default()
            })?
            .id)
        })
        .unwrap();

    let mut live = ItemsBuilder::new(&f.root);
    for r in f.rows.clone() {
        let sid = session_id.clone();
        let is_rollback = matches!(r.event, SessionEvent::Rollback { .. });
        let stored = store
            .write(move |w| {
                if let SessionEvent::Rollback { to_turn_id, .. } = &r.event {
                    w.revert_turn(&sid, to_turn_id, r.ts)?;
                }
                w.append_event(&sid, &r.event_id, &r.event, r.ts)
            })
            .unwrap()
            .expect("new event");
        let delta = live.push(&stored);
        assert_eq!(is_rollback, delta == ItemsDelta::Reset);
    }
    let sid = session_id.clone();
    let from_db = store.read(move |r| r.session_items(&sid)).unwrap();
    assert_items(&from_db, &expected(&f, "expected"));
    assert_eq!(live.items(), &from_db[..]);

    // The reverted rows are still stored, flagged.
    let sid = session_id.clone();
    let all = store.read(move |r| r.list_events(&sid, true)).unwrap();
    assert_eq!(all.len(), f.rows.len());
    // Turn 2's prompt (m2), turn_started and the 4 events after it.
    let reverted: Vec<&str> = all
        .iter()
        .filter(|r| r.reverted_at.is_some())
        .map(|r| r.event_id.as_str())
        .collect();
    assert_eq!(reverted, ["e10", "e11", "e12", "e13", "e14", "e15"]);
    assert!(
        !from_db.iter().any(|i| i.id() == "m2"),
        "the rolled-back turn's prompt is gone"
    );
    // A builder rebuilt from the non-reverted rows agrees too.
    let sid = session_id.clone();
    let rows = store.read(move |r| r.list_events(&sid, false)).unwrap();
    assert_eq!(items_from_events(&rows, &f.root), from_db);
}

fn user(id: &str, text: &str, delivery: UserDelivery) -> SessionEvent {
    SessionEvent::UserMessage {
        message_id: id.into(),
        text: text.into(),
        delivery,
        attachments: vec![],
        origin: None,
    }
}

fn turn_started(turn_id: &str) -> SessionEvent {
    SessionEvent::TurnStarted {
        turn_id: turn_id.into(),
        start_checkpoint: format!("{turn_id}-start"),
        message_ids: Vec::new(),
    }
}

fn say(uuid: &str, text: &str) -> SessionEvent {
    sdk(json!({
        "type": "assistant", "uuid": uuid, "parent_tool_use_id": null,
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}
    }))
}

fn ids(items: &[ChatItem]) -> Vec<&str> {
    items.iter().map(ChatItem::id).collect()
}

/// A rollback drops the prompt that started the turn (the user_message
/// directly before turn_started) but nothing before it: not a steer sent
/// into the previous turn, not a notice between the turns.
#[test]
fn rollback_drops_the_turns_prompt_only() {
    let rows = vec![
        row(0, user("m1", "first", UserDelivery::Sent)),
        row(1, turn_started("t1")),
        row(2, say("a1", "one")),
        row(3, user("s1", "also this", UserDelivery::Steer)),
        row(4, say("a2", "ok")),
        row(5, turn_ended("t1", TurnOutcome::Success)),
        row(
            6,
            SessionEvent::Notice {
                level: mx_proto::NoticeLevel::Info,
                title: "between turns".into(),
                text: None,
            },
        ),
        row(7, user("m2", "second", UserDelivery::Sent)),
        row(8, turn_started("t2")),
        row(9, say("a3", "two")),
        row(10, turn_ended("t2", TurnOutcome::Success)),
        row(11, user("m3", "third", UserDelivery::Sent)),
        row(12, turn_started("t3")),
        row(13, say("a4", "three")),
        row(14, turn_ended("t3", TurnOutcome::Success)),
        row(
            15,
            SessionEvent::Rollback {
                to_turn_id: "t3".into(),
                restored_files: false,
            },
        ),
    ];
    let items = items_from_events(&rows, "/w");
    assert_eq!(
        ids(&items),
        [
            "m1", "a1:0", "s1", "a2:0", "t1", "ev6", "m2", "a3:0", "t2", "ev15"
        ]
    );
    assert!(matches!(
        &items[9],
        ChatItem::Notice { title, .. } if title == "Rolled back to before turn 3"
    ));
    assert_eq!(assert_incremental_matches(&rows, "/w"), vec![15]);

    // Rolling back t2 instead drops m2 but keeps the notice before it.
    let mut rows2 = rows[..15].to_vec();
    rows2.push(row(
        15,
        SessionEvent::Rollback {
            to_turn_id: "t2".into(),
            restored_files: true,
        },
    ));
    assert_eq!(
        ids(&items_from_events(&rows2, "/w")),
        ["m1", "a1:0", "s1", "a2:0", "t1", "ev6", "ev15"]
    );
    // Pre-marking exactly what revert_turn marks (from m2 on) agrees.
    let mut marked = rows2.clone();
    for r in &mut marked[7..15] {
        r.reverted_at = Some(1);
    }
    assert_eq!(
        items_from_events(&marked, "/w"),
        items_from_events(&rows2, "/w")
    );

    // A turn with no user_message right before turn_started (a notice sits
    // in between) keeps everything before turn_started.
    let rows3 = vec![
        row(0, user("m1", "first", UserDelivery::Sent)),
        row(
            1,
            SessionEvent::Notice {
                level: mx_proto::NoticeLevel::Warning,
                title: "x".into(),
                text: None,
            },
        ),
        row(2, turn_started("t1")),
        row(3, say("a1", "one")),
        row(
            4,
            SessionEvent::Rollback {
                to_turn_id: "t1".into(),
                restored_files: false,
            },
        ),
    ];
    assert_eq!(ids(&items_from_events(&rows3, "/w")), ["m1", "ev1", "ev4"]);
}

#[test]
fn queued_user_message_events_are_ignored() {
    let rows = vec![
        row(0, user("m1", "now", UserDelivery::Sent)),
        row(1, user("q1", "later", UserDelivery::Queued)),
        row(2, user("s1", "steer", UserDelivery::Steer)),
    ];
    assert_eq!(ids(&items_from_events(&rows, "/w")), ["m1", "s1"]);
    assert_incremental_matches(&rows, "/w");
}

fn qmsg(id: &str, position: i64, state: QueueState) -> QueuedMessage {
    QueuedMessage {
        id: id.into(),
        session_id: "s".into(),
        position,
        text: format!("text of {id}"),
        attachments: if id == "q2" {
            vec!["a.png".into()]
        } else {
            vec![]
        },
        client_message_id: None,
        state,
        created_at: 50 + position,
        updated_at: 50 + position,
    }
}

/// A session as the daemon holds it: the event log, the queue and the live
/// builder, plus a client list maintained only from the notifications.
struct Sim {
    rows: Vec<SessionEventRow>,
    queue: Vec<QueuedMessage>,
    builder: ItemsBuilder,
    client: Vec<ChatItem>,
}

impl Sim {
    fn new() -> Self {
        Sim {
            rows: Vec::new(),
            queue: Vec::new(),
            builder: ItemsBuilder::new("/w"),
            client: Vec::new(),
        }
    }

    /// What `session.items` returns.
    fn served(&self) -> Vec<ChatItem> {
        with_queue(items_from_events(&self.rows, "/w"), &self.queue)
    }

    fn deliver(&mut self, delta: ItemsDelta) {
        let full = self.served();
        apply_delta(&mut self.client, &delta, || full.clone());
        assert_eq!(self.client, full);
        let n = self.client.len();
        let first_queued = self.client.iter().position(is_queued_item).unwrap_or(n);
        assert!(
            self.client[first_queued..].iter().all(is_queued_item),
            "queued items are the tail"
        );
    }

    fn event(&mut self, event: SessionEvent) {
        let r = row(self.rows.len() as u64, event);
        self.rows.push(r.clone());
        let delta = self.builder.push(&r);
        self.deliver(delta);
    }

    fn queue_set(&mut self, id: &str, state: QueueState) {
        let m = self.queue.iter_mut().find(|m| m.id == id).unwrap();
        assert!(m.state == state || m.state.can_become(state));
        m.state = state;
        let delta = queue_delta(m);
        self.deliver(delta);
    }

    fn enqueue(&mut self, id: &str) {
        let m = qmsg(id, self.queue.len() as i64 + 1, QueueState::Queued);
        self.queue.push(m.clone());
        self.deliver(queue_delta(&m));
    }
}

/// queued → sent and queued → cancelled: the served list (events plus the
/// queue tail) and a client fed only deltas agree after every step, and a
/// sent message ends up right before the turn it started.
#[test]
fn queued_messages_sent_and_cancelled() {
    let mut sim = Sim::new();
    sim.event(user("m1", "first", UserDelivery::Sent));
    sim.event(turn_started("t1"));
    sim.event(say("a1", "working"));
    sim.enqueue("q1");
    sim.enqueue("q2");
    sim.enqueue("q3");
    // Output keeps arriving while messages wait: the queue stays the tail.
    sim.event(say("a2", "still working"));
    assert_eq!(ids(&sim.served()), ["m1", "a1:0", "a2:0", "q1", "q2", "q3"]);
    assert_eq!(
        sim.served()[4],
        ChatItem::User {
            id: "q2".into(),
            ts: 52,
            text: "text of q2".into(),
            delivery: UserDelivery::Queued,
            attachments: Some(vec!["a.png".into()]),
            origin: None,
        }
    );
    // A steer while queued messages wait lands before the queue.
    sim.event(user("s1", "steer", UserDelivery::Steer));
    sim.event(turn_ended("t1", TurnOutcome::Success));
    assert_eq!(
        ids(&sim.served()),
        ["m1", "a1:0", "a2:0", "s1", "t1", "q1", "q2", "q3"]
    );

    // q2 is cancelled: reset, and it is gone.
    sim.queue_set("q2", QueueState::Cancelled);
    assert_eq!(
        ids(&sim.served()),
        ["m1", "a1:0", "a2:0", "s1", "t1", "q1", "q3"]
    );

    // q1 starts: claimed (still shown queued), then its user_message.
    sim.queue_set("q1", QueueState::Sending);
    assert_eq!(ids(&sim.served()).iter().filter(|i| **i == "q1").count(), 1);
    sim.event(user("q1", "text of q1", UserDelivery::Sent));
    sim.queue_set("q1", QueueState::Sent);
    sim.event(turn_started("t2"));
    sim.event(say("a3", "on q1"));
    sim.event(turn_ended("t2", TurnOutcome::Success));
    let served = sim.served();
    assert_eq!(
        ids(&served),
        ["m1", "a1:0", "a2:0", "s1", "t1", "q1", "a3:0", "t2", "q3"]
    );
    assert!(matches!(
        &served[5],
        ChatItem::User {
            delivery: UserDelivery::Sent,
            ts: 106,
            ..
        }
    ));

    // A failed send puts q3 back in line; then it is cancelled.
    sim.queue_set("q3", QueueState::Sending);
    sim.queue_set("q3", QueueState::Queued);
    assert_eq!(ids(&sim.served()).last(), Some(&"q3"));
    sim.queue_set("q3", QueueState::Cancelled);
    assert!(sim.served().iter().all(|i| !is_queued_item(i)));

    // Rolling back t2 drops q1's sent message too (it was t2's prompt).
    sim.event(SessionEvent::Rollback {
        to_turn_id: "t2".into(),
        restored_files: false,
    });
    assert_eq!(
        ids(&sim.served()),
        ["m1", "a1:0", "a2:0", "s1", "t1", "ev10"]
    );
}

#[test]
fn queue_deltas_and_items() {
    let q = qmsg("q1", 1, QueueState::Queued);
    assert_eq!(queue_delta(&q), ItemsDelta::Upsert(vec![queued_item(&q)]));
    assert_eq!(
        queue_delta(&qmsg("q1", 1, QueueState::Cancelled)),
        ItemsDelta::Reset
    );
    assert!(queue_delta(&qmsg("q1", 1, QueueState::Sending)).is_empty());
    assert!(queue_delta(&qmsg("q1", 1, QueueState::Sent)).is_empty());
    // Only waiting rows are appended, and never twice.
    let derived = items_from_events(&[row(0, user("q0", "x", UserDelivery::Sent))], "/w");
    let queue = [
        qmsg("q0", 1, QueueState::Sending),
        qmsg("q1", 2, QueueState::Sent),
        qmsg("q2", 3, QueueState::Cancelled),
        qmsg("q3", 4, QueueState::Sending),
        qmsg("q4", 5, QueueState::Queued),
    ];
    assert_eq!(ids(&with_queue(derived, &queue)), ["q0", "q3", "q4"]);
}

/// Prints the derived items of every fixture (for updating their `expected`
/// lists after a deliberate derivation change):
/// `cargo test -p mx-store --test items dump_fixture_items -- --ignored --nocapture`.
#[test]
#[ignore]
fn dump_fixture_items() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("items_") && n.ends_with(".json"))
        .collect();
    names.sort();
    let mut out = serde_json::Map::new();
    for name in names {
        let f = fixture(&name);
        let mut entry = serde_json::Map::new();
        entry.insert(
            "expected".into(),
            serde_json::to_value(items_from_events(&f.rows, &f.root)).unwrap(),
        );
        if f.raw.get("expectedBeforeRollback").is_some() {
            let at = f
                .rows
                .iter()
                .position(|r| r.event_id == f.raw["rollbackEventId"])
                .unwrap();
            entry.insert(
                "expectedBeforeRollback".into(),
                serde_json::to_value(items_from_events(&f.rows[..at], &f.root)).unwrap(),
            );
        }
        out.insert(name, Value::Object(entry));
    }
    println!("FIXTURE-DUMP {}", Value::Object(out));
}

// ---- M3: turn details, compaction and system rows ---------------------------

#[test]
fn m3_fixtures_match_and_stream() {
    for name in ["items_m3_turn_details.json", "items_m3_system.json"] {
        let f = fixture(name);
        assert_items(
            &items_from_events(&f.rows, &f.root),
            &expected(&f, "expected"),
        );
        assert!(assert_incremental_matches(&f.rows, &f.root).is_empty());
    }
}

#[test]
fn turn_details_come_from_the_turn_only() {
    let f = fixture("items_m3_turn_details.json");
    let items = items_from_events(&f.rows, &f.root);
    let turns: Vec<&ChatItem> = items
        .iter()
        .filter(|i| matches!(i, ChatItem::Turn { .. }))
        .collect();
    let ChatItem::Turn {
        model,
        usage,
        started_at,
        fast_mode,
        files,
        ..
    } = turns[0]
    else {
        unreachable!()
    };
    assert_eq!(model.as_deref(), Some("claude-opus-4-5-20251101"));
    let u = usage.unwrap();
    assert_eq!(
        (u.input, u.output, u.cache_read, u.cache_write),
        (1200, 340, 50000, 2100)
    );
    assert_eq!(*started_at, Some(1001));
    assert_eq!(*fast_mode, Some(true));
    assert_eq!(files.as_ref().map(Vec::len), Some(2));
    // Turn 3 had no result and only a synthetic model: no usage or model
    // leaks in from turn 2.
    let ChatItem::Turn {
        model,
        usage,
        fast_mode,
        ..
    } = turns[2]
    else {
        unreachable!()
    };
    assert_eq!((model, usage, fast_mode), (&None, &None, &None));
}

#[test]
fn a_repeated_turn_end_keeps_its_details() {
    let f = fixture("items_m3_turn_details.json");
    let at = f.rows.iter().position(|r| r.event_id == "e12").unwrap();
    let mut b = ItemsBuilder::from_events(&f.rows, &f.root);
    let before = b.item("t1").cloned();
    let again = SessionEventRow::new("s1", 99, "again", 9999, f.rows[at].event.clone());
    b.push(&again);
    let after = b.item("t1").cloned().unwrap();
    let (
        Some(ChatItem::Turn {
            model: m1,
            usage: u1,
            started_at: s1,
            ..
        }),
        ChatItem::Turn {
            model: m2,
            usage: u2,
            started_at: s2,
            ..
        },
    ) = (before, after)
    else {
        unreachable!()
    };
    assert_eq!((m1, u1, s1), (m2, u2, s2));
}

#[test]
fn compaction_without_status_and_failed_compaction() {
    // A boundary with no status before it adds a finished compaction.
    let rows = vec![row(
        0,
        sdk(
            json!({"type": "system", "subtype": "compact_boundary", "uuid": "cb",
            "compact_metadata": {"trigger": "auto", "pre_tokens": 7}}),
        ),
    )];
    let items = items_from_events(&rows, "/w");
    assert!(matches!(
        &items[..],
        [ChatItem::Compaction { id, status: CompactionStatus::Done, trigger: CompactionTrigger::Auto,
            pre_tokens: Some(7), summary: None, .. }] if id == "cb"
    ));

    // A failed compaction becomes a warning notice in the same place.
    let rows = vec![
        row(0, user("m1", "hello", UserDelivery::Sent)),
        row(1, turn_started("t1")),
        row(
            2,
            sdk(
                json!({"type": "system", "subtype": "status", "status": "compacting", "uuid": "st"}),
            ),
        ),
        row(3, say("a1", "still here")),
        row(
            4,
            sdk(
                json!({"type": "system", "subtype": "status", "status": null,
            "compact_result": "failed", "compact_error": "Not enough messages", "uuid": "st2"}),
            ),
        ),
    ];
    let items = items_from_events(&rows, "/w");
    assert_eq!(ids(&items), ["m1", "st", "a1:0"]);
    assert!(
        matches!(&items[1], ChatItem::Notice { title, text: Some(t), ts: 102, .. }
        if title.contains("compact") && t == "Not enough messages")
    );
    assert_incremental_matches(&rows, "/w");

    // Still running when the turn ends: closed there, auto (not /compact).
    let rows = vec![
        row(0, user("m1", "go on", UserDelivery::Sent)),
        row(1, turn_started("t1")),
        row(
            2,
            sdk(
                json!({"type": "system", "subtype": "status", "status": "compacting", "uuid": "st"}),
            ),
        ),
        row(3, turn_ended("t1", TurnOutcome::Interrupted)),
    ];
    let items = items_from_events(&rows, "/w");
    assert!(matches!(
        &items[1],
        ChatItem::Compaction {
            status: CompactionStatus::Done,
            trigger: CompactionTrigger::Auto,
            ..
        }
    ));
    assert_incremental_matches(&rows, "/w");
}

#[test]
fn a_summary_needs_the_synthetic_marker_or_wording() {
    let rows = vec![
        row(
            0,
            sdk(
                json!({"type": "system", "subtype": "compact_boundary", "uuid": "cb",
            "compact_metadata": {"trigger": "manual"}}),
            ),
        ),
        // An ordinary tool result after the boundary ends the wait.
        row(
            1,
            tool_use("a1", "t1", "Read", json!({"file_path": "/w/a"})),
        ),
        row(2, tool_result("u1", "t1", json!("x"), false)),
        row(
            3,
            sdk(
                json!({"type": "user", "uuid": "u2", "parent_tool_use_id": null, "isSynthetic": true,
            "message": {"role": "user", "content": "This session is being continued from a previous conversation."}}),
            ),
        ),
    ];
    let items = items_from_events(&rows, "/w");
    assert!(matches!(
        &items[0],
        ChatItem::Compaction { summary: None, .. }
    ));

    let rows = vec![
        row(
            0,
            sdk(
                json!({"type": "system", "subtype": "compact_boundary", "uuid": "cb",
            "compact_metadata": {"trigger": "manual"}}),
            ),
        ),
        row(
            1,
            sdk(
                json!({"type": "user", "uuid": "u2", "parent_tool_use_id": null,
            "message": {"role": "user", "content": "Plain text the CLI echoed"}}),
            ),
        ),
        row(
            2,
            sdk(
                json!({"type": "user", "uuid": "u3", "parent_tool_use_id": null,
            "message": {"role": "user", "content": [{"type": "text",
                "text": "This session is being continued from a previous conversation. Summary."}]}}),
            ),
        ),
    ];
    let items = items_from_events(&rows, "/w");
    assert_eq!(items.len(), 1, "the summary is not a user item");
    assert!(
        matches!(&items[0], ChatItem::Compaction { summary: Some(s), .. } if s.ends_with("Summary."))
    );
}

#[test]
fn retries_model_changes_and_subagents() {
    let rows = vec![
        row(
            0,
            sdk(
                json!({"type": "assistant", "uuid": "a1", "parent_tool_use_id": null,
            "message": {"role": "assistant", "model": "claude-opus-4-5", "content": [{"type": "text", "text": "a"}]}}),
            ),
        ),
        // A subagent on another model is no model change.
        row(
            1,
            sdk(
                json!({"type": "assistant", "uuid": "a2", "parent_tool_use_id": "task",
            "message": {"role": "assistant", "model": "claude-haiku-4-5", "content": [{"type": "text", "text": "b"}]}}),
            ),
        ),
        row(
            2,
            sdk(json!({"type": "system", "subtype": "api_retry", "uuid": "r1", "attempt": 1})),
        ),
        row(
            3,
            sdk(
                json!({"type": "system", "subtype": "api_retry", "uuid": "r2", "attempt": 2, "max_retries": 3}),
            ),
        ),
    ];
    let items = items_from_events(&rows, "/w");
    assert_eq!(ids(&items), ["a1:0", "a2:0", "r1"]);
    assert!(
        matches!(&items[2], ChatItem::System { event: SystemEvent::ApiRetry, text, .. }
        if text == "Retrying (attempt 2 of 3)…")
    );
    assert_incremental_matches(&rows, "/w");

    let mut more = rows.clone();
    more.push(row(4, sdk(json!({"type": "assistant", "uuid": "a3", "parent_tool_use_id": null,
        "message": {"role": "assistant", "model": "claude-opus-4-5", "content": [{"type": "text", "text": "c"}]}}))));
    let items = items_from_events(&more, "/w");
    assert_eq!(ids(&items), ["a1:0", "a2:0", "r1", "a3:0"]);
    assert!(
        matches!(&items[2], ChatItem::System { text, .. } if text == "Retried the request 2 times")
    );
    assert_incremental_matches(&more, "/w");
}

#[test]
fn stored_system_messages() {
    for (m, stored) in [
        (
            json!({"type": "system", "subtype": "compact_boundary"}),
            true,
        ),
        (json!({"type": "system", "subtype": "api_retry"}), true),
        (json!({"type": "system", "subtype": "task_started"}), true),
        (
            json!({"type": "system", "subtype": "task_notification"}),
            true,
        ),
        (json!({"type": "system", "subtype": "multiplex"}), true),
        (
            json!({"type": "system", "subtype": "status", "status": "compacting"}),
            true,
        ),
        (
            json!({"type": "system", "subtype": "status", "status": null, "compact_result": "failed"}),
            true,
        ),
        (
            json!({"type": "system", "subtype": "status", "status": "requesting"}),
            false,
        ),
        (
            json!({"type": "system", "subtype": "status", "status": null}),
            false,
        ),
        (json!({"type": "system", "subtype": "init"}), false),
        (json!({"type": "system", "subtype": "task_progress"}), false),
        (json!({"type": "system"}), false),
        (json!({"type": "assistant", "subtype": "api_retry"}), false),
    ] {
        assert_eq!(stores_system_message(&m), stored, "{m}");
    }
}

#[test]
fn multiplex_messages_become_system_items() {
    let m = multiplex_system_message(
        "u1",
        SystemEvent::UsageLimit,
        "Usage limit reached · resets at 3:00 PM",
        Some(json!({"resetsAt": 1764700000000_i64})),
    );
    assert!(stores_system_message(&m));
    let items = items_from_events(&[row(0, sdk(m))], "/w");
    assert!(
        matches!(&items[..], [ChatItem::System { id, event: SystemEvent::UsageLimit, data: Some(d), .. }]
        if id == "u1" && d["resetsAt"] == 1764700000000_i64)
    );
    let bare = multiplex_system_message("u2", SystemEvent::Forked, "Forked", None);
    assert!(bare.get("data").is_none());
}

#[test]
fn model_names() {
    for (id, name) in [
        ("claude-opus-4-5-20251101", "Opus 4.5"),
        ("claude-sonnet-4-5", "Sonnet 4.5"),
        ("claude-haiku-5-5", "Haiku 5.5"),
        ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
        ("claude-opus-4-6[1m]", "Opus 4.6"),
        ("claude-opus-4", "Opus 4"),
        ("gpt-5", "gpt-5"),
        ("claude-scripted", "Scripted"),
        ("claude-x1-2", "claude-x1-2"),
    ] {
        assert_eq!(model_display_name(id), name, "{id}");
    }
}
