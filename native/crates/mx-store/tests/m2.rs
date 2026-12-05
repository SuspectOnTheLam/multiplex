//! M2 store additions: migration 0003, session effort, workspace pins and
//! PR summaries, internal settings keys, queue edits, item durations.

use mx_proto::{
    ChatItem, ChecksSummary, DiffStats, Effort, Mergeable, PermissionMode, PrState, PrSummary,
    SessionEvent, SettingsPatch, ToolStatus, TurnOutcome,
};
use mx_store::migrations::{self, LATEST_VERSION};
use mx_store::{
    NewQueuedMessage, NewRepo, NewSession, NewWorkspace, Queries, QueueState, SessionEventRow,
    SessionPatch, Store, StoreOptions, WorkspacePatch, items_from_events,
};
use rusqlite::Connection;
use serde_json::json;

fn options() -> StoreOptions {
    StoreOptions {
        readers: 2,
        default_settings: mx_store::default_settings("/Users/me"),
    }
}

/// The workspace and session ids (leaked: store closures are `'static`).
fn seed(store: &Store) -> (&'static str, &'static str) {
    store
        .write(|w| {
            let repo = w.create_repo(NewRepo {
                name: "app".into(),
                path: "/src/app".into(),
                default_branch: "main".into(),
                ..Default::default()
            })?;
            let ws = w.create_workspace(NewWorkspace {
                repo_id: repo.id.clone(),
                dir_name: "lisbon".into(),
                title: "T".into(),
                branch: "b".into(),
                target_branch: "main".into(),
                base_commit: "abc".into(),
                path: "/w/lisbon".into(),
                ..Default::default()
            })?;
            let s = w.create_session(NewSession {
                workspace_id: ws.id.clone(),
                title: "Chat".into(),
                permission_mode: PermissionMode::Default,
                model: Some("opus".into()),
                effort: Some(Effort::High),
                ..Default::default()
            })?;
            Ok((ws.id, s.id))
        })
        .map(|(w, s)| -> (&'static str, &'static str) { (w.leak(), s.leak()) })
        .unwrap()
}

fn summary(updated_at: i64) -> PrSummary {
    PrSummary {
        number: 7,
        url: "https://github.com/o/r/pull/7".into(),
        title: "Fix".into(),
        state: PrState::Open,
        checks: ChecksSummary::Pending,
        review_decision: None,
        mergeable: Mergeable::Unknown,
        updated_at,
        merge_queue: None,
    }
}

#[test]
fn migration_0003_keeps_m1_rows_and_goes_down_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    // An M1 database (schema 2) with data.
    {
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        assert_eq!(migrations::migrate_to(&mut conn, 2).unwrap(), vec![1, 2]);
        conn.execute_batch(
            "INSERT INTO repos (id, name, path, default_branch, created_at, updated_at, revision)
               VALUES ('r', 'app', '/src/app', 'main', 1, 1, 1);
             INSERT INTO workspaces (id, repo_id, number, dir_name, title, branch, target_branch,
               base_commit, path, state, port_base, created_at, updated_at, revision)
               VALUES ('w', 'r', 1, 'lisbon', 'T', 'b', 'main', 'abc', '/w', 'ready', 55000, 1, 1, 1);
             INSERT INTO sessions (id, workspace_id, title, status, permission_mode, created_at,
               updated_at, revision)
               VALUES ('s', 'w', 'Chat', 'idle', 'default', 1, 1, 1);
             UPDATE state_revision SET revision = 1;",
        )
        .unwrap();
    }
    let store = Store::open_with(&path, options()).unwrap();
    let state = store.read(|r| r.state_snapshot()).unwrap();
    assert_eq!(state.sessions[0].effort, None);
    assert_eq!(state.workspaces[0].pinned_at, None);
    assert_eq!(state.workspaces[0].pr, None);
    store
        .write(|w| {
            w.update_session(
                "s",
                SessionPatch {
                    effort: Some(Some(Effort::Max)),
                    ..Default::default()
                },
            )?;
            w.put_internal("cache.models", "[]")
        })
        .unwrap();
    drop(store);
    // Down to M1: the columns and internal keys go, the rows stay.
    let mut conn = Connection::open(&path).unwrap();
    assert_eq!(migrations::user_version(&conn).unwrap(), LATEST_VERSION);
    assert_eq!(migrations::migrate_to(&mut conn, 2).unwrap(), vec![5, 4, 3]);
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    let cache: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM settings WHERE key LIKE 'cache.%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cache, 0);
    assert!(
        conn.prepare("SELECT effort FROM sessions").is_err(),
        "the column is gone"
    );
    // A bad effort value is refused by the column check.
    drop(conn);
    let store = Store::open_with(&path, options()).unwrap();
    let bad = store.write(|w| {
        w.conn()
            .execute("UPDATE sessions SET effort = 'huge'", [])
            .map_err(mx_store::StoreError::from)
    });
    assert!(bad.is_err());
}

