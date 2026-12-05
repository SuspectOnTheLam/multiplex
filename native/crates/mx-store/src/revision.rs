//! The global revision, tombstones and `state` deltas (§2.6, §2.7).

use mx_proto::local::StateGetResult;
use mx_proto::m3::Section;
use mx_proto::m4::Project;
use mx_proto::{EventBody, Repo, Session, Settings, Workspace};
use rusqlite::{Connection, params};

use crate::error::Result;
use crate::tx::WriteTx;
use crate::{repos, sessions, settings, workspaces};

/// Everything that changed after a revision.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StateChanges {
    /// The current revision (pass it as `since` next time).
    pub revision: u64,
    pub repos: Vec<Repo>,
    pub workspaces: Vec<Workspace>,
    pub sessions: Vec<Session>,
    /// Present when any settings key changed.
    pub settings: Option<Settings>,
    pub deleted_repo_ids: Vec<String>,
    pub deleted_workspace_ids: Vec<String>,
    pub deleted_session_ids: Vec<String>,
    /// M3.
    pub sections: Vec<Section>,
    /// M3.
    pub deleted_section_ids: Vec<String>,
    /// M4.
    pub projects: Vec<Project>,
    /// M4.
    pub deleted_project_ids: Vec<String>,
}

impl StateChanges {
    pub fn is_empty(&self) -> bool {
        self.repos.is_empty()
            && self.workspaces.is_empty()
            && self.sessions.is_empty()
            && self.settings.is_none()
            && self.sections.is_empty()
            && self.projects.is_empty()
            && !self.has_deletes()
    }

    pub fn has_deletes(&self) -> bool {
        !self.deleted_repo_ids.is_empty()
            || !self.deleted_workspace_ids.is_empty()
            || !self.deleted_session_ids.is_empty()
            || !self.deleted_section_ids.is_empty()
            || !self.deleted_project_ids.is_empty()
    }

    /// The `state` notifications for these changes: an `upsert` (if anything
    /// changed) followed by a `delete` (if anything was deleted).
    pub fn to_event_bodies(&self) -> Vec<EventBody> {
        fn some<T: Clone>(v: &[T]) -> Option<Vec<T>> {
            (!v.is_empty()).then(|| v.to_vec())
        }
        let mut out = Vec::new();
        if !self.repos.is_empty()
            || !self.workspaces.is_empty()
            || !self.sessions.is_empty()
            || self.settings.is_some()
            || !self.sections.is_empty()
            || !self.projects.is_empty()
        {
            out.push(EventBody::Upsert {
                revision: self.revision,
                repos: some(&self.repos),
                workspaces: some(&self.workspaces),
                sessions: some(&self.sessions),
                settings: self.settings.clone(),
                sections: some(&self.sections),
                projects: some(&self.projects),
            });
        }
        if self.has_deletes() {
            out.push(EventBody::Delete {
                revision: self.revision,
                repo_ids: some(&self.deleted_repo_ids),
                workspace_ids: some(&self.deleted_workspace_ids),
                session_ids: some(&self.deleted_session_ids),
                section_ids: some(&self.deleted_section_ids),
                project_ids: some(&self.deleted_project_ids),
            });
        }
        out
    }
}

pub(crate) fn current(conn: &Connection) -> Result<u64> {
    let r: i64 = conn.query_row(
        "SELECT revision FROM state_revision WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    Ok(r as u64)
}

fn tombstones(conn: &Connection, entity: &str, since: u64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM tombstones WHERE entity = ?1 AND revision > ?2 ORDER BY revision, id",
    )?;
    let ids = stmt
        .query_map(params![entity, since as i64], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}

pub(crate) fn changes_since(
    conn: &Connection,
    defaults: &Settings,
    since: u64,
) -> Result<StateChanges> {
    let settings = if settings::max_revision(conn)? > since {
        Some(settings::get(conn, defaults)?)
    } else {
        None
    };
    Ok(StateChanges {
        revision: current(conn)?,
        repos: repos::changed_since(conn, since)?,
        workspaces: workspaces::changed_since(conn, since)?,
        sessions: sessions::changed_since(conn, since)?,
        settings,
        deleted_repo_ids: tombstones(conn, "repo", since)?,
        deleted_workspace_ids: tombstones(conn, "workspace", since)?,
        deleted_session_ids: tombstones(conn, "session", since)?,
        sections: crate::m3::sections::changed_since(conn, since)?,
        deleted_section_ids: tombstones(conn, "section", since)?,
        projects: crate::m4::projects::changed_since(conn, since)?,
        deleted_project_ids: tombstones(conn, "project", since)?,
    })
}

pub(crate) fn snapshot(conn: &Connection, defaults: &Settings) -> Result<StateGetResult> {
    Ok(StateGetResult {
        revision: current(conn)?,
        repos: repos::list(conn)?,
        workspaces: workspaces::list(conn, None)?
            .into_iter()
            .map(|r| r.workspace)
            .collect(),
        sessions: sessions::list(conn, None)?
            .into_iter()
            .map(|r| r.session)
            .collect(),
        settings: settings::get(conn, defaults)?,
        sections: crate::m3::sections::list_conn(conn)?,
        projects: crate::m4::projects::list_conn(conn)?,
    })
}

impl WriteTx<'_> {
    /// Drops tombstones at or below `revision` (once every consumer has seen
    /// them). Returns how many were removed.
    pub fn prune_tombstones(&mut self, revision: u64) -> Result<usize> {
        Ok(self.tx.execute(
            "DELETE FROM tombstones WHERE revision <= ?1",
            [revision as i64],
        )?)
    }
}
