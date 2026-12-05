//! `repos` and `repo_settings`.

use mx_proto::m3::lifecycle::RepoIcon;
use mx_proto::{Repo, RepoSettings, RepoSettingsPatch, WorkspaceState};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::codec::{from_json, object_entries, overlay, to_json};
use crate::error::{Result, StoreError, map_unique};
use crate::tx::{Queries, WriteTx};

/// A repo to add.
#[derive(Debug, Clone, Default)]
pub struct NewRepo {
    /// `None` generates a UUIDv7.
    pub id: Option<String>,
    pub name: String,
    /// realpath of the main checkout; unique.
    pub path: String,
    pub default_branch: String,
    pub remote_url: Option<String>,
    pub settings: RepoSettings,
    /// M3: the git remote used for fetch/push/PRs; `None` = `origin`.
    pub remote: Option<String>,
    /// M3.
    pub display_name: Option<String>,
}

/// A partial repo update (`repo.update`). `None` leaves a field unchanged.
#[derive(Debug, Clone, Default)]
pub struct RepoUpdate {
    pub name: Option<String>,
    pub default_branch: Option<String>,
    /// `Some(None)` clears the remote.
    pub remote_url: Option<Option<String>>,
    pub settings: Option<RepoSettingsPatch>,
    /// M3: `Some(None)` clears it.
    pub display_name: Option<Option<String>>,
    /// M3.
    pub hidden: Option<bool>,
    /// M3: `Some(None)` clears it (`repo.reorder`).
    pub sort_order: Option<Option<i64>>,
    /// M3.
    pub remote: Option<String>,
    /// M3: `Some(None)` removes the icon.
    pub icon: Option<Option<RepoIcon>>,
    /// M3 (lifecycle): `RepoSettings.importedFrom` (`repo.importSettings`).
    pub imported_from: Option<Option<String>>,
}

const COLS: &str = "id, name, path, default_branch, remote_url, created_at, updated_at,
    display_name, hidden, sort_order, remote, icon";

struct RawRepo {
    id: String,
    name: String,
    path: String,
    default_branch: String,
    remote_url: Option<String>,
    created_at: i64,
    updated_at: i64,
    display_name: Option<String>,
    hidden: bool,
    sort_order: Option<i64>,
    remote: String,
    icon: Option<String>,
}

fn raw(r: &Row<'_>) -> rusqlite::Result<RawRepo> {
    Ok(RawRepo {
        id: r.get(0)?,
        name: r.get(1)?,
        path: r.get(2)?,
        default_branch: r.get(3)?,
        remote_url: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
        display_name: r.get(7)?,
        hidden: r.get(8)?,
        sort_order: r.get(9)?,
        remote: r.get(10)?,
        icon: r.get(11)?,
    })
}

