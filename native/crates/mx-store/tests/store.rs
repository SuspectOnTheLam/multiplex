//! Store behaviour against a real SQLite file.

use std::sync::Arc;

use mx_proto::{
    Account, Decision, DiffStats, ErrorReason, EventBody, FollowUpBehavior, Interaction,
    InteractionResolution, InteractionStatus, NoticeLevel, PermissionMode, RepoSettingsPatch,
    ResolvedBy, SessionEvent, SessionStatus, SettingsPatch, WorkspaceFailure, WorkspaceState,
    port_base, repo_key,
};
use mx_store::migrations::{self, LATEST_VERSION};
use mx_store::{
    CheckpointPhase, ItemsBuilder, NewCheckpoint, NewQueuedMessage, NewRepo, NewSession,
    NewWorkspace, Queries, QueueState, RepoUpdate, SessionPatch, Store, StoreError, StoreOptions,
    WorkspacePatch,
};
use rusqlite::Connection;
use serde_json::json;

fn options() -> StoreOptions {
    StoreOptions {
        readers: 3,
        default_settings: mx_store::default_settings("/Users/me"),
    }
}

fn open() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path().join("data/multiplex.db"), options()).unwrap();
    (dir, store)
}

fn new_repo(path: &str) -> NewRepo {
    NewRepo {
        name: "app".into(),
        path: path.into(),
        default_branch: "main".into(),
        remote_url: Some("git@github.com:Acme/App.git".into()),
        ..Default::default()
    }
}

fn new_ws(repo_id: &str, dir: &str) -> NewWorkspace {
    NewWorkspace {
        repo_id: repo_id.into(),
        dir_name: dir.into(),
        title: format!("Task {dir}"),
        branch: format!("b/{dir}"),
        target_branch: "main".into(),
        base_commit: "deadbeef".into(),
        path: format!("/Users/me/multiplex/workspaces/app/{dir}"),
        ..Default::default()
    }
}

/// repo + workspace + session; returns their ids.
fn seed(store: &Store) -> (String, String, String) {
    store
        .write(|w| {
            let repo = w.create_repo(new_repo("/src/app"))?;
            let ws = w.create_workspace(new_ws(&repo.id, "lisbon"))?;
            let s = w.create_session(NewSession {
                workspace_id: ws.id.clone(),
                title: "Chat".into(),
                permission_mode: PermissionMode::AcceptEdits,
                model: Some("claude-haiku-5-5".into()),
                ..Default::default()
            })?;
            Ok((repo.id, ws.id, s.id))
        })
        .unwrap()
}

// ---------------------------------------------------------------------------
// Opening, pragmas, migrations

#[test]
fn pragmas_are_applied() {
    let (_dir, store) = open();
    let (mode, sync, fk, busy, limit) = store
        .write(|w| {
            let c = w.conn();
            let q = |name: &str| -> rusqlite::Result<String> {
                c.pragma_query_value(None, name, |r| {
                    Ok(r.get_ref(0)?
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|_| {
                            r.get::<_, i64>(0)
                                .map(|v| v.to_string())
                                .unwrap_or_default()
                        }))
                })
            };
            Ok((
                q("journal_mode")?,
                q("synchronous")?,
                q("foreign_keys")?,
                q("busy_timeout")?,
                q("journal_size_limit")?,
            ))
        })
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(sync, "1", "NORMAL");
    assert_eq!(fk, "1");
    assert_eq!(busy, "5000");
    assert_eq!(limit, "67108864");
    // Readers are query-only.
    let (query_only, fk) = store
        .read(|r| {
            let qo: i64 = r
                .conn()
                .pragma_query_value(None, "query_only", |x| x.get(0))?;
            let fk: i64 = r
                .conn()
                .pragma_query_value(None, "foreign_keys", |x| x.get(0))?;
            Ok((qo, fk))
        })
        .unwrap();
    assert_eq!((query_only, fk), (1, 1));
    let err = store
        .read(|r| {
            r.conn()
                .execute("INSERT INTO settings VALUES ('x', '1', 1)", [])?;
            Ok(())
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::Sqlite(_)), "{err}");
}

#[test]
fn migrations_up_and_down_on_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    {
        let store = Store::open_with(&path, options()).unwrap();
        seed(&store);
    }
    let mut conn = Connection::open(&path).unwrap();
    assert_eq!(migrations::user_version(&conn).unwrap(), LATEST_VERSION);
    let tables = |c: &Connection| -> Vec<String> {
        let mut st = c
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    assert!(tables(&conn).contains(&"session_events".to_owned()));
    // Down one step: the runtime tables go, the core ones (and data) stay.
    assert_eq!(
        migrations::migrate_to(&mut conn, 1).unwrap(),
        vec![5, 4, 3, 2]
    );
    assert_eq!(migrations::user_version(&conn).unwrap(), 1);
    let t = tables(&conn);
    assert!(!t.contains(&"session_events".to_owned()));
    assert!(!t.contains(&"message_queue".to_owned()));
    assert!(t.contains(&"sessions".to_owned()));
    let repos: i64 = conn
        .query_row("SELECT COUNT(*) FROM repos", [], |r| r.get(0))
        .unwrap();
    assert_eq!(repos, 1);
    // All the way down.
    assert_eq!(migrations::migrate_to(&mut conn, 0).unwrap(), vec![1]);
    assert!(tables(&conn).is_empty());
    // And back up through the store.
    drop(conn);
    let store = Store::open_with(&path, options()).unwrap();
    assert_eq!(store.read(|r| r.list_repos()).unwrap().len(), 0);
    assert_eq!(store.read(|r| r.current_revision()).unwrap(), 0);
    // Asking for an unknown version fails.
    let mut conn = Connection::open(&path).unwrap();
    assert!(migrations::migrate_to(&mut conn, LATEST_VERSION + 1).is_err());
}

#[test]
fn refuses_a_newer_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE future (x); PRAGMA user_version = 99;")
            .unwrap();
    }
    let err = Store::open_with(&path, options()).unwrap_err();
    match err {
        StoreError::DbTooNew { found, supported } => {
            assert_eq!(found, 99);
            assert_eq!(supported, LATEST_VERSION);
        }
        other => panic!("{other}"),
    }
    // Nothing was touched.
    let conn = Connection::open(&path).unwrap();
    assert_eq!(migrations::user_version(&conn).unwrap(), 99);
    let mode: String = conn
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
}

// ---------------------------------------------------------------------------
// Settings

