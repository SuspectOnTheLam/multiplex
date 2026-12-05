//! M3 store additions: migration 0004 (up, down, and from an M2 database),
//! the new repo/workspace/session columns, `shortId` allocation, sections in
//! `state`, the read-time `runScript` → action migration, and basic CRUD of
//! every M3 table.

use mx_proto::m3::chat::{BackgroundTask, BackgroundTaskKind, BackgroundTaskState, TitleSource};
use mx_proto::m3::git::{CommentAuthor, ReviewComment, ReviewCommentState, ReviewSide};
use mx_proto::m3::lifecycle::{
    BranchPrefixType, EnvScope, FetchOutcome, SetupRun, SetupRunState, WorkspaceIntro,
    WorkspaceSource,
};
use mx_proto::m3::panel::RepoAction;
use mx_proto::m3::{TokenUsage, WorkspaceStatusLabel};
use mx_proto::{EventBody, PermissionMode, RepoSettingsPatch, SettingsPatch};
use mx_store::m3::{
    background_tasks, env_vars, mcp_servers, paired_devices, review_comments, sections, snippets,
    turn_usage,
};
use mx_store::migrations::{self, LATEST_VERSION};
use mx_store::{
    NewRepo, NewSession, NewWorkspace, Queries, RepoUpdate, SessionPatch, Store, StoreOptions,
    WorkspacePatch,
};
use rusqlite::Connection;

fn options() -> StoreOptions {
    StoreOptions {
        readers: 2,
        default_settings: mx_store::default_settings("/Users/me"),
    }
}

fn open_temp() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with(dir.path().join("m.db"), options()).unwrap();
    (dir, store)
}

fn new_ws(repo_id: &str, dir: &str) -> NewWorkspace {
    NewWorkspace {
        repo_id: repo_id.into(),
        dir_name: dir.into(),
        title: dir.into(),
        branch: dir.into(),
        target_branch: "main".into(),
        base_commit: "abc".into(),
        path: format!("/w/{dir}"),
        ..Default::default()
    }
}

/// An M2 database (schema 3) with two workspaces and three sessions, where
/// the second workspace has an active session and an inactive one.
fn m2_database(path: &std::path::Path) {
    let mut conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    assert_eq!(migrations::migrate_to(&mut conn, 3).unwrap(), vec![1, 2, 3]);
    conn.execute_batch(
        "INSERT INTO repos (id, name, path, default_branch, created_at, updated_at, revision,
           next_workspace_number)
           VALUES ('r', 'app', '/src/app', 'main', 1, 1, 1, 3);
         INSERT INTO repo_settings (repo_id, key, value) VALUES
           ('r', 'runScript', '\"bun dev\"'), ('r', 'branchPrefix', '\"me/\"');
         INSERT INTO workspaces (id, repo_id, number, dir_name, title, branch, target_branch,
           base_commit, path, state, port_base, created_at, updated_at, revision, active_session_id)
           VALUES ('w2', 'r', 2, 'oslo', 'Later', 'b2', 'main', 'abc', '/w2', 'ready', 55010, 20, 20, 1, 's2'),
                  ('w1', 'r', 1, 'lisbon', 'Earlier', 'b1', 'main', 'abc', '/w1', 'ready', 55000, 10, 10, 1, NULL);
         INSERT INTO sessions (id, workspace_id, title, status, permission_mode, created_at,
           updated_at, revision, queue_paused)
           VALUES ('s1', 'w2', 'Old chat', 'idle', 'default', 21, 22, 1, 0),
                  ('s2', 'w2', 'Chat', 'idle', 'plan', 23, 24, 1, 1),
                  ('s3', 'w1', 'Lone', 'idle', 'default', 11, 12, 1, 0);
         INSERT INTO tombstones (entity, id, revision) VALUES ('repo', 'gone', 1);
         INSERT INTO settings (key, value, revision) VALUES ('cache.models', '[]', 0);
         UPDATE state_revision SET revision = 1;",
    )
    .unwrap();
}

