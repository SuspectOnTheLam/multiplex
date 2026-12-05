//! M4 store additions: migration 0005 (up, down, up again, and from an M3
//! database), the new session/workspace columns, projects in `state` and
//! deltas, and basic CRUD of every M4 table.

use mx_proto::m4::{AgentKind, MemberState, WorkspaceMember};
use mx_proto::{DiffStats, EventBody};
use mx_store::m4::artifact_publications::{self, ArtifactPublication};
use mx_store::m4::projects;
use mx_store::m4::team_shares::{self, TeamShare};
use mx_store::migrations::{self, LATEST_VERSION};
use mx_store::{
    NewRepo, NewSession, NewWorkspace, Queries, SessionPatch, Store, StoreError, StoreOptions,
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

fn repo(w: &mut mx_store::WriteTx<'_>, name: &str) -> mx_store::Result<mx_proto::Repo> {
    w.create_repo(NewRepo {
        name: name.into(),
        path: format!("/src/{name}"),
        default_branch: "main".into(),
        ..Default::default()
    })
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

fn member(repo_id: &str, dir: &str) -> WorkspaceMember {
    WorkspaceMember {
        repo_id: repo_id.into(),
        path: format!("/w/proj/lisbon/{dir}"),
        dir: dir.into(),
        branch: "me/lisbon".into(),
        base_branch: "main".into(),
        target_branch: None,
        state: MemberState::Ready,
        error: None,
        pr_url: None,
        pr: None,
        stats: Some(DiffStats {
            files: 1,
            additions: 2,
            deletions: 3,
        }),
    }
}

/// An M3 database (schema 4) with a repo, a workspace, a session and a
/// section tombstone.
fn m3_database(path: &std::path::Path) {
    let mut conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    assert_eq!(
        migrations::migrate_to(&mut conn, 4).unwrap(),
        vec![1, 2, 3, 4]
    );
    conn.execute_batch(
        "INSERT INTO repos (id, name, path, default_branch, created_at, updated_at, revision,
           next_workspace_number)
           VALUES ('r', 'app', '/src/app', 'main', 1, 1, 1, 2);
         INSERT INTO workspaces (id, repo_id, number, dir_name, title, branch, target_branch,
           base_commit, path, state, port_base, created_at, updated_at, revision, short_id)
           VALUES ('w1', 'r', 1, 'lisbon', 'Lisbon', 'b1', 'main', 'abc', '/w1', 'ready', 55000,
             10, 10, 1, 1);
         INSERT INTO sessions (id, workspace_id, title, status, permission_mode, created_at,
           updated_at, revision)
           VALUES ('s1', 'w1', 'Chat', 'idle', 'default', 11, 12, 1);
         INSERT INTO tombstones (entity, id, revision) VALUES ('section', 'gone', 1);
         UPDATE state_revision SET revision = 1;",
    )
    .unwrap();
}

#[test]
fn migration_0005_from_an_m3_database_down_and_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.db");
    m3_database(&path);
    let store = Store::open_with(&path, options()).unwrap();
    let state = store.read(|r| r.state_snapshot()).unwrap();
    assert!(state.projects.is_empty());
    let ws = &state.workspaces[0];
    assert_eq!(
        (&ws.project_id, &ws.members, &ws.stack_parent_id),
        (&None, &None, &None)
    );
    let s = &state.sessions[0];
    assert_eq!(s.agent, AgentKind::Claude);
    assert_eq!(s.compacting, None);
    // The section tombstone survived the tombstones rebuild.
    let changes = store.read(|r| r.changes_since(0)).unwrap();
    assert_eq!(changes.deleted_section_ids, vec!["gone".to_owned()]);

    // A project tombstone is storable after the rebuild.
    store
        .write(|w| {
            let b = repo(w, "web")?;
            let p = projects::create(w, "Stack", &["r".to_owned(), b.id])?;
            projects::delete(w, &p.id)
        })
        .unwrap();
    drop(store);

    let mut conn = Connection::open(&path).unwrap();
    assert_eq!(migrations::user_version(&conn).unwrap(), LATEST_VERSION);
    assert_eq!(migrations::migrate_to(&mut conn, 4).unwrap(), vec![5]);
    for (table, col) in [
        ("sessions", "compacting"),
        ("workspaces", "project_id"),
        ("workspaces", "members"),
        ("workspaces", "stack_parent_id"),
    ] {
        assert!(
            conn.prepare(&format!("SELECT {col} FROM {table}")).is_err(),
            "{table}.{col}"
        );
    }
    for t in [
        "projects",
        "project_repos",
        "artifact_publications",
        "team_shares",
    ] {
        assert!(conn.prepare(&format!("SELECT * FROM {t}")).is_err(), "{t}");
    }
    let tomb = |c: &Connection, e: &str| -> i64 {
        c.query_row(
            "SELECT COUNT(*) FROM tombstones WHERE entity = ?1",
            [e],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(tomb(&conn, "project"), 0);
    assert_eq!(tomb(&conn, "section"), 1);
    // Rows stay.
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    // And up again.
    assert_eq!(migrations::migrate_up(&mut conn).unwrap(), vec![5]);
    assert_eq!(tomb(&conn, "section"), 1);
}

#[test]
fn migrate_up_down_up_fresh() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    assert_eq!(
        migrations::migrate_up(&mut conn).unwrap(),
        vec![1, 2, 3, 4, 5]
    );
    assert_eq!(migrations::migrate_to(&mut conn, 4).unwrap(), vec![5]);
    assert_eq!(migrations::migrate_up(&mut conn).unwrap(), vec![5]);
}

#[test]
fn projects_are_part_of_state_and_deltas() {
    let (_d, store) = open_temp();
    let (a, b, c) = store
        .write(|w| Ok((repo(w, "api")?.id, repo(w, "web")?.id, repo(w, "docs")?.id)))
        .unwrap();
    let rev0 = store.read(|r| r.current_revision()).unwrap();
    let ab = vec![a.clone(), b.clone()];
    let p = {
        let ids = ab.clone();
        store
            .write(move |w| projects::create(w, "Shop", &ids))
            .unwrap()
    };
    assert_eq!(p.repo_ids, ab);

    // Duplicate names (case-insensitive) conflict; unknown repos are not found.
    let ids = ab.clone();
    let dup = store.write(move |w| projects::create(w, "shop", &ids));
    assert!(matches!(dup, Err(StoreError::Conflict(_))), "{dup:?}");
    let ids = vec![a.clone(), "nope".to_owned()];
    let missing = store.write(move |w| projects::create(w, "Other", &ids));
    assert!(
        matches!(missing, Err(StoreError::NotFound { .. })),
        "{missing:?}"
    );

    let changes = store.read(move |r| r.changes_since(rev0)).unwrap();
    assert_eq!(changes.projects, vec![p.clone()]);
    let bodies = changes.to_event_bodies();
    assert!(matches!(&bodies[0], EventBody::Upsert { projects: Some(ps), .. } if ps.len() == 1));

    // Update: reorder and add a repo, rename.
    let rev1 = store.read(|r| r.current_revision()).unwrap();
    let bac = vec![b.clone(), a.clone(), c.clone()];
    let p2 = {
        let (pid, ids) = (p.id.clone(), bac.clone());
        store
            .write(move |w| projects::update(w, &pid, Some("Storefront"), Some(&ids)))
            .unwrap()
    };
    assert_eq!(p2.name, "Storefront");
    assert_eq!(p2.repo_ids, bac);
    assert_eq!(
        store
            .read(|r| projects::find_by_name(r, "STOREFRONT"))
            .unwrap()
            .map(|p| p.id),
        Some(p.id.clone())
    );
    assert_eq!(
        store.read(move |r| r.changes_since(rev1)).unwrap().projects,
        vec![p2.clone()]
    );
    let snap = store.read(|r| r.state_snapshot()).unwrap();
    assert_eq!(snap.projects, vec![p2]);

    // A project workspace carries the project id and its members.
    let ws = {
        let (pid, a, b) = (p.id.clone(), a.clone(), b.clone());
        store
            .write(move |w| {
                w.create_workspace(NewWorkspace {
                    project_id: Some(pid),
                    members: Some(vec![member(&a, "api"), member(&b, "web")]),
                    ..new_ws(&a, "lisbon")
                })
            })
            .unwrap()
    };
    assert_eq!(ws.project_id.as_deref(), Some(p.id.as_str()));
    let members = ws.members.clone().unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(members[1].dir, "web");
    assert_eq!(members[0].stats, None, "live fields are not persisted");
    let pid = p.id.clone();
    assert_eq!(
        store
            .read(move |r| projects::workspace_ids(r, &pid))
            .unwrap(),
        vec![ws.id.clone()]
    );

    // Delete: tombstone in deltas, repos rows gone.
    let rev2 = store.read(|r| r.current_revision()).unwrap();
    let pid = p.id.clone();
    store.write(move |w| projects::delete(w, &pid)).unwrap();
    let changes = store.read(move |r| r.changes_since(rev2)).unwrap();
    assert_eq!(changes.deleted_project_ids, vec![p.id.clone()]);
    assert!(matches!(
        changes.to_event_bodies().last(),
        Some(EventBody::Delete { project_ids: Some(ids), .. }) if ids == &vec![p.id.clone()]
    ));
    assert!(store.read(|r| projects::list(r)).unwrap().is_empty());
}

#[test]
fn workspace_and_session_m4_columns() {
    let (_d, store) = open_temp();
    let (ws, parent, s) = store
        .write(|w| {
            let r = repo(w, "app")?;
            let parent = w.create_workspace(new_ws(&r.id, "oslo"))?;
            let ws = w.create_workspace(NewWorkspace {
                stack_parent_id: Some(parent.id.clone()),
                ..new_ws(&r.id, "rome")
            })?;
            let s = w.create_session(NewSession {
                workspace_id: ws.id.clone(),
                title: "Codex".into(),
                agent: AgentKind::Codex,
                ..Default::default()
            })?;
            Ok((ws, parent, s))
        })
        .unwrap();
    assert_eq!(ws.stack_parent_id.as_deref(), Some(parent.id.as_str()));
    assert_eq!(s.agent, AgentKind::Codex);
    assert_eq!(s.compacting, None);

    // compacting: set, read back, cleared for all.
    let sid = s.id.clone();
    let s2 = store
        .write(move |w| {
            w.update_session(
                &sid,
                SessionPatch {
                    compacting: Some(true),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(s2.compacting, Some(true));
    let rev = store.read(|r| r.current_revision()).unwrap();
    let cleared = store.write(|w| w.clear_all_compacting()).unwrap();
    assert_eq!(cleared, vec![s.id.clone()]);
    let changes = store.read(|r| r.changes_since(rev)).unwrap();
    assert_eq!(changes.sessions.len(), 1);
    assert_eq!(changes.sessions[0].compacting, None);
    assert!(
        store
            .write(|w| w.clear_all_compacting())
            .unwrap()
            .is_empty()
    );

    // Workspace patch: detach from the stack, add members, then clear them.
    let wid = ws.id.clone();
    let ws2 = store
        .write(move |w| {
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    stack_parent_id: Some(None),
                    members: Some(Some(vec![member("r1", "api")])),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(ws2.stack_parent_id, None);
    assert_eq!(ws2.members.as_ref().map(Vec::len), Some(1));
    let wid = ws.id.clone();
    let ws3 = store
        .write(move |w| {
            w.update_workspace(
                &wid,
                WorkspacePatch {
                    members: Some(None),
                    ..Default::default()
                },
            )
        })
        .unwrap();
    assert_eq!(ws3.members, None);
}

#[test]
fn artifact_publications_and_team_shares_crud() {
    let (_d, store) = open_temp();
    store
        .write(|w| {
            let r = repo(w, "app")?;
            let ws = w.create_workspace(new_ws(&r.id, "lisbon"))?;

            // artifact_publications
            let mut p = ArtifactPublication {
                workspace_id: ws.id.clone(),
                path: ".multiplex/report.html".into(),
                artifact_id: "a1".into(),
                version: 1,
                visibility: "private".into(),
                url: "https://example.test/a/a1".into(),
                updated_at: 5,
            };
            artifact_publications::upsert(w, &p)?;
            p.version = 2;
            p.visibility = "org".into();
            artifact_publications::upsert(w, &p)?;
            assert_eq!(
                artifact_publications::get(w, &ws.id, &p.path)?,
                Some(p.clone())
            );
            assert_eq!(
                artifact_publications::find_by_artifact(w, "a1")?,
                Some(p.clone())
            );
            assert_eq!(artifact_publications::list(w, Some(&ws.id))?.len(), 1);
            assert_eq!(artifact_publications::list(w, None)?.len(), 1);
            assert_eq!(artifact_publications::delete_by_artifact(w, "a1")?, 1);
            assert!(artifact_publications::list(w, None)?.is_empty());

            // team_shares
            let share = TeamShare {
                workspace_id: ws.id.clone(),
                share_id: "sh1".into(),
                org_id: "o1".into(),
                access: "org".into(),
                snapshot_at: None,
            };
            team_shares::upsert(w, &share)?;
            assert!(team_shares::set_snapshot_at(w, &ws.id, 99)?);
            let got = team_shares::get(w, &ws.id)?.unwrap();
            assert_eq!(got.snapshot_at, Some(99));
            assert_eq!(
                team_shares::find_by_share(w, "sh1")?.map(|s| s.workspace_id),
                Some(ws.id.clone())
            );
            assert_eq!(team_shares::list(w, Some("o1"))?.len(), 1);
            assert!(team_shares::list(w, Some("o2"))?.is_empty());
            // A share of an unknown workspace is refused.
            assert!(
                team_shares::upsert(
                    w,
                    &TeamShare {
                        workspace_id: "nope".into(),
                        ..share.clone()
                    }
                )
                .is_err()
            );
            // Shares cascade with their workspace.
            w.delete_workspace(&ws.id)?;
            assert!(team_shares::list(w, None)?.is_empty());
            assert!(!team_shares::delete(w, &ws.id)?);
            Ok(())
        })
        .unwrap();
}

#[test]
fn internal_mcp_keys_are_not_settings() {
    let (_d, store) = open_temp();
    let rev = store.read(|r| r.current_revision()).unwrap();
    store
        .write(|w| {
            w.put_internal(
                mx_proto::m4::shared::internal_keys::MCP_ORG_DISABLED,
                "[\"x\"]",
            )?;
            w.put_internal(
                &mx_proto::m4::shared::internal_keys::org_settings("o1"),
                "{}",
            )
        })
        .unwrap();
    let changes = store.read(|r| r.changes_since(rev)).unwrap();
    assert!(changes.is_empty(), "{changes:?}");
    assert_eq!(
        store
            .read(|r| r.get_internal("mcp.orgDisabled"))
            .unwrap()
            .as_deref(),
        Some("[\"x\"]")
    );
    let settings = store.read(|r| r.get_settings()).unwrap();
    assert_eq!(settings.m4, mx_proto::m4::SettingsM4::default());
}