#[test]
fn settings_defaults_update_and_account() {
    let (_dir, store) = open();
    let s = store.read(|r| r.get_settings()).unwrap();
    assert_eq!(s, mx_store::default_settings("/Users/me"));
    assert_eq!(s.workspaces_root, "/Users/me/multiplex/workspaces");
    assert!(s.notify_on_finish);
    assert!(!s.remote_control_enabled);
    assert_eq!(s.follow_up_behavior, FollowUpBehavior::Steer);

    let s = store
        .write(|w| {
            w.update_settings(&SettingsPatch {
                follow_up_behavior: Some(FollowUpBehavior::Queue),
                default_model: Some("claude-haiku-5-5".into()),
                ..Default::default()
            })
        })
        .unwrap();
    assert_eq!(s.follow_up_behavior, FollowUpBehavior::Queue);
    assert_eq!(s.default_model, "claude-haiku-5-5");
    assert_eq!(s.workspaces_root, "/Users/me/multiplex/workspaces");

    // An empty patch does not bump the revision.
    let before = store.read(|r| r.current_revision()).unwrap();
    store
        .write(|w| w.update_settings(&SettingsPatch::default()))
        .unwrap();
    assert_eq!(store.read(|r| r.current_revision()).unwrap(), before);

    let account = Account {
        user_id: "u1".into(),
        login: "wilson".into(),
        avatar_url: None,
    };
    let acc = account.clone();
    let s = store.write(move |w| w.set_account(Some(&acc))).unwrap();
    assert_eq!(s.account, Some(account));
    let s = store.write(|w| w.set_account(None)).unwrap();
    assert_eq!(s.account, None);

    // A corrupt stored value falls back to the default for that key only.
    store
        .write(|w| {
            w.conn().execute(
                "UPDATE settings SET value = '\"sideways\"' WHERE key = 'followUpBehavior'",
                [],
            )?;
            w.conn().execute(
                "INSERT INTO settings (key, value, revision) VALUES ('notifyOnFinish', 'not json', 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let s = store.read(|r| r.get_settings()).unwrap();
    assert_eq!(s.follow_up_behavior, FollowUpBehavior::Steer);
    assert!(s.notify_on_finish);
    assert_eq!(s.default_model, "claude-haiku-5-5");
}

// ---------------------------------------------------------------------------
// Repos, workspaces, sessions

#[test]
fn repo_crud_and_settings() {
    let (_dir, store) = open();
    let repo = store
        .write(|w| w.create_repo(new_repo("/src/app")))
        .unwrap();
    assert_eq!(repo.settings, Default::default());
    assert_eq!(repo.created_at, repo.updated_at);

    let err = store
        .write(|w| w.create_repo(new_repo("/src/app")))
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err}");

    let id = repo.id.clone();
    let updated = store
        .write(move |w| {
            w.update_repo(
                &id,
                RepoUpdate {
                    default_branch: Some("develop".into()),
                    settings: Some(RepoSettingsPatch {
                        setup_script: Some("npm ci".into()),
                        files_to_copy: Some(vec![".env".into(), "config/*.local".into()]),
                        delete_branch_on_archive: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(updated.default_branch, "develop");
    assert_eq!(updated.settings.setup_script, "npm ci");
    assert_eq!(updated.settings.files_to_copy.len(), 2);
    assert!(updated.settings.delete_branch_on_archive);
    assert_eq!(updated.settings.run_script, "");

    let found = store
        .read(|r| r.find_repo_by_path("/src/app"))
        .unwrap()
        .unwrap();
    assert_eq!(found, updated);
    assert!(store.read(|r| r.find_repo("missing")).unwrap().is_none());
    let err = store.read(|r| r.get_repo("missing")).unwrap_err();
    assert!(err.is_not_found());
    assert_eq!(err.reason(), ErrorReason::NotFound);
}

#[test]
fn workspace_numbers_ports_and_patches() {
    let (_dir, store) = open();
    let repo = store
        .write(|w| w.create_repo(new_repo("/src/app")))
        .unwrap();
    let key = repo_key(repo.remote_url.as_deref(), &repo.name);
    assert_eq!(key, "acme/app");
    let rid = repo.id.clone();
    let (a, b) = store
        .write(move |w| {
            Ok((
                w.create_workspace(new_ws(&rid, "lisbon"))?,
                w.create_workspace(new_ws(&rid, "porto"))?,
            ))
        })
        .unwrap();
    assert_eq!((a.number, b.number), (1, 2));
    assert_eq!(a.port_base, port_base(1, &key));
    assert_eq!(b.port_base, port_base(2, &key));
    assert_eq!(a.state, WorkspaceState::Initializing);

    // Duplicate dir name in the same repo.
    let rid = repo.id.clone();
    let err = store
        .write(move |w| w.create_workspace(new_ws(&rid, "lisbon")))
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err}");

    // Numbers are never reused, even after a delete.
    let bid = b.id.clone();
    store.write(move |w| w.delete_workspace(&bid)).unwrap();
    let rid = repo.id.clone();
    let c = store
        .write(move |w| w.create_workspace(new_ws(&rid, "porto-v2")))
        .unwrap();
    assert_eq!(c.number, 3);

    let aid = a.id.clone();
    let failed = store
        .write(move |w| {
            w.update_workspace(
                &aid,
                WorkspacePatch {
                    state: Some(WorkspaceState::Failed),
                    failure: Some(Some(WorkspaceFailure {
                        phase: "setup".into(),
                        code: "SETUP_SCRIPT_FAILED".into(),
                        message: "exit 1".into(),
                    })),
                    stats: Some(Some(DiffStats {
                        files: 2,
                        additions: 5,
                        deletions: 1,
                    })),
                    lifecycle_step: Some(Some("setup".into())),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(failed.state, WorkspaceState::Failed);
    assert_eq!(failed.failure.as_ref().unwrap().code, "SETUP_SCRIPT_FAILED");
    assert_eq!(failed.stats.unwrap().additions, 5);
    assert!(failed.revision > a.revision);

    let aid = a.id.clone();
    let rec = store
        .write(move |w| {
            w.update_workspace(
                &aid,
                WorkspacePatch {
                    state: Some(WorkspaceState::Archived),
                    failure: Some(None),
                    pr_url: Some(Some("https://github.com/acme/app/pull/1".into())),
                    ..Default::default()
                },
            )?;
            w.get_workspace_record(&aid)
        })
        .unwrap();
    assert_eq!(rec.workspace.state, WorkspaceState::Archived);
    assert!(rec.workspace.failure.is_none());
    assert_eq!(rec.lifecycle_step.as_deref(), Some("setup"));
    let archived_at = rec.archived_at.expect("archived_at stamped");
    let old = store
        .read(move |r| r.list_workspaces_archived_before(archived_at + 1))
        .unwrap();
    assert_eq!(old.len(), 1);
    assert!(
        store
            .read(move |r| r.list_workspaces_archived_before(archived_at))
            .unwrap()
            .is_empty()
    );
    // Restoring clears archived_at.
    let aid = a.id.clone();
    let rec = store
        .write(move |w| {
            w.update_workspace(
                &aid,
                WorkspacePatch {
                    state: Some(WorkspaceState::Ready),
                    ..Default::default()
                },
            )?;
            w.get_workspace_record(&aid)
        })
        .unwrap();
    assert_eq!(rec.archived_at, None);
    let rid = repo.id.clone();
    assert_eq!(
        store
            .read(move |r| r.list_workspaces(Some(&rid)))
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn session_crud() {
    let (_dir, store) = open();
    let (_repo, ws, sid) = seed(&store);
    let s = store
        .read({
            let sid = sid.clone();
            move |r| r.get_session(&sid)
        })
        .unwrap();
    assert_eq!(s.status, SessionStatus::Idle);
    assert_eq!(s.permission_mode, PermissionMode::AcceptEdits);
    assert_eq!(s.cost_usd, 0.0);
    assert_eq!(s.queued_count, 0);

    let id = sid.clone();
    let s = store
        .write(move |w| {
            w.update_session(
                &id,
                SessionPatch {
                    status: Some(SessionStatus::Working),
                    sdk_session_id: Some(Some("sdk-1".into())),
                    cost_usd: Some(0.25),
                    context_tokens: Some(Some(12_000)),
                    context_window: Some(Some(200_000)),
                    resume_at: Some(Some("a6".into())),
                    queue_paused: Some(true),
                    model: Some(None),
                    ..Default::default()
                },
            )?;
            w.get_session_record(&id)
        })
        .unwrap();
    assert_eq!(s.session.status, SessionStatus::Working);
    assert_eq!(s.session.sdk_session_id.as_deref(), Some("sdk-1"));
    assert_eq!(s.session.context_window, Some(200_000));
    assert_eq!(s.session.model, None);
    assert_eq!(s.resume_at.as_deref(), Some("a6"));
    assert!(s.queue_paused);

    // Make it active, then delete it: the workspace forgets it.
    let (w2, id) = (ws.clone(), sid.clone());
    store
        .write(move |w| {
            w.update_workspace(
                &w2,
                WorkspacePatch {
                    active_session_id: Some(Some(id.clone())),
                    ..Default::default()
                },
            )?;
            w.delete_session(&id)
        })
        .unwrap();
    let w2 = ws.clone();
    let workspace = store.read(move |r| r.get_workspace(&w2)).unwrap();
    assert_eq!(workspace.active_session_id, None);
    let err = store
        .write(|w| {
            w.create_session(NewSession {
                workspace_id: "missing".into(),
                ..Default::default()
            })
        })
        .unwrap_err();
    assert!(err.is_not_found());
}

// ---------------------------------------------------------------------------
// Revision, tombstones, deltas

#[test]
fn revisions_and_tombstones() {
    let (_dir, store) = open();
    assert_eq!(store.read(|r| r.current_revision()).unwrap(), 0);
    let (repo, ws, sid) = seed(&store);
    // One transaction = one revision.
    let r1 = store.read(|r| r.current_revision()).unwrap();
    assert_eq!(r1, 1);
    let all = store.read(|r| r.changes_since(0)).unwrap();
    assert_eq!(all.revision, 1);
    assert_eq!(
        (all.repos.len(), all.workspaces.len(), all.sessions.len()),
        (1, 1, 1)
    );
    assert!(all.settings.is_none(), "settings were never written");
    assert!(store.read(move |r| r.changes_since(r1)).unwrap().is_empty());

    // A session update shows up alone.
    let id = sid.clone();
    store
        .write(move |w| {
            w.update_session(
                &id,
                SessionPatch {
                    title: Some("Renamed".into()),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    let d = store.read(move |r| r.changes_since(r1)).unwrap();
    assert_eq!(d.revision, 2);
    assert!(d.repos.is_empty() && d.workspaces.is_empty());
    assert_eq!(d.sessions[0].title, "Renamed");

    // Settings changes show up as the full settings.
    store
        .write(|w| {
            w.update_settings(&SettingsPatch {
                notify_on_finish: Some(false),
                ..Default::default()
            })
        })
        .unwrap();
    let d = store.read(|r| r.changes_since(2)).unwrap();
    assert!(!d.settings.unwrap().notify_on_finish);

    // Removing a repo with an unarchived workspace is refused.
    let rid = repo.clone();
    let err = store.write(move |w| w.delete_repo(&rid)).unwrap_err();
    assert_eq!(err.reason(), ErrorReason::InvalidState);

    let (rid, wid) = (repo.clone(), ws.clone());
    store
        .write(move |w| {
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    state: Some(WorkspaceState::Archived),
                    ..Default::default()
                },
            )?;
            w.delete_repo(&rid)
        })
        .unwrap();
    let d = store.read(|r| r.changes_since(3)).unwrap();
    assert_eq!(d.revision, 4);
    assert_eq!(d.deleted_repo_ids, vec![repo.clone()]);
    assert_eq!(d.deleted_workspace_ids, vec![ws.clone()]);
    assert_eq!(d.deleted_session_ids, vec![sid.clone()]);
    // The workspace's update and deletion share the revision; it is gone.
    assert!(d.workspaces.is_empty());
    let sid2 = sid.clone();
    assert!(
        store
            .read(move |r| r.find_session(&sid2))
            .unwrap()
            .is_none()
    );
    // Cascade removed the children rows.
    let events: i64 = store
        .read(|r| {
            Ok(r.conn()
                .query_row("SELECT COUNT(*) FROM repo_settings", [], |x| x.get(0))?)
        })
        .unwrap();
    assert_eq!(events, 0);

    let bodies = d.to_event_bodies();
    assert_eq!(bodies.len(), 1);
    match &bodies[0] {
        EventBody::Delete {
            revision,
            repo_ids,
            workspace_ids,
            session_ids,
            ..
        } => {
            assert_eq!(*revision, 4);
            assert_eq!(repo_ids.as_deref(), Some(&[repo.clone()][..]));
            assert_eq!(workspace_ids.as_deref(), Some(&[ws.clone()][..]));
            assert_eq!(session_ids.as_deref(), Some(&[sid.clone()][..]));
        }
        other => panic!("{other:?}"),
    }
    let up = store
        .read(|r| r.changes_since(0))
        .unwrap()
        .to_event_bodies();
    assert!(matches!(
        &up[0],
        EventBody::Upsert {
            repos: None,
            settings: Some(_),
            ..
        }
    ));

    // Pruning tombstones.
    assert_eq!(store.write(|w| w.prune_tombstones(4)).unwrap(), 3);
    assert!(
        store
            .read(|r| r.changes_since(3))
            .unwrap()
            .deleted_repo_ids
            .is_empty()
    );

    // Snapshot.
    let snap = store.read(|r| r.state_snapshot()).unwrap();
    assert_eq!(snap.revision, 4);
    assert!(snap.repos.is_empty());
    assert!(!snap.settings.notify_on_finish);
}

#[test]
fn failed_or_panicking_writes_roll_back() {
    let (_dir, store) = open();
    let err = store
        .write(|w| {
            w.create_repo(new_repo("/src/a"))?;
            Err::<(), _>(StoreError::InvalidState("nope".into()))
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::InvalidState(_)));
    let err = store
        .write(|w| -> mx_store::Result<()> {
            w.create_repo(new_repo("/src/b"))?;
            panic!("boom");
        })
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::Panicked(m) if m == "boom"),
        "{err}"
    );
    assert!(store.read(|r| r.list_repos()).unwrap().is_empty());
    assert_eq!(store.read(|r| r.current_revision()).unwrap(), 0);
    // The writer survives.
    store.write(|w| w.create_repo(new_repo("/src/c"))).unwrap();
    assert_eq!(store.read(|r| r.list_repos()).unwrap().len(), 1);
}

#[test]
fn nested_write_is_refused() {
    let (_dir, store) = open();
    let inner = store.clone();
    let err = store.write(move |_w| inner.write(|_| Ok(()))).unwrap_err();
    assert!(matches!(err, StoreError::NestedWrite), "{err}");
}

// ---------------------------------------------------------------------------
// Session events

#[test]
fn idempotent_appends_and_reverts() {
    let (_dir, store) = open();
    let (_r, ws, sid) = seed(&store);
    let sid2 = store
        .write(move |w| {
            Ok(w.create_session(NewSession {
                workspace_id: ws,
                title: "Second".into(),
                ..Default::default()
            })?
            .id)
        })
        .unwrap();
    let notice = SessionEvent::Notice {
        level: NoticeLevel::Info,
        title: "hello".into(),
        text: None,
    };
    let (s, n) = (sid.clone(), notice.clone());
    let (first, dup, other) = store
        .write(move |w| {
            let first = w.append_event(&s, "e1", &n, 10)?;
            let dup = w.append_event(&s, "e1", &n, 11)?;
            let other = w.append_event(&sid2, "e1", &n, 12)?;
            Ok((first, dup, other))
        })
        .unwrap();
    assert_eq!(first.unwrap().idx, 0);
    assert!(dup.is_none(), "same event id is ignored");
    assert_eq!(other.unwrap().idx, 0, "idx is per session");

    let s = sid.clone();
    store
        .write(move |w| {
            w.append_event(
                &s,
                "e2",
                &SessionEvent::TurnStarted {
                    turn_id: "t1".into(),
                    start_checkpoint: "c1".into(),
                    message_ids: Vec::new(),
                },
                20,
            )?;
            for (i, uuid, parent) in [(3, "a1", None), (4, "sub", Some("toolu_x")), (5, "a2", None)] {
                w.append_event(
                    &s,
                    &format!("e{i}"),
                    &SessionEvent::Sdk {
                        message: json!({"type": "assistant", "uuid": uuid, "parent_tool_use_id": parent,
                                        "message": {"role": "assistant", "content": []}}),
                    },
                    20 + i,
                )?;
            }
            w.append_new_event(&s, &SessionEvent::Rollback { to_turn_id: "zz".into(), restored_files: false })?;
            Ok(())
        })
        .unwrap();
    let s = sid.clone();
    let rows = store.read(move |r| r.list_events(&s, false)).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.idx).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5]
    );
    assert_eq!(rows[0].event, notice);
    assert_eq!(rows[0].ts, 10, "the duplicate did not overwrite");
    let s = sid.clone();
    assert_eq!(
        store
            .read(move |r| r.last_assistant_uuid(&s))
            .unwrap()
            .as_deref(),
        Some("a2")
    );

    let s = sid.clone();
    let from = store.write(move |w| w.revert_turn(&s, "t1", 99)).unwrap();
    assert_eq!(from, 1);
    let s = sid.clone();
    let (live, all, after, last, turn) = store
        .read(move |r| {
            Ok((
                r.list_events(&s, false)?,
                r.list_events(&s, true)?,
                r.events_after(&s, 0)?,
                r.last_assistant_uuid(&s)?,
                r.find_turn_start(&s, "t1")?,
            ))
        })
        .unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(all.len(), 6);
    assert_eq!(all[3].reverted_at, Some(99));
    assert!(after.is_empty());
    assert_eq!(last, None);
    assert_eq!(turn, None);
    let s = sid.clone();
    let err = store
        .write(move |w| w.revert_turn(&s, "t1", 100))
        .unwrap_err();
    assert!(err.is_not_found());
    let s = sid.clone();
    assert!(
        store
            .read(move |r| r.get_event(&s, "e1"))
            .unwrap()
            .is_some()
    );

    let err = store
        .write(|w| {
            w.append_event(
                "missing",
                "e1",
                &SessionEvent::Rollback {
                    to_turn_id: "t".into(),
                    restored_files: false,
                },
                1,
            )
        })
        .unwrap_err();
    assert!(err.is_not_found(), "{err}");
}

// ---------------------------------------------------------------------------
// Queue

#[test]
fn queue_ordering_and_states() {
    let (_dir, store) = open();
    let (_r, _w, sid) = seed(&store);
    let s = sid.clone();
    let ids = store
        .write(move |w| {
            let mut ids = Vec::new();
            for (i, text) in ["one", "two", "three"].iter().enumerate() {
                let (m, inserted) = w.enqueue(NewQueuedMessage {
                    session_id: s.clone(),
                    text: (*text).into(),
                    attachments: if i == 1 { vec!["a.png".into()] } else { vec![] },
                    client_message_id: Some(format!("c{i}")),
                    ..Default::default()
                })?;
                assert!(inserted);
                ids.push(m.id);
            }
            Ok(ids)
        })
        .unwrap();
    // Idempotent on clientMessageId.
    let s = sid.clone();
    let (again, inserted) = store
        .write(move |w| {
            w.enqueue(NewQueuedMessage {
                session_id: s,
                text: "two (retry)".into(),
                client_message_id: Some("c1".into()),
                ..Default::default()
            })
        })
        .unwrap();
    assert!(!inserted);
    assert_eq!(again.id, ids[1]);
    assert_eq!(again.text, "two");
    assert_eq!(again.attachments, vec!["a.png".to_owned()]);

    let s = sid.clone();
    let (positions, session, rev) = store
        .read(move |r| {
            Ok((
                r.queue_positions(&s)?,
                r.get_session(&s)?,
                r.current_revision()?,
            ))
        })
        .unwrap();
    assert_eq!(
        positions
            .iter()
            .map(|p| (p.id.clone(), p.position))
            .collect::<Vec<_>>(),
        vec![
            (ids[0].clone(), 1),
            (ids[1].clone(), 2),
            (ids[2].clone(), 3)
        ]
    );
    assert_eq!(session.queued_count, 3);

    // Cancel the middle one: positions close up, queuedCount drops, the
    // session's revision moves.
    let (s, m) = (sid.clone(), ids[1].clone());
    store.write(move |w| w.cancel_queued(&s, &m)).unwrap();
    let s = sid.clone();
    let (positions, changes) = store
        .read(move |r| Ok((r.queue_positions(&s)?, r.changes_since(rev)?)))
        .unwrap();
    assert_eq!(
        positions
            .iter()
            .map(|p| (p.id.clone(), p.position))
            .collect::<Vec<_>>(),
        vec![(ids[0].clone(), 1), (ids[2].clone(), 2)]
    );
    assert_eq!(changes.sessions.len(), 1);
    assert_eq!(changes.sessions[0].queued_count, 2);

    // Cancelling again is an invalid state; another session's id is not found.
    let (s, m) = (sid.clone(), ids[1].clone());
    let err = store.write(move |w| w.cancel_queued(&s, &m)).unwrap_err();
    assert_eq!(err.reason(), ErrorReason::InvalidState);
    let m = ids[0].clone();
    let err = store
        .write(move |w| w.cancel_queued("other", &m))
        .unwrap_err();
    assert!(err.is_not_found());

    // Claims run in order, one at a time.
    let s = sid.clone();
    let (first, blocked) = store
        .write(move |w| Ok((w.claim_next_queued(&s)?, w.claim_next_queued(&s)?)))
        .unwrap();
    let first = first.unwrap();
    assert_eq!(first.id, ids[0]);
    assert_eq!(first.state, QueueState::Sending);
    assert!(blocked.is_none(), "one message in flight at a time");
    let s = sid.clone();
    assert_eq!(store.read(move |r| r.list_queue(&s)).unwrap().len(), 2);

    // A failed send goes back in line; then sent.
    let m = first.id.clone();
    store
        .write(move |w| {
            w.set_queue_state(&m, QueueState::Queued)?;
            w.set_queue_state(&m, QueueState::Sending)?;
            w.set_queue_state(&m, QueueState::Sent)
        })
        .unwrap();
    let m = first.id.clone();
    let err = store
        .write(move |w| w.set_queue_state(&m, QueueState::Queued))
        .unwrap_err();
    assert_eq!(err.reason(), ErrorReason::InvalidState);

    // Paused queues release nothing.
    let s = sid.clone();
    let paused = store
        .write(move |w| {
            w.update_session(
                &s,
                SessionPatch {
                    queue_paused: Some(true),
                    ..Default::default()
                },
            )?;
            w.claim_next_queued(&s)
        })
        .unwrap();
    assert!(paused.is_none());
    let s = sid.clone();
    let next = store
        .write(move |w| {
            w.update_session(
                &s,
                SessionPatch {
                    queue_paused: Some(false),
                    ..Default::default()
                },
            )?;
            w.claim_next_queued(&s)
        })
        .unwrap()
        .unwrap();
    assert_eq!(next.id, ids[2]);
    let s = sid.clone();
    assert!(store.read(move |r| r.next_queued(&s)).unwrap().is_none());

    // cancel_all_queued.
    let s = sid.clone();
    let cancelled = store
        .write(move |w| {
            w.enqueue(NewQueuedMessage {
                session_id: s.clone(),
                text: "four".into(),
                ..Default::default()
            })?;
            w.cancel_all_queued(&s)
        })
        .unwrap();
    assert_eq!(cancelled.len(), 1);
    let s = sid.clone();
    assert_eq!(
        store.read(move |r| r.get_session(&s)).unwrap().queued_count,
        0
    );
}

// ---------------------------------------------------------------------------
// Interactions

fn permission() -> Interaction {
    serde_json::from_value(json!({
        "type": "permission", "toolName": "Bash", "summary": "rm -rf build",
        "input": {"command": "rm -rf build"}, "toolUseId": "toolu_1"
    }))
    .unwrap()
}

fn by(kind: &str, name: &str) -> ResolvedBy {
    ResolvedBy {
        client_kind: kind.into(),
        name: name.into(),
    }
}

#[test]
fn first_resolution_wins() {
    let (_dir, store) = open();
    let (_r, _w, sid) = seed(&store);
    let s = sid.clone();
    let (rec, row) = store
        .write(move |w| w.create_interaction(&s, Some("i1".into()), &permission(), 1000))
        .unwrap();
    assert_eq!(rec.status, InteractionStatus::Pending);
    assert_eq!(row.event_id, "interaction:i1");
    assert!(matches!(row.event, SessionEvent::Interaction { .. }));

    let s = sid.clone();
    assert_eq!(
        store
            .read(move |r| r.list_pending_interactions(Some(&s)))
            .unwrap()
            .len(),
        1
    );

    let app = InteractionResolution {
        decision: Decision::Allow,
        message: None,
        answers: None,
        by: by("app", "Mac"),
        at: 1001,
    };
    let s = sid.clone();
    let a = app.clone();
    let (rec, row) = store
        .write(move |w| w.resolve_interaction(&s, "i1", &a))
        .unwrap();
    assert_eq!(rec.status, InteractionStatus::Resolved);
    assert_eq!(rec.resolution.as_ref(), Some(&app));
    assert_eq!(rec.resolved_at, Some(1001));
    assert_eq!(row.event_id, "interaction_resolved:i1");
    assert_eq!(row.idx, 1);

    // A second client loses and learns who won.
    let cli = InteractionResolution {
        decision: Decision::Deny,
        message: Some("no".into()),
        answers: None,
        by: by("cli", "multiplex"),
        at: 1002,
    };
    let s = sid.clone();
    let err = store
        .write(move |w| w.resolve_interaction(&s, "i1", &cli))
        .unwrap_err();
    match &err {
        StoreError::AlreadyResolved {
            by: who,
            resolution,
        } => {
            assert_eq!(who, &by("app", "Mac"));
            assert_eq!(resolution.decision, Decision::Allow);
        }
        other => panic!("{other}"),
    }
    let obj = err.to_error_object();
    assert_eq!(obj.code, -32000);
    assert_eq!(obj.reason(), Some(ErrorReason::AlreadyResolved));
    assert_eq!(
        obj.data.as_ref().unwrap()["by"],
        json!({"clientKind": "app", "name": "Mac"})
    );
    // Only one resolution event was written.
    let s = sid.clone();
    assert_eq!(
        store.read(move |r| r.list_events(&s, true)).unwrap().len(),
        2
    );
    // Wrong session: not found.
    let a = app.clone();
    let err = store
        .write(move |w| w.resolve_interaction("other", "i1", &a))
        .unwrap_err();
    assert!(err.is_not_found());
    let err = store
        .write(move |w| w.resolve_interaction("other", "nope", &app))
        .unwrap_err();
    assert!(err.is_not_found());
}

#[test]
fn startup_denies_pending_interactions() {
    let (_dir, store) = open();
    let (_r, ws, sid) = seed(&store);
    let s = sid.clone();
    let sid2 = store
        .write(move |w| {
            let s2 = w.create_session(NewSession {
                workspace_id: ws,
                ..Default::default()
            })?;
            w.create_interaction(&s, Some("a".into()), &permission(), 1)?;
            w.create_interaction(&s2.id, Some("b".into()), &permission(), 2)?;
            w.create_interaction(&s, Some("c".into()), &permission(), 3)?;
            w.resolve_interaction(
                &s,
                "c",
                &InteractionResolution {
                    decision: Decision::Allow,
                    message: None,
                    answers: None,
                    by: by("app", "Mac"),
                    at: 4,
                },
            )?;
            Ok(s2.id)
        })
        .unwrap();
    let resolved = store.write(|w| w.deny_all_pending_on_startup(50)).unwrap();
    assert_eq!(
        resolved
            .iter()
            .map(|(r, _)| r.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    for (rec, row) in &resolved {
        assert_eq!(rec.status, InteractionStatus::Cancelled);
        let res = rec.resolution.as_ref().unwrap();
        assert_eq!(res.decision, Decision::Deny);
        assert_eq!(res.message.as_deref(), Some("Multiplex restarted"));
        assert_eq!(res.by.client_kind, "daemon");
        assert_eq!(row.ts, 50);
    }
    assert!(
        store
            .read(|r| r.list_pending_interactions(None))
            .unwrap()
            .is_empty()
    );
    // The derived items show them cancelled.
    let items = store.read(move |r| r.session_items(&sid2)).unwrap();
    assert!(matches!(
        &items[0],
        mx_proto::ChatItem::Interaction {
            status: InteractionStatus::Cancelled,
            ..
        }
    ));
    let s = sid.clone();
    let all = store.read(move |r| r.list_interactions(&s)).unwrap();
    assert_eq!(all.len(), 2);
}

// ---------------------------------------------------------------------------
// Checkpoints

#[test]
fn checkpoints_record_and_list() {
    let (_dir, store) = open();
    let (_r, ws, sid) = seed(&store);
    let s = sid.clone();
    store
        .write(move |w| {
            for (turn, phase, commit) in [
                ("t1", CheckpointPhase::Start, "c1"),
                ("t1", CheckpointPhase::End, "c2"),
                ("t2", CheckpointPhase::Start, "c3"),
            ] {
                w.record_checkpoint(NewCheckpoint {
                    id: None,
                    session_id: s.clone(),
                    turn_id: turn.into(),
                    phase,
                    ref_name: format!(
                        "refs/multiplex/checkpoints/session-{s}-turn-{turn}-{phase:?}"
                    ),
                    commit: commit.into(),
                })?;
            }
            // Re-recording replaces.
            w.record_checkpoint(NewCheckpoint {
                id: None,
                session_id: s.clone(),
                turn_id: "t2".into(),
                phase: CheckpointPhase::Start,
                ref_name: "refs/x".into(),
                commit: "c3b".into(),
            })
        })
        .unwrap();
    let s = sid.clone();
    let (list, one, by_ws) = store
        .read(move |r| {
            Ok((
                r.list_checkpoints(&s)?,
                r.get_checkpoint(&s, "t1", CheckpointPhase::End)?,
                r.list_workspace_checkpoints(&ws)?,
            ))
        })
        .unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(one.unwrap().commit, "c2");
    assert_eq!(
        list.iter().find(|c| c.turn_id == "t2").unwrap().commit,
        "c3b"
    );
    assert_eq!(by_ws.len(), 3);
    let s = sid.clone();
    assert_eq!(store.write(move |w| w.delete_checkpoints(&s)).unwrap(), 3);
}

// ---------------------------------------------------------------------------
// Concurrency and async

#[test]
fn concurrent_readers_and_writers() {
    let (_dir, store) = open();
    let (_r, _w, sid) = seed(&store);
    let store = Arc::new(store);
    let mut handles = Vec::new();
    for t in 0..4 {
        let store = Arc::clone(&store);
        let sid = sid.clone();
        handles.push(std::thread::spawn(move || {
            for i in 0..25 {
                let s = sid.clone();
                store
                    .write(move |w| {
                        w.append_event(
                            &s,
                            &format!("t{t}-{i}"),
                            &SessionEvent::Notice {
                                level: NoticeLevel::Info,
                                title: format!("{t}/{i}"),
                                text: None,
                            },
                            i,
                        )
                    })
                    .unwrap();
                let s = sid.clone();
                let n = store.read(move |r| r.list_events(&s, false)).unwrap().len();
                assert!(n > i as usize);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let rows = store.read(move |r| r.list_events(&sid, false)).unwrap();
    assert_eq!(rows.len(), 100);
    assert!(rows.iter().enumerate().all(|(i, r)| r.idx == i as u64));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_wrappers() {
    let (_dir, store) = open();
    let repo = store
        .write_async(|w| w.create_repo(new_repo("/src/async")))
        .await
        .unwrap();
    let id = repo.id.clone();
    let got = store.read_async(move |r| r.get_repo(&id)).await.unwrap();
    assert_eq!(got, repo);
    let futures: Vec<_> = (0..8)
        .map(|i| {
            let store = store.clone();
            let rid = repo.id.clone();
            tokio::spawn(async move {
                store
                    .write_async(move |w| w.create_workspace(new_ws(&rid, &format!("city{i}"))))
                    .await
            })
        })
        .collect();
    let mut numbers = Vec::new();
    for f in futures {
        numbers.push(f.await.unwrap().unwrap().number);
    }
    numbers.sort();
    assert_eq!(numbers, (1..=8).collect::<Vec<u32>>());
    let err = store
        .read_async(|r| r.get_session("nope"))
        .await
        .unwrap_err();
    assert!(err.is_not_found());
}

#[test]
fn reopen_keeps_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let repo_id = {
        let store = Store::open_with(&path, options()).unwrap();
        store
            .write(|w| w.create_repo(new_repo("/src/app")))
            .unwrap()
            .id
    };
    let store = Store::open_with(&path, options()).unwrap();
    assert_eq!(
        store.read(move |r| r.get_repo(&repo_id)).unwrap().name,
        "app"
    );
    assert_eq!(store.read(|r| r.current_revision()).unwrap(), 1);
}

// ---------------------------------------------------------------------------
// Rollback span, queued items, migration foreign keys

fn user_msg(id: &str, delivery: mx_proto::UserDelivery) -> SessionEvent {
    SessionEvent::UserMessage {
        message_id: id.into(),
        text: format!("text {id}"),
        delivery,
        attachments: vec![],
        origin: None,
    }
}

fn started(turn: &str) -> SessionEvent {
    SessionEvent::TurnStarted {
        turn_id: turn.into(),
        start_checkpoint: format!("{turn}-start"),
        message_ids: Vec::new(),
    }
}

fn ended(turn: &str) -> SessionEvent {
    SessionEvent::TurnEnded {
        turn_id: turn.into(),
        outcome: mx_proto::TurnOutcome::Success,
        end_checkpoint: format!("{turn}-end"),
        stats: DiffStats::default(),
        duration_ms: 1,
        cost_usd: None,
        error: None,
        files: None,
        files_truncated: false,
    }
}

fn assistant(uuid: &str) -> SessionEvent {
    SessionEvent::Sdk {
        message: json!({"type": "assistant", "uuid": uuid, "parent_tool_use_id": null,
                        "message": {"role": "assistant", "content": [{"type": "text", "text": uuid}]}}),
    }
}

#[test]
fn revert_turn_includes_the_prompt() {
    use mx_proto::UserDelivery::{Sent, Steer};
    let (_dir, store) = open();
    let (_r, _w, sid) = seed(&store);
    let s = sid.clone();
    store
        .write(move |w| {
            let events = [
                user_msg("m1", Sent),  // 0
                started("t1"),         // 1
                assistant("a1"),       // 2
                user_msg("s1", Steer), // 3: a steer inside t1
                ended("t1"),           // 4
                user_msg("m2", Sent),  // 5: t2's prompt
                started("t2"),         // 6
                assistant("a2"),       // 7
                ended("t2"),           // 8
            ];
            for (i, e) in events.iter().enumerate() {
                w.append_event(&s, &format!("e{i}"), e, i as i64)?;
            }
            Ok(())
        })
        .unwrap();
    let s = sid.clone();
    let (span, turn) = store
        .read(move |r| Ok((r.turn_revert_start(&s, "t2")?, r.find_turn_start(&s, "t2")?)))
        .unwrap();
    assert_eq!((span, turn), (Some(5), Some(6)));
    let s = sid.clone();
    assert_eq!(
        store.read(move |r| r.turn_revert_start(&s, "t1")).unwrap(),
        Some(0)
    );

    // The daemon's flow: revert, then append the rollback event.
    let s = sid.clone();
    let from = store
        .write(move |w| {
            let from = w.revert_turn(&s, "t2", 50)?;
            w.append_event(
                &s,
                "rb",
                &SessionEvent::Rollback {
                    to_turn_id: "t2".into(),
                    restored_files: false,
                },
                51,
            )?;
            Ok(from)
        })
        .unwrap();
    assert_eq!(from, 5);
    let s = sid.clone();
    let (all, items, resume) = store
        .read(move |r| {
            Ok((
                r.list_events(&s, true)?,
                r.session_items(&s)?,
                r.last_assistant_uuid(&s)?,
            ))
        })
        .unwrap();
    let reverted: Vec<u64> = all
        .iter()
        .filter(|r| r.reverted_at == Some(50))
        .map(|r| r.idx)
        .collect();
    assert_eq!(reverted, [5, 6, 7, 8]);
    assert_eq!(resume.as_deref(), Some("a1"));
    assert_eq!(
        items.iter().map(|i| i.id()).collect::<Vec<_>>(),
        ["m1", "a1:0", "s1", "t1", "rb"],
        "t2's prompt went with it; t1's steer stayed"
    );

    // A second rollback of t1 skips the reverted rows and starts at m1.
    let s = sid.clone();
    assert_eq!(
        store.write(move |w| w.revert_turn(&s, "t1", 60)).unwrap(),
        0
    );
}

/// A steer the CLI did not consume in its turn (`steerUnconsumed`) sits
/// inside that turn; the CLI then runs it as a turn of its own, which the
/// daemon opens with `turn_started.messageIds = [steer]`. Rolling that turn
/// back must take the steer with it (the agent resumes before it), both when
/// the rows are pre-marked by `revert_turn` and when items are derived from a
/// plain `rollback` event.
#[test]
fn rollback_of_a_self_started_turn_reverts_its_unconsumed_steer() {
    use mx_proto::UserDelivery::{Sent, Steer};
    let (_dir, store) = open();
    let (_r, _w, sid) = seed(&store);
    let s = sid.clone();
    let events = vec![
        user_msg("m1", Sent),  // 0
        started("t1"),         // 1
        assistant("a1"),       // 2
        user_msg("s1", Steer), // 3: unconsumed steer
        user_msg("s0", Steer), // 4: a steer t1 did consume (no messageIds entry)
        assistant("a1b"),      // 5
        ended("t1"),           // 6
        SessionEvent::TurnStarted {
            turn_id: "t2".into(),
            start_checkpoint: "t2-start".into(),
            message_ids: vec!["s1".into(), "gone".into()],
        }, // 7: started by the CLI for s1
        assistant("a2"),       // 8
        ended("t2"),           // 9
    ];
    let evs = events.clone();
    store
        .write(move |w| {
            for (i, e) in evs.iter().enumerate() {
                w.append_event(&s, &format!("e{i}"), e, i as i64)?;
            }
            Ok(())
        })
        .unwrap();

    // Derived from a plain rollback event (nothing pre-marked).
    let rows: Vec<_> = {
        let s = sid.clone();
        store.read(move |r| r.list_events(&s, true)).unwrap()
    };
    let mut b = ItemsBuilder::new("/w");
    for r in &rows {
        b.push(r);
    }
    let mut rb = rows[0].clone();
    rb.idx = 10;
    rb.event_id = "rb".into();
    rb.event = SessionEvent::Rollback {
        to_turn_id: "t2".into(),
        restored_files: false,
    };
    assert!(matches!(b.push(&rb), mx_store::ItemsDelta::Reset));
    let derived: Vec<String> = b.items().iter().map(|i| i.id().to_owned()).collect();

    // The daemon's flow: revert, then append the rollback event.
    let s = sid.clone();
    let from = store
        .write(move |w| {
            let from = w.revert_turn(&s, "t2", 50)?;
            w.append_event(
                &s,
                "rb",
                &SessionEvent::Rollback {
                    to_turn_id: "t2".into(),
                    restored_files: false,
                },
                51,
            )?;
            Ok(from)
        })
        .unwrap();
    assert_eq!(from, 7, "the turn's own span starts at its turn_started");
    let s = sid.clone();
    let (all, items, resume) = store
        .read(move |r| {
            Ok((
                r.list_events(&s, true)?,
                r.session_items(&s)?,
                r.last_assistant_uuid(&s)?,
            ))
        })
        .unwrap();
    let reverted: Vec<u64> = all
        .iter()
        .filter(|r| r.reverted_at == Some(50))
        .map(|r| r.idx)
        .collect();
    assert_eq!(reverted, [3, 7, 8, 9]);
    assert_eq!(resume.as_deref(), Some("a1b"));
    let ids: Vec<&str> = items.iter().map(|i| i.id()).collect();
    assert_eq!(
        ids,
        ["m1", "a1:0", "s0", "a1b:0", "t1", "rb"],
        "the unconsumed steer went with t2; the consumed one stayed"
    );
    assert_eq!(derived, ids, "pre-marked rows and a plain rollback agree");
}

#[test]
fn session_items_append_the_queue() {
    use mx_proto::ChatItem;
    use mx_proto::UserDelivery::{Queued, Sent};
    let (_dir, store) = open();
    let (_r, _w, sid) = seed(&store);
    let s = sid.clone();
    let (q1, q2) = store
        .write(move |w| {
            w.append_event(&s, "e0", &user_msg("m1", Sent), 1)?;
            w.append_event(&s, "e1", &started("t1"), 2)?;
            let (q1, _) = w.enqueue(NewQueuedMessage {
                session_id: s.clone(),
                text: "next".into(),
                attachments: vec!["x.png".into()],
                ..Default::default()
            })?;
            let (q2, _) = w.enqueue(NewQueuedMessage {
                session_id: s.clone(),
                text: "after".into(),
                ..Default::default()
            })?;
            // Agent output keeps arriving while the messages wait.
            w.append_event(&s, "e2", &assistant("a1"), 3)?;
            Ok((q1, q2))
        })
        .unwrap();
    let items_of = |store: &Store| {
        let s = sid.clone();
        store.read(move |r| r.session_items(&s)).unwrap()
    };
    let ids = |items: &[ChatItem]| items.iter().map(|i| i.id().to_owned()).collect::<Vec<_>>();
    let items = items_of(&store);
    assert_eq!(ids(&items), ["m1", "a1:0", &q1.id, &q2.id]);
    assert_eq!(items[2], mx_store::queued_item(&q1));
    assert!(matches!(
        &items[2],
        ChatItem::User { delivery: Queued, attachments: Some(a), .. } if a == &["x.png".to_owned()]
    ));
    // The event-only view has no queue tail.
    let s = sid.clone();
    assert_eq!(
        store
            .read(move |r| r.session_event_items(&s))
            .unwrap()
            .len(),
        2
    );

    // queued → cancelled: the item disappears.
    let (s, id2) = (sid.clone(), q2.id.clone());
    let cancelled = store.write(move |w| w.cancel_queued(&s, &id2)).unwrap();
    assert_eq!(
        mx_store::queue_delta(&cancelled),
        mx_store::ItemsDelta::Reset
    );
    assert_eq!(ids(&items_of(&store)), ["m1", "a1:0", &q1.id]);

    // queued → sending → sent: shown once, then from its user_message,
    // placed before the turn it starts.
    let s = sid.clone();
    let claimed = store
        .write(move |w| {
            w.append_event(&s, "e3", &ended("t1"), 4)?;
            w.claim_next_queued(&s)
        })
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, q1.id);
    assert_eq!(ids(&items_of(&store)), ["m1", "a1:0", "t1", &q1.id]);
    let (s, id1) = (sid.clone(), q1.id.clone());
    store
        .write(move |w| {
            w.append_event(&s, "e4", &user_msg(&id1, Sent), 5)?;
            w.set_queue_state(&id1, QueueState::Sent)?;
            w.append_event(&s, "e5", &started("t2"), 6)?;
            w.append_event(&s, "e6", &assistant("a2"), 7)?;
            Ok(())
        })
        .unwrap();
    let items = items_of(&store);
    assert_eq!(ids(&items), ["m1", "a1:0", "t1", &q1.id, "a2:0"]);
    assert!(matches!(
        &items[3],
        ChatItem::User {
            delivery: Sent,
            ts: 5,
            ..
        }
    ));
}

/// A migration that rebuilds a parent table the SQLite way (create, copy,
/// drop, rename) keeps the children: foreign keys are off while migrating.
#[test]
fn migrations_run_without_foreign_keys() {
    use mx_store::migrations::{MIGRATIONS, Migration, migrate_with};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fk.db");
    {
        let store = Store::open_with(&path, options()).unwrap();
        let (_r, _w, sid) = seed(&store);
        store
            .write(move |w| {
                w.append_event(&sid, "e0", &started("t1"), 1)?;
                w.enqueue(NewQueuedMessage {
                    session_id: sid.clone(),
                    text: "q".into(),
                    ..Default::default()
                })?;
                Ok(())
            })
            .unwrap();
    }
    let count = |c: &Connection, table: &str| -> i64 {
        c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    let fk = |c: &Connection| -> i64 {
        c.pragma_query_value(None, "foreign_keys", |r| r.get(0))
            .unwrap()
    };
    let rebuild = |version: u32| Migration {
        version,
        name: "rebuild_sessions",
        up: "CREATE TABLE sessions_new AS SELECT * FROM sessions;
             DROP TABLE sessions;
             ALTER TABLE sessions_new RENAME TO sessions;
             CREATE UNIQUE INDEX sessions_id ON sessions (id);",
        down: "SELECT 1;",
    };
    let mut list = MIGRATIONS.to_vec();
    list.push(rebuild(LATEST_VERSION + 1));

    let mut conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    assert_eq!(
        migrate_with(&mut conn, &list, LATEST_VERSION + 1).unwrap(),
        vec![LATEST_VERSION + 1]
    );
    assert_eq!(count(&conn, "session_events"), 1, "children survive");
    assert_eq!(count(&conn, "message_queue"), 1);
    assert_eq!(count(&conn, "sessions"), 1);
    assert_eq!(fk(&conn), 1, "foreign keys are back on");
    // The app refuses the now-newer database.
    drop(conn);
    assert!(matches!(
        Store::open_with(&path, options()),
        Err(StoreError::DbTooNew { .. })
    ));
}

/// A step that leaves dangling references fails and rolls back.
#[test]
fn migration_foreign_key_violations_roll_back() {
    use mx_store::migrations::{MIGRATIONS, Migration, migrate_with, user_version};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fk2.db");
    {
        let store = Store::open_with(&path, options()).unwrap();
        let (_r, _w, sid) = seed(&store);
        store
            .write(move |w| {
                w.append_event(&sid, "e0", &started("t1"), 1)?;
                Ok(())
            })
            .unwrap();
    }
    let mut list = MIGRATIONS.to_vec();
    list.push(Migration {
        version: LATEST_VERSION + 1,
        name: "orphan_events",
        up: "DELETE FROM sessions;",
        down: "SELECT 1;",
    });
    let mut conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    let err = migrate_with(&mut conn, &list, LATEST_VERSION + 1).unwrap_err();
    match &err {
        StoreError::MigrationForeignKeys {
            version,
            name,
            count,
            sample,
        } => {
            assert_eq!(*version, LATEST_VERSION + 1);
            assert_eq!(*name, "orphan_events");
            assert!(*count >= 1);
            assert!(sample.contains("-> sessions"), "{sample}");
        }
        other => panic!("{other}"),
    }
    assert_eq!(user_version(&conn).unwrap(), LATEST_VERSION);
    let sessions: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sessions, 1, "the step rolled back");
    let fk: i64 = conn
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1, "foreign keys restored after the failure");

    // Migrating inside an open transaction is refused (the foreign_keys
    // pragma would silently do nothing there).
    conn.execute_batch("BEGIN").unwrap();
    let err = migrate_with(&mut conn, &list, LATEST_VERSION + 1).unwrap_err();
    assert!(matches!(err, StoreError::InvalidState(_)), "{err}");
    conn.execute_batch("ROLLBACK").unwrap();
    // The store still opens it.
    drop(conn);
    Store::open_with(&path, options()).unwrap();
}

#[test]
fn last_result_message_includes_reverted_runs() {
    let (_dir, store) = open();
    let (_r, _ws, sid) = seed(&store);
    let s = sid.clone();
    assert_eq!(
        store.read(move |r| r.last_result_message(&s)).unwrap(),
        None
    );
    let s = sid.clone();
    store
        .write(move |w| {
            w.append_event(&s, "u1", &user_msg("m1", mx_proto::UserDelivery::Sent), 1)?;
            w.append_event(&s, "t1", &started("t1"), 2)?;
            for (i, cost) in [(3, 0.5), (4, 0.75)] {
                w.append_event(
                    &s,
                    &format!("r{i}"),
                    &SessionEvent::Sdk {
                        message: json!({"type": "result", "subtype": "success", "total_cost_usd": cost}),
                    },
                    i,
                )?;
            }
            w.append_event(&s, "a5", &assistant("a5"), 5)?;
            w.append_event(&s, "e1", &ended("t1"), 6)?;
            Ok(())
        })
        .unwrap();
    let s = sid.clone();
    store.write(move |w| w.revert_turn(&s, "t1", 9)).unwrap();
    let s = sid.clone();
    let last = store
        .read(move |r| r.last_result_message(&s))
        .unwrap()
        .expect("a result");
    assert_eq!(
        last["total_cost_usd"],
        json!(0.75),
        "the newest, even when reverted"
    );
    assert_eq!(last["type"], "result");
}