#[test]
fn migration_0004_from_an_m2_database_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    m2_database(&path);
    let store = Store::open_with(&path, options()).unwrap();
    let state = store.read(|r| r.state_snapshot()).unwrap();

    // Short ids follow created_at; open tabs and closed sessions are backfilled.
    let w1 = state.workspaces.iter().find(|w| w.id == "w1").unwrap();
    let w2 = state.workspaces.iter().find(|w| w.id == "w2").unwrap();
    assert_eq!((w1.short_id, w2.short_id), (1, 2));
    assert_eq!(w2.open_session_ids, vec!["s2".to_owned()]);
    assert!(w1.open_session_ids.is_empty());
    assert!(w1.branch_named && !w1.unread);
    let s = |id: &str| state.sessions.iter().find(|s| s.id == id).unwrap().clone();
    assert_eq!(s("s1").closed_at, Some(22));
    assert_eq!(s("s2").closed_at, None);
    assert_eq!(s("s3").closed_at, Some(12), "no active session: closed");
    assert!(s("s2").queue_paused);
    assert_eq!(s("s2").permission_mode, PermissionMode::Plan);
    assert_eq!(s("s1").agent, "claude");
    assert_eq!(s("s1").title_source, TitleSource::Workspace);
    assert!(state.sections.is_empty());

    // Repo: M3 defaults, branch prefix type and the migrated run action.
    let repo = &state.repos[0];
    assert_eq!(repo.remote, "origin");
    assert!(!repo.hidden);
    assert_eq!(repo.settings.branch_prefix_type, BranchPrefixType::Custom);
    assert_eq!(
        repo.settings.actions,
        vec![RepoAction::migrated_run("bun dev")]
    );

    // A new workspace continues the short id sequence; 'auto' is storable.
    store
        .write(|w| {
            let ws = w.create_workspace(new_ws("r", "rome"))?;
            assert_eq!(ws.short_id, 3);
            w.update_session(
                "s2",
                SessionPatch {
                    permission_mode: Some(PermissionMode::Auto),
                    ..Default::default()
                },
            )?;
            let sec = sections::create(w, "Launch")?;
            sections::delete(w, &sec.id)
        })
        .unwrap();
    drop(store);

    // Down to M2: the columns go, the rows stay, 'auto' falls back.
    let mut conn = Connection::open(&path).unwrap();
    assert_eq!(migrations::user_version(&conn).unwrap(), LATEST_VERSION);
    assert_eq!(migrations::migrate_to(&mut conn, 3).unwrap(), vec![5, 4]);
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 3);
    let mode: String = conn
        .query_row(
            "SELECT permission_mode FROM sessions WHERE id = 's2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(mode, "default");
    assert!(conn.prepare("SELECT short_id FROM workspaces").is_err());
    assert!(conn.prepare("SELECT remote FROM repos").is_err());
    assert!(conn.prepare("SELECT * FROM sections").is_err());
    let tomb: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tombstones WHERE entity = 'section'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tomb, 0);
    let seq: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM settings WHERE key LIKE 'seq.%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seq, 0);
    // And up again.
    assert_eq!(migrations::migrate_up(&mut conn).unwrap(), vec![4, 5]);
}

#[test]
fn short_ids_are_global_and_never_reused() {
    let (_d, store) = open_temp();
    let ids = store
        .write(|w| {
            let a = w.create_repo(NewRepo {
                name: "a".into(),
                path: "/a".into(),
                default_branch: "main".into(),
                ..Default::default()
            })?;
            let b = w.create_repo(NewRepo {
                name: "b".into(),
                path: "/b".into(),
                default_branch: "main".into(),
                ..Default::default()
            })?;
            let w1 = w.create_workspace(new_ws(&a.id, "one"))?;
            let w2 = w.create_workspace(new_ws(&b.id, "two"))?;
            w.delete_workspace(&w2.id)?;
            let w3 = w.create_workspace(new_ws(&a.id, "three"))?;
            Ok(vec![w1.short_id, w2.short_id, w3.short_id])
        })
        .unwrap();
    assert_eq!(ids, vec![1, 2, 3]);
    // The counter is internal: not part of settings.
    let settings = store.read(|r| r.get_settings()).unwrap();
    assert_eq!(settings.m3, mx_proto::SettingsM3::default());
}