fn load_settings(conn: &Connection, repo_id: &str) -> Result<RepoSettings> {
    let mut stmt =
        conn.prepare_cached("SELECT key, value FROM repo_settings WHERE repo_id = ?1")?;
    let entries = stmt
        .query_map([repo_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_prefix_type = entries.iter().any(|(k, _)| k == "branchPrefixType");
    let has_actions = entries.iter().any(|(k, _)| k == "actions");
    let mut settings = overlay(&RepoSettings::default(), entries);
    // M3 read-time defaults for settings an M2 daemon stored (protocols §5.2).
    settings.apply_m3_defaults(has_prefix_type, has_actions);
    Ok(settings)
}

fn finish(conn: &Connection, r: RawRepo) -> Result<Repo> {
    let settings = load_settings(conn, &r.id)?;
    Ok(Repo {
        id: r.id,
        name: r.name,
        path: r.path,
        default_branch: r.default_branch,
        remote_url: r.remote_url,
        settings,
        created_at: r.created_at,
        updated_at: r.updated_at,
        display_name: r.display_name,
        hidden: r.hidden,
        sort_order: r.sort_order,
        remote: r.remote,
        // An icon that no longer decodes is dropped, not fatal.
        icon: r
            .icon
            .as_deref()
            .and_then(|s| from_json::<RepoIcon>("repos.icon", s).ok()),
    })
}

fn query(conn: &Connection, sql_where: &str, p: impl rusqlite::Params) -> Result<Vec<Repo>> {
    let sql = format!("SELECT {COLS} FROM repos {sql_where}");
    let mut stmt = conn.prepare_cached(&sql)?;
    let raws = stmt
        .query_map(p, raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(|r| finish(conn, r)).collect()
}

pub(crate) fn find(conn: &Connection, id: &str) -> Result<Option<Repo>> {
    let sql = format!("SELECT {COLS} FROM repos WHERE id = ?1");
    let r = conn.query_row(&sql, [id], raw).optional()?;
    r.map(|r| finish(conn, r)).transpose()
}

pub(crate) fn get(conn: &Connection, id: &str) -> Result<Repo> {
    find(conn, id)?.ok_or_else(|| StoreError::not_found("repo", id))
}

pub(crate) fn find_by_path(conn: &Connection, path: &str) -> Result<Option<Repo>> {
    let sql = format!("SELECT {COLS} FROM repos WHERE path = ?1");
    let r = conn.query_row(&sql, [path], raw).optional()?;
    r.map(|r| finish(conn, r)).transpose()
}

pub(crate) fn list(conn: &Connection) -> Result<Vec<Repo>> {
    query(conn, "ORDER BY created_at, id", [])
}

pub(crate) fn changed_since(conn: &Connection, since: u64) -> Result<Vec<Repo>> {
    query(
        conn,
        "WHERE revision > ?1 ORDER BY created_at, id",
        [since as i64],
    )
}

impl WriteTx<'_> {
    fn save_repo_settings(&mut self, repo_id: &str, settings: &RepoSettings) -> Result<()> {
        for (key, json) in object_entries("repo settings", settings)? {
            self.tx.execute(
                "INSERT INTO repo_settings (repo_id, key, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT (repo_id, key) DO UPDATE SET value = excluded.value",
                params![repo_id, key, json],
            )?;
        }
        Ok(())
    }

    /// Bumps a repo's revision and `updatedAt`.
    pub(crate) fn touch_repo(&mut self, id: &str) -> Result<()> {
        let rev = self.revision()? as i64;
        let n = self.tx.execute(
            "UPDATE repos SET revision = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, rev, self.now()],
        )?;
        if n == 0 {
            return Err(StoreError::not_found("repo", id));
        }
        Ok(())
    }

    /// Adds a repo. Fails with `Conflict` when its path is already registered.
    pub fn create_repo(&mut self, new: NewRepo) -> Result<Repo> {
        let id = new.id.unwrap_or_else(crate::new_id);
        let rev = self.revision()? as i64;
        let now = self.now();
        self.tx
            .execute(
                "INSERT INTO repos (id, name, path, default_branch, remote_url, next_workspace_number,
                                    created_at, updated_at, revision, remote, display_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    new.name,
                    new.path,
                    new.default_branch,
                    new.remote_url,
                    now,
                    rev,
                    new.remote.as_deref().unwrap_or(mx_proto::entities::DEFAULT_REMOTE),
                    new.display_name
                ],
            )
            .map_err(|e| map_unique(e, || format!("a repo at {} already exists", new.path)))?;
        self.save_repo_settings(&id, &new.settings)?;
        self.clear_tombstone("repo", &id)?;
        self.get_repo(&id)
    }

    /// `repo.update`.
    pub fn update_repo(&mut self, id: &str, update: RepoUpdate) -> Result<Repo> {
        let mut repo = self.get_repo(id)?;
        if let Some(name) = update.name {
            repo.name = name;
        }
        if let Some(b) = update.default_branch {
            repo.default_branch = b;
        }
        if let Some(r) = update.remote_url {
            repo.remote_url = r;
        }
        if let Some(v) = update.display_name {
            repo.display_name = v;
        }
        if let Some(v) = update.hidden {
            repo.hidden = v;
        }
        if let Some(v) = update.sort_order {
            repo.sort_order = v;
        }
        if let Some(v) = update.remote {
            repo.remote = v;
        }
        if let Some(v) = update.icon {
            repo.icon = v;
        }
        if update.settings.is_some() || update.imported_from.is_some() {
            if let Some(patch) = &update.settings {
                repo.settings.apply(patch);
            }
            if let Some(v) = update.imported_from {
                repo.settings.imported_from = v;
            }
            self.save_repo_settings(id, &repo.settings)?;
        }
        let icon = repo
            .icon
            .as_ref()
            .map(|i| to_json("repos.icon", i))
            .transpose()?;
        self.tx.execute(
            "UPDATE repos SET name = ?2, default_branch = ?3, remote_url = ?4, display_name = ?5,
                hidden = ?6, sort_order = ?7, remote = ?8, icon = ?9 WHERE id = ?1",
            params![
                id,
                repo.name,
                repo.default_branch,
                repo.remote_url,
                repo.display_name,
                repo.hidden,
                repo.sort_order,
                repo.remote,
                icon
            ],
        )?;
        self.touch_repo(id)?;
        self.get_repo(id)
    }

    /// `repo.remove`: deletes the repo with its (archived) workspaces and their
    /// sessions, recording tombstones for each. Fails with `InvalidState` while
    /// the repo has workspaces that are not archived.
    pub fn delete_repo(&mut self, id: &str) -> Result<()> {
        self.get_repo(id)?;
        let workspaces = self.list_workspaces(Some(id))?;
        if let Some(ws) = workspaces
            .iter()
            .find(|w| w.state != WorkspaceState::Archived)
        {
            return Err(StoreError::InvalidState(format!(
                "repo has an unarchived workspace ({})",
                ws.dir_name
            )));
        }
        // M4 projects: a member of a project, or of a live project
        // workspace, stays (the daemon explains which; this is the backstop).
        let in_project: i64 = self.tx.query_row(
            "SELECT COUNT(*) FROM project_repos WHERE repo_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        if in_project > 0 {
            return Err(StoreError::InvalidState(
                "repo is part of a project".to_owned(),
            ));
        }
        if let Some(ws) = self.list_workspaces(None)?.iter().find(|w| {
            w.state != WorkspaceState::Archived
                && w.members.iter().flatten().any(|m| m.repo_id == id)
        }) {
            return Err(StoreError::InvalidState(format!(
                "repo has an unarchived workspace ({})",
                ws.dir_name
            )));
        }
        for ws in &workspaces {
            for s in self.list_sessions(Some(&ws.id))? {
                self.tombstone("session", &s.id)?;
            }
            self.tombstone("workspace", &ws.id)?;
        }
        self.tombstone("repo", id)?;
        self.tx.execute("DELETE FROM repos WHERE id = ?1", [id])?;
        Ok(())
    }
}