#[test]
fn session_effort_round_trips_and_clears() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path().join("db"), options()).unwrap();
    let (_w, sid) = seed(&store);
    let s = store.read(|r| r.get_session(sid)).unwrap();
    assert_eq!(s.effort, Some(Effort::High));
    let s = store
        .write(|w| {
            w.update_session(
                sid,
                SessionPatch {
                    effort: Some(Some(Effort::Xhigh)),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(s.effort, Some(Effort::Xhigh));
    // Other patches leave it alone.
    let s = store
        .write(|w| {
            w.update_session(
                sid,
                SessionPatch {
                    title: Some("x".into()),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(s.effort, Some(Effort::Xhigh));
    let s = store
        .write(|w| {
            w.update_session(
                sid,
                SessionPatch {
                    effort: Some(None),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(s.effort, None);
}

#[test]
fn workspace_pins_and_pr_summaries() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path().join("db"), options()).unwrap();
    let (wid, _s) = seed(&store);
    let rev0 = store.read(|r| r.current_revision()).unwrap();
    let ws = store
        .write(|w| {
            w.update_workspace(
                wid,
                WorkspacePatch {
                    pinned_at: Some(Some(42)),
                    pr: Some(Some(summary(5))),
                    pr_url: Some(Some("https://github.com/o/r/pull/7".into())),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(ws.pinned_at, Some(42));
    assert_eq!(ws.pr, Some(summary(5)));
    assert!(ws.revision > rev0, "a pin is a state change");
    let changes = store.read(|r| r.changes_since(rev0)).unwrap();
    assert_eq!(changes.workspaces[0].pr, Some(summary(5)));
    // Unrelated patches keep both; explicit None clears them.
    let ws = store
        .write(|w| {
            w.update_workspace(
                wid,
                WorkspacePatch {
                    title: Some("Renamed".into()),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!((ws.pinned_at, ws.pr.is_some()), (Some(42), true));
    let ws = store
        .write(|w| {
            w.update_workspace(
                wid,
                WorkspacePatch {
                    pinned_at: Some(None),
                    pr: Some(None),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!((ws.pinned_at, ws.pr), (None, None));
    // A summary that no longer decodes is dropped, not fatal.
    store
        .write(|w| {
            w.conn()
                .execute("UPDATE workspaces SET pr_summary = '{\"bad\":1}'", [])
                .map_err(mx_store::StoreError::from)
        })
        .unwrap();
    assert_eq!(store.read(|r| r.get_workspace(wid)).unwrap().pr, None);
}

#[test]
fn m2_settings_defaults_and_internal_keys() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path().join("db"), options()).unwrap();
    let s = store.read(|r| r.get_settings()).unwrap();
    assert_eq!(s.default_effort, None);
    assert!(s.notify_on_needs_input && s.notify_on_error);
    assert_eq!(s.notification_sound, "default");

    let s = store
        .write(|w| {
            w.update_settings(&SettingsPatch {
                default_effort: Some(Some(Effort::Low)),
                notify_on_error: Some(false),
                notification_sound: Some("Glass".into()),
                ..Default::default()
            })
        })
        .unwrap();
    assert_eq!(s.default_effort, Some(Effort::Low));
    assert!(!s.notify_on_error);
    assert_eq!(s.notification_sound, "Glass");
    let s = store
        .write(|w| {
            w.update_settings(&SettingsPatch {
                default_effort: Some(None),
                ..Default::default()
            })
        })
        .unwrap();
    assert_eq!(s.default_effort, None, "null clears it");
    assert_eq!(s.notification_sound, "Glass");

    // Internal keys never bump the revision nor show in settings.
    let rev = store.read(|r| r.current_revision()).unwrap();
    store
        .write(|w| w.put_internal("cache.models", r#"{"models":[]}"#))
        .unwrap();
    assert_eq!(store.read(|r| r.current_revision()).unwrap(), rev);
    let changes = store.read(|r| r.changes_since(rev)).unwrap();
    assert!(changes.settings.is_none(), "{changes:?}");
    assert_eq!(
        store.read(|r| r.get_internal("cache.models")).unwrap(),
        Some(r#"{"models":[]}"#.to_owned())
    );
    let v = serde_json::to_value(store.read(|r| r.get_settings()).unwrap()).unwrap();
    assert!(v.get("cache.models").is_none());
    // Only cache.* keys are internal.
    assert!(
        store
            .write(|w| w.put_internal("defaultModel", "\"x\""))
            .is_err()
    );
    store.write(|w| w.delete_internal("cache.models")).unwrap();
    assert_eq!(
        store.read(|r| r.get_internal("cache.models")).unwrap(),
        None
    );
}

#[test]
fn queued_text_edits_and_promotion() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path().join("db"), options()).unwrap();
    let (_w, sid) = seed(&store);
    let enqueue = |text: &str| {
        let sid = sid.to_owned();
        let text = text.to_owned();
        store
            .write(move |w| {
                Ok(w.enqueue(NewQueuedMessage {
                    session_id: sid,
                    text,
                    ..Default::default()
                })?
                .0)
            })
            .unwrap()
    };
    let a = enqueue("first");
    let b = enqueue("second");
    let c = enqueue("third");
    let b_id: &'static str = b.id.clone().leak();
    let c_id: &'static str = c.id.clone().leak();
    let edited = store
        .write(|w| w.update_queued_text(sid, b_id, "second, edited"))
        .unwrap();
    assert_eq!(edited.text, "second, edited");
    assert!(edited.updated_at >= b.updated_at);
    // Not this session's message.
    assert!(
        store
            .write(|w| w.update_queued_text("other", b_id, "x"))
            .is_err()
    );
    // Promote the third to the front.
    store.write(|w| w.move_queued_to_front(sid, c_id)).unwrap();
    let order: Vec<String> = store
        .read(|r| r.list_queue(sid))
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(order, vec![c.id.clone(), a.id.clone(), b.id.clone()]);
    // Front already: no change.
    store.write(|w| w.move_queued_to_front(sid, c_id)).unwrap();
    // Once sending, it can no longer be edited.
    let claimed = store.write(|w| w.claim_next_queued(sid)).unwrap().unwrap();
    assert_eq!(claimed.id, c.id);
    assert_eq!(claimed.state, QueueState::Sending);
    let e = store
        .write(|w| w.update_queued_text(sid, c_id, "late"))
        .unwrap_err();
    assert!(matches!(e, mx_store::StoreError::InvalidState(_)), "{e}");
    assert!(store.write(|w| w.move_queued_to_front(sid, c_id)).is_err());
}

fn row(i: u64, ts: i64, event: SessionEvent) -> SessionEventRow {
    SessionEventRow::new("s1", i, format!("e{i}"), ts, event)
}

fn sdk(v: serde_json::Value) -> SessionEvent {
    SessionEvent::Sdk { message: v }
}

#[test]
fn durations_truncation_and_full_tool_output() {
    let long = "x".repeat(9000);
    let rows = vec![
        row(
            0,
            1000,
            SessionEvent::TurnStarted {
                turn_id: "t1".into(),
                start_checkpoint: String::new(),
                message_ids: vec![],
            },
        ),
        row(
            1,
            1000,
            sdk(
                json!({"type":"assistant","uuid":"u1","parent_tool_use_id":null,
            "message":{"content":[{"type":"thinking","thinking":"hmm"}]}}),
            ),
        ),
        // A subagent message does not end the main agent's thinking.
        row(
            2,
            1500,
            sdk(
                json!({"type":"assistant","uuid":"u2","parent_tool_use_id":"toolu_task",
            "message":{"content":[{"type":"thinking","thinking":"sub"}]}}),
            ),
        ),
        row(
            3,
            3000,
            sdk(
                json!({"type":"assistant","uuid":"u3","parent_tool_use_id":null,
            "message":{"content":[{"type":"tool_use","id":"toolu_b","name":"Bash","input":{"command":"ls"}}]}}),
            ),
        ),
        row(
            4,
            7000,
            sdk(json!({"type":"user","uuid":"u4","parent_tool_use_id":null,
            "message":{"content":[{"type":"tool_result","tool_use_id":"toolu_b","content":[
                {"type":"text","text":long},{"type":"image","source":{}},{"type":"text","text":"tail"}]}]}})),
        ),
        row(
            5,
            8000,
            sdk(
                json!({"type":"assistant","uuid":"u5","parent_tool_use_id":null,
            "message":{"content":[{"type":"tool_use","id":"toolu_r","name":"Read","input":{"file_path":"a"}}]}}),
            ),
        ),
        row(
            6,
            9000,
            SessionEvent::TurnEnded {
                turn_id: "t1".into(),
                outcome: TurnOutcome::Interrupted,
                end_checkpoint: String::new(),
                stats: DiffStats::default(),
                duration_ms: 8000,
                cost_usd: None,
                error: None,
                files: None,
                files_truncated: false,
            },
        ),
    ];
    let items = items_from_events(&rows, "/w");
    let get = |id: &str| items.iter().find(|i| i.id() == id).unwrap().clone();
    match get("u1:0") {
        ChatItem::Thinking { duration_ms, .. } => assert_eq!(duration_ms, Some(2000)),
        other => panic!("{other:?}"),
    }
    // The subagent's thinking ends with the turn (no later subagent message).
    match get("u2:0") {
        ChatItem::Thinking { duration_ms, .. } => assert_eq!(duration_ms, Some(7500)),
        other => panic!("{other:?}"),
    }
    match get("toolu_b") {
        ChatItem::Tool {
            duration_ms,
            output_truncated,
            output,
            status,
            ..
        } => {
            assert_eq!(status, ToolStatus::Done);
            assert_eq!(duration_ms, Some(4000));
            assert!(output_truncated);
            assert_eq!(output.unwrap().chars().count(), 8000);
        }
        other => panic!("{other:?}"),
    }
    // Still running at an interrupted turn end: error, timed to the end.
    match get("toolu_r") {
        ChatItem::Tool {
            duration_ms,
            status,
            output_truncated,
            ..
        } => {
            assert_eq!(status, ToolStatus::Error);
            assert_eq!(duration_ms, Some(1000));
            assert!(!output_truncated);
        }
        other => panic!("{other:?}"),
    }
    // While still streaming, a thinking item has no duration.
    let partial = items_from_events(&rows[..2], "/w");
    assert!(matches!(
        &partial[0],
        ChatItem::Thinking {
            duration_ms: None,
            ..
        }
    ));
    // The full output: text blocks joined, the image left out.
    let full = mx_store::items::tool_output(&rows, "toolu_b").unwrap();
    assert_eq!(full, format!("{long}\ntail"));
    assert_eq!(mx_store::items::tool_output(&rows, "toolu_r"), None);
    // Through the store too.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path().join("db"), options()).unwrap();
    let (_w, sid) = seed(&store);
    let rows2 = rows.clone();
    store
        .write(move |w| {
            for r in &rows2 {
                w.append_event(sid, &r.event_id, &r.event, r.ts)?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(
        store.read(|r| r.tool_output(sid, "toolu_b")).unwrap(),
        Some(format!("{long}\ntail"))
    );
}