#[test]
fn m3_columns_round_trip() {
    let (_d, store) = open_temp();
    let (repo, ws, s) = store
        .write(|w| {
            let repo = w.create_repo(NewRepo {
                name: "app".into(),
                path: "/app".into(),
                default_branch: "main".into(),
                remote: Some("upstream".into()),
                ..Default::default()
            })?;
            let repo = w.update_repo(
                &repo.id,
                RepoUpdate {
                    display_name: Some(Some("App".into())),
                    hidden: Some(true),
                    sort_order: Some(Some(4)),
                    icon: Some(Some(mx_proto::m3::lifecycle::RepoIcon {
                        kind: mx_proto::m3::lifecycle::RepoIconKind::Symbol,
                        source: None,
                        symbol: Some("star".into()),
                        color: None,
                        updated_at: 9,
                    })),
                    settings: Some(RepoSettingsPatch {
                        archive_on_merge: Some(Some(true)),
                        actions: Some(vec![]),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )?;
            let ws = w.create_workspace(NewWorkspace {
                source: Some(WorkspaceSource::Branch {
                    branch: "feature".into(),
                }),
                intro: Some(WorkspaceIntro {
                    branched_from: "origin/main".into(),
                    created_branch: false,
                    copied_files: 2,
                    fetch: FetchOutcome::Failed,
                    members: None,
                }),
                branch_named: false,
                ..new_ws(&repo.id, "lisbon")
            })?;
            let ws = w.update_workspace(
                &ws.id,
                WorkspacePatch {
                    status: Some(Some(WorkspaceStatusLabel::InReview)),
                    sort_order: Some(Some(2)),
                    setup: Some(Some(SetupRun {
                        state: SetupRunState::Failed,
                        exit_code: Some(1),
                        ..Default::default()
                    })),
                    unlinked_pr_number: Some(Some(7)),
                    ..Default::default()
                },
            )?;
            let s = w.create_session(NewSession {
                workspace_id: ws.id.clone(),
                title: "Chat".into(),
                fast_mode: Some(true),
                linked_directories: vec!["/docs".into()],
                ..Default::default()
            })?;
            let s = w.update_session(
                &s.id,
                SessionPatch {
                    unread: Some(true),
                    title_source: Some(TitleSource::User),
                    waiting_for: Some(Some(mx_proto::m3::chat::WaitingFor::Usage)),
                    usage_resets_at: Some(Some(99)),
                    ..Default::default()
                },
            )?;
            let ws = w.update_workspace(
                &ws.id,
                WorkspacePatch {
                    open_session_ids: Some(vec![s.id.clone()]),
                    ..Default::default()
                },
            )?;
            Ok((repo, ws, s))
        })
        .unwrap();
    assert_eq!(repo.remote, "upstream");
    assert_eq!(repo.display_name.as_deref(), Some("App"));
    assert!(repo.hidden);
    assert_eq!(repo.sort_order, Some(4));
    assert_eq!(repo.icon.as_ref().unwrap().symbol.as_deref(), Some("star"));
    assert_eq!(repo.settings.archive_on_merge, Some(true));
    assert!(
        ws.unread,
        "an open unread session makes the workspace unread"
    );
    assert_eq!(ws.status, Some(WorkspaceStatusLabel::InReview));
    assert!(!ws.branch_named);
    assert_eq!(ws.setup.as_ref().unwrap().state, SetupRunState::Failed);
    assert_eq!(ws.intro.as_ref().unwrap().copied_files, 2);
    assert!(matches!(ws.source, Some(WorkspaceSource::Branch { .. })));
    assert_eq!(s.fast_mode, Some(true));
    assert_eq!(s.linked_directories, vec!["/docs".to_owned()]);
    assert_eq!(s.title_source, TitleSource::User);
    let rec = store.read(|r| r.get_workspace_record(&ws.id)).unwrap();
    assert_eq!(rec.unlinked_pr_number, Some(7));

    // Closing the unread session clears the workspace's derived unread, and
    // the workspace is republished.
    let (sid, wid) = (s.id.clone(), ws.id.clone());
    let before = store.read(|r| r.current_revision()).unwrap();
    let ws2 = store
        .write(move |w| {
            w.update_session(
                &sid,
                SessionPatch {
                    closed_at: Some(Some(5)),
                    ..Default::default()
                },
            )?;
            w.get_workspace(&wid)
        })
        .unwrap();
    assert!(!ws2.unread);
    let changes = store.read(move |r| r.changes_since(before)).unwrap();
    assert_eq!(changes.workspaces.len(), 1);
    assert!(!changes.workspaces[0].unread);
}

#[test]
fn m3_settings_keys_default_and_update() {
    let (_d, store) = open_temp();
    let s = store.read(|r| r.get_settings()).unwrap();
    assert!(s.m3.auto_convert_long_text && s.m3.show_artifacts_tab);
    assert_eq!(s.m3.terminal_scrollback_bytes, 4 * 1024 * 1024);
    let s = store
        .write(|w| {
            w.update_settings(&SettingsPatch {
                m3: mx_proto::SettingsPatchM3 {
                    caffeinate: Some(true),
                    review_model: Some(Some("opus".into())),
                    experimental: Some(vec!["voice".into()]),
                    ..Default::default()
                },
                ..Default::default()
            })
        })
        .unwrap();
    assert!(s.m3.caffeinate && s.m3.experiment("voice"));
    assert_eq!(s.m3.review_model.as_deref(), Some("opus"));
    let s = store
        .write(|w| {
            w.update_settings(&SettingsPatch {
                m3: mx_proto::SettingsPatchM3 {
                    review_model: Some(None),
                    ..Default::default()
                },
                ..Default::default()
            })
        })
        .unwrap();
    assert_eq!(s.m3.review_model, None);
    // Internal keys never leak into settings.
    store
        .write(|w| w.put_internal("migrate.turnUsageBackfilled", "true"))
        .unwrap();
    let rev = store.read(|r| r.current_revision()).unwrap();
    let changes = store.read(move |r| r.changes_since(rev)).unwrap();
    assert!(changes.settings.is_none());
    assert!(store.write(|w| w.put_internal("nope.x", "1")).is_err());
}

#[test]
fn sections_are_part_of_state() {
    let (_d, store) = open_temp();
    let before = store.read(|r| r.current_revision()).unwrap();
    let (a, b) = store
        .write(|w| Ok((sections::create(w, "A")?, sections::create(w, "B")?)))
        .unwrap();
    assert_eq!((a.sort_order, b.sort_order), (0, 1));
    let changes = store.read(move |r| r.changes_since(before)).unwrap();
    assert_eq!(changes.sections.len(), 2);
    let bodies = changes.to_event_bodies();
    assert!(matches!(&bodies[0], EventBody::Upsert { sections: Some(s), .. } if s.len() == 2));

    let mid = store.read(|r| r.current_revision()).unwrap();
    let ids = vec![b.id.clone(), a.id.clone()];
    store
        .write(move |w| {
            sections::reorder(w, &ids)?;
            sections::rename(w, &ids[1], "Renamed")
        })
        .unwrap();
    let listed = store.read(|r| sections::list(r)).unwrap();
    assert_eq!(listed[0].id, b.id);
    assert_eq!(listed[1].name, "Renamed");
    let changes = store.read(move |r| r.changes_since(mid)).unwrap();
    assert_eq!(changes.sections.len(), 2);

    // Deleting clears workspaces' sectionId and leaves a tombstone.
    let a_id = a.id.clone();
    let ws = store
        .write(move |w| {
            let repo = w.create_repo(NewRepo {
                name: "app".into(),
                path: "/app".into(),
                default_branch: "main".into(),
                ..Default::default()
            })?;
            let ws = w.create_workspace(NewWorkspace {
                section_id: Some(a_id),
                ..new_ws(&repo.id, "lisbon")
            })?;
            Ok(ws)
        })
        .unwrap();
    assert_eq!(ws.section_id.as_deref(), Some(a.id.as_str()));
    let del = store.read(|r| r.current_revision()).unwrap();
    let a_id = a.id.clone();
    store.write(move |w| sections::delete(w, &a_id)).unwrap();
    let changes = store.read(move |r| r.changes_since(del)).unwrap();
    assert_eq!(changes.deleted_section_ids, vec![a.id.clone()]);
    assert_eq!(changes.workspaces[0].section_id, None);
    let snap = store.read(|r| r.state_snapshot()).unwrap();
    assert_eq!(snap.sections.len(), 1);
}

#[test]
fn m3_tables_basic_crud() {
    let (_d, store) = open_temp();
    store
        .write(|w| {
            let repo = w.create_repo(NewRepo {
                name: "app".into(),
                path: "/app".into(),
                default_branch: "main".into(),
                ..Default::default()
            })?;
            let ws = w.create_workspace(new_ws(&repo.id, "lisbon"))?;
            let s = w.create_session(NewSession {
                workspace_id: ws.id.clone(),
                title: "Chat".into(),
                ..Default::default()
            })?;

            // env_vars / env_meta
            env_vars::set_var(w, EnvScope::User, None, "A", Some("1"), false)?;
            env_vars::set_var(w, EnvScope::Repo, Some(&repo.id), "T", Some("x"), true)?;
            env_vars::set_meta(
                w,
                EnvScope::Repo,
                Some(&repo.id),
                Some(&[".env".into()]),
                None,
            )?;
            let user = env_vars::get(w, EnvScope::User, None)?;
            assert_eq!(user.vars[0].value.as_deref(), Some("1"));
            let r = env_vars::get(w, EnvScope::Repo, Some(&repo.id))?;
            assert!(r.vars[0].secret && r.vars[0].value.is_none());
            assert_eq!(r.files, vec![".env".to_owned()]);
            env_vars::delete_var(w, EnvScope::User, None, "A")?;
            assert!(env_vars::get(w, EnvScope::User, None)?.vars.is_empty());
            env_vars::delete_repo(w, &repo.id)?;
            assert!(
                env_vars::get(w, EnvScope::Repo, Some(&repo.id))?
                    .files
                    .is_empty()
            );

            // review_comments
            let c = ReviewComment {
                id: "rc1".into(),
                workspace_id: ws.id.clone(),
                path: "a.ts".into(),
                line: 3,
                side: ReviewSide::New,
                line_text: "x".into(),
                body: "Rename".into(),
                author: CommentAuthor::Agent,
                session_id: Some(s.id.clone()),
                state: ReviewCommentState::Draft,
                content_hash: None,
                created_at: 1,
                updated_at: 1,
            };
            assert_eq!(review_comments::insert(w, &c)?, c);
            review_comments::update_body(w, "rc1", "Rename it")?;
            review_comments::set_state(w, &["rc1".into()], ReviewCommentState::Sent)?;
            let got = review_comments::get(w, "rc1")?;
            assert_eq!(
                (got.body.as_str(), got.state),
                ("Rename it", ReviewCommentState::Sent)
            );
            assert_eq!(review_comments::list(w, &ws.id)?.len(), 1);
            review_comments::delete(w, &["rc1".into()])?;
            assert!(review_comments::find(w, "rc1")?.is_none());

            // snippets
            let sn = snippets::save(w, None, "Review", Some("rev"), "Review this")?;
            assert!(snippets::save(w, None, "Dup", Some("rev"), "x").is_err());
            snippets::save(w, Some(&sn.id), "Review", None, "Review that")?;
            assert_eq!(snippets::list(w)?[0].body, "Review that");
            snippets::delete(w, &sn.id)?;
            assert!(snippets::list(w)?.is_empty());

            // mcp_servers
            let m = mx_proto::m3::agent::McpServer {
                id: "m1".into(),
                name: "linear".into(),
                url: "https://mcp.linear.app/mcp".into(),
                transport: Default::default(),
                auth: mx_proto::m3::agent::McpAuth::Oauth,
                header_names: vec!["X".into()],
                client_id: None,
                scope: Default::default(),
                repo_id: None,
                enabled: true,
                source: Default::default(),
                status: Default::default(),
                error: None,
                tool_count: Some(3),
                updated_at: 1,
                org_id: None,
                shadowed: None,
            };
            assert_eq!(mcp_servers::upsert(w, &m)?, m);
            assert_eq!(mcp_servers::list(w)?.len(), 1);
            mcp_servers::delete(w, "m1")?;
            assert!(mcp_servers::find(w, "m1")?.is_none());

            // background_tasks: the running count feeds Session.backgroundTasks.
            let t = BackgroundTask {
                id: "bt1".into(),
                kind: BackgroundTaskKind::Shell,
                description: "npm run dev".into(),
                state: BackgroundTaskState::Running,
                started_at: 1,
                ended_at: None,
                tool_use_id: Some("toolu_1".into()),
                output_file: None,
            };
            background_tasks::upsert(w, &s.id, &t)?;
            assert_eq!(w.get_session(&s.id)?.background_tasks, 1);
            background_tasks::upsert(
                w,
                &s.id,
                &BackgroundTask {
                    state: BackgroundTaskState::Completed,
                    ended_at: Some(2),
                    ..t.clone()
                },
            )?;
            assert_eq!(w.get_session(&s.id)?.background_tasks, 0);
            assert_eq!(
                background_tasks::find(w, &s.id, "bt1")?.unwrap().state,
                BackgroundTaskState::Completed
            );
            background_tasks::delete(w, &s.id, "bt1")?;
            assert!(background_tasks::list(w, &s.id)?.is_empty());

            // turn_usage
            let u = turn_usage::TurnUsageRow {
                session_id: s.id.clone(),
                turn_id: "t1".into(),
                workspace_id: ws.id.clone(),
                ts: 100,
                model: Some("opus".into()),
                tokens: TokenUsage {
                    input: 1,
                    output: 2,
                    cache_read: 3,
                    cache_write: 4,
                },
                cost_usd: 0.5,
            };
            turn_usage::upsert(w, &u)?;
            assert_eq!(turn_usage::list_since(w, 50)?, vec![u.clone()]);
            assert!(turn_usage::list_since(w, 101)?.is_empty());
            assert_eq!(turn_usage::find(w, &s.id, "t1")?, Some(u));
            turn_usage::delete_session(w, &s.id)?;

            // paired_devices
            let d = paired_devices::insert(w, "iPhone", &[1, 2, 3])?;
            assert!(paired_devices::insert(w, "Again", &[1, 2, 3]).is_err());
            paired_devices::mark(w, &d.device.id, true)?;
            assert!(
                paired_devices::find_by_key(w, &[1, 2, 3])?
                    .unwrap()
                    .device
                    .last_connected_at
                    .is_some()
            );
            paired_devices::revoke(w, &d.device.id)?;
            assert!(paired_devices::list_active(w)?.is_empty());
            Ok(())
        })
        .unwrap();
}

#[test]
fn migrate_up_and_down_fresh() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    assert_eq!(
        migrations::migrate_up(&mut conn).unwrap(),
        vec![1, 2, 3, 4, 5]
    );
    assert_eq!(migrations::migrate_to(&mut conn, 3).unwrap(), vec![5, 4]);
    assert_eq!(migrations::migrate_up(&mut conn).unwrap(), vec![4, 5]);
    assert_eq!(
        migrations::migrate_to(&mut conn, 0).unwrap(),
        vec![5, 4, 3, 2, 1]
    );
}
