//! `workspaces`: worktrees with a lifecycle state, a per-repo number and ports.

use mx_proto::m3::WorkspaceStatusLabel;
use mx_proto::m3::git::LinkedPr;
use mx_proto::m3::lifecycle::{SetupRun, WorkspaceIntro, WorkspaceSource};
use mx_proto::{
    DiffStats, PrSummary, Workspace, WorkspaceFailure, WorkspaceMember, WorkspaceState, port_base,
    repo_key,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::codec::{enum_str, from_json, parse_enum, to_json, u32_col};
use crate::error::{Result, StoreError, map_unique};
use crate::tx::{Queries, WriteTx};

/// A workspace plus the columns that are not part of the wire entity.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceRecord {
    pub workspace: Workspace,
    /// The daemon's resumable lifecycle step (e.g. `"worktreeAdded"`), free-form.
    pub lifecycle_step: Option<String>,
    /// When the workspace last became `archived`.
    pub archived_at: Option<i64>,
    /// M3: a PR number the user unlinked (`workspace.prUnlink`); branch
    /// matching skips it.
    pub unlinked_pr_number: Option<u64>,
}

/// A workspace to create. The store allocates `number` (per-repo counter,
/// never reused) and derives `portBase` from it (§2.3 Ports).
#[derive(Debug, Clone)]
pub struct NewWorkspace {
    /// `None` generates a UUIDv7.
    pub id: Option<String>,
    pub repo_id: String,
    pub dir_name: String,
    pub title: String,
    pub branch: String,
    pub target_branch: String,
    pub base_commit: String,
    pub path: String,
    pub state: WorkspaceState,
    pub lifecycle_step: Option<String>,
    /// M3.
    pub source: Option<WorkspaceSource>,
    /// M3.
    pub intro: Option<WorkspaceIntro>,
    /// M3.
    pub setup: Option<SetupRun>,
    /// M3: false for a placeholder branch awaiting auto-rename.
    pub branch_named: bool,
    /// M3.
    pub section_id: Option<String>,
    /// M3.
    pub linked_pr: Option<LinkedPr>,
    /// M4 (lifecycle): a project workspace's project.
    pub project_id: Option<String>,
    /// M4 (lifecycle): project members (persisted fields only).
    pub members: Option<Vec<WorkspaceMember>>,
    /// M4 (git): stacked on that workspace's branch.
    pub stack_parent_id: Option<String>,
}

impl Default for NewWorkspace {
    fn default() -> Self {
        NewWorkspace {
            id: None,
            repo_id: String::new(),
            dir_name: String::new(),
            title: String::new(),
            branch: String::new(),
            target_branch: String::new(),
            base_commit: String::new(),
            path: String::new(),
            state: WorkspaceState::Initializing,
            lifecycle_step: None,
            source: None,
            intro: None,
            setup: None,
            branch_named: true,
            section_id: None,
            linked_pr: None,
            project_id: None,
            members: None,
            stack_parent_id: None,
        }
    }
}

/// A partial workspace update. `None` leaves a field unchanged; for optional
/// fields `Some(None)` clears them.
#[derive(Debug, Clone, Default)]
pub struct WorkspacePatch {
    pub title: Option<String>,
    pub branch: Option<String>,
    pub target_branch: Option<String>,
    pub base_commit: Option<String>,
    pub path: Option<String>,
    /// Moving to `archived` stamps `archived_at`; any other state clears it.
    pub state: Option<WorkspaceState>,
    pub failure: Option<Option<WorkspaceFailure>>,
    pub active_session_id: Option<Option<String>>,
    pub stats: Option<Option<DiffStats>>,
    pub pr_url: Option<Option<String>>,
    pub lifecycle_step: Option<Option<String>>,
    /// M2: `Some(Some(ts))` pins, `Some(None)` unpins.
    pub pinned_at: Option<Option<i64>>,
    /// M2: the PR poller's summary.
    pub pr: Option<Option<PrSummary>>,
    /// M3: the manual status.
    pub status: Option<Option<WorkspaceStatusLabel>>,
    pub section_id: Option<Option<String>>,
    pub sort_order: Option<Option<i64>>,
    /// M3: chat tabs in order.
    pub open_session_ids: Option<Vec<String>>,
    pub source: Option<Option<WorkspaceSource>>,
    pub intro: Option<Option<WorkspaceIntro>>,
    pub setup: Option<Option<SetupRun>>,
    pub linked_pr: Option<Option<LinkedPr>>,
    pub unlinked_pr_number: Option<Option<u64>>,
    pub branch_named: Option<bool>,
    /// M3 (lifecycle): a new folder name (PATH_OCCUPIED retry, root move).
    pub dir_name: Option<String>,
    /// M4 (lifecycle).
    pub project_id: Option<Option<String>>,
    /// M4 (lifecycle): stored without the live `pr`/`stats`.
    pub members: Option<Option<Vec<WorkspaceMember>>>,
    /// M4 (git).
    pub stack_parent_id: Option<Option<String>>,
}

const COLS: &str =
    "id, repo_id, number, dir_name, title, branch, target_branch, base_commit, path, state,
    failure_phase, failure_code, failure_message, port_base, active_session_id,
    stats_files, stats_additions, stats_deletions, pr_url, lifecycle_step, archived_at,
    created_at, updated_at, revision, pinned_at, pr_summary,
    short_id, status, section_id, sort_order, open_session_ids, source, intro, setup,
    linked_pr, unlinked_pr_number, branch_named,
    EXISTS (SELECT 1 FROM sessions s WHERE s.workspace_id = workspaces.id
            AND s.unread = 1 AND s.closed_at IS NULL),
    project_id, members, stack_parent_id";

struct Raw {
    id: String,
    repo_id: String,
    number: i64,
    dir_name: String,
    title: String,
    branch: String,
    target_branch: String,
    base_commit: String,
    path: String,
    state: String,
    failure_phase: Option<String>,
    failure_code: Option<String>,
    failure_message: Option<String>,
    port_base: i64,
    active_session_id: Option<String>,
    stats: (Option<i64>, Option<i64>, Option<i64>),
    pr_url: Option<String>,
    lifecycle_step: Option<String>,
    archived_at: Option<i64>,
    created_at: i64,
    updated_at: i64,
    revision: i64,
    pinned_at: Option<i64>,
    pr_summary: Option<String>,
    short_id: Option<i64>,
    status: Option<String>,
    section_id: Option<String>,
    sort_order: Option<i64>,
    open_session_ids: String,
    source: Option<String>,
    intro: Option<String>,
    setup: Option<String>,
    linked_pr: Option<String>,
    unlinked_pr_number: Option<i64>,
    branch_named: bool,
    unread: bool,
    project_id: Option<String>,
    members: Option<String>,
    stack_parent_id: Option<String>,
}

fn raw(r: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: r.get(0)?,
        repo_id: r.get(1)?,
        number: r.get(2)?,
        dir_name: r.get(3)?,
        title: r.get(4)?,
        branch: r.get(5)?,
        target_branch: r.get(6)?,
        base_commit: r.get(7)?,
        path: r.get(8)?,
        state: r.get(9)?,
        failure_phase: r.get(10)?,
        failure_code: r.get(11)?,
        failure_message: r.get(12)?,
        port_base: r.get(13)?,
        active_session_id: r.get(14)?,
        stats: (r.get(15)?, r.get(16)?, r.get(17)?),
        pr_url: r.get(18)?,
        lifecycle_step: r.get(19)?,
        archived_at: r.get(20)?,
        created_at: r.get(21)?,
        updated_at: r.get(22)?,
        revision: r.get(23)?,
        pinned_at: r.get(24)?,
        pr_summary: r.get(25)?,
        short_id: r.get(26)?,
        status: r.get(27)?,
        section_id: r.get(28)?,
        sort_order: r.get(29)?,
        open_session_ids: r.get(30)?,
        source: r.get(31)?,
        intro: r.get(32)?,
        setup: r.get(33)?,
        linked_pr: r.get(34)?,
        unlinked_pr_number: r.get(35)?,
        branch_named: r.get(36)?,
        unread: r.get(37)?,
        project_id: r.get(38)?,
        members: r.get(39)?,
        stack_parent_id: r.get(40)?,
    })
}

/// Decodes an optional JSON column; a value that no longer decodes is
/// dropped (logged by the caller's next write), never fatal.
fn opt_json<T: serde::de::DeserializeOwned>(column: &str, v: Option<&str>) -> Option<T> {
    v.and_then(|s| from_json::<T>(column, s).ok())
}

fn json_col<T: serde::Serialize>(column: &str, v: Option<&T>) -> Result<Option<String>> {
    v.map(|x| to_json(column, x)).transpose()
}

/// M4: the `members` column (persisted fields only; `pr`/`stats` are live).
fn members_col(v: Option<&[WorkspaceMember]>) -> Result<Option<String>> {
    v.map(|m| {
        let persisted: Vec<WorkspaceMember> = m.iter().map(WorkspaceMember::persisted).collect();
        to_json("workspaces.members", &persisted)
    })
    .transpose()
}

impl Raw {
    fn into_record(self) -> Result<WorkspaceRecord> {
        let failure = match (self.failure_phase, self.failure_code) {
            (Some(phase), Some(code)) => Some(WorkspaceFailure {
                phase,
                code,
                message: self.failure_message.unwrap_or_default(),
            }),
            _ => None,
        };
        let stats = match self.stats {
            (Some(f), Some(a), Some(d)) => Some(DiffStats {
                files: u32_col("stats_files", f)?,
                additions: u32_col("stats_additions", a)?,
                deletions: u32_col("stats_deletions", d)?,
            }),
            _ => None,
        };
        let port_base = u16::try_from(self.port_base)
            .map_err(|_| StoreError::Corrupt(format!("port_base = {}", self.port_base)))?;
        Ok(WorkspaceRecord {
            workspace: Workspace {
                id: self.id,
                repo_id: self.repo_id,
                number: u32_col("number", self.number)?,
                dir_name: self.dir_name,
                title: self.title,
                branch: self.branch,
                target_branch: self.target_branch,
                base_commit: self.base_commit,
                path: self.path,
                state: parse_enum("workspaces.state", &self.state)?,
                failure,
                port_base,
                active_session_id: self.active_session_id,
                stats,
                pr_url: self.pr_url,
                pinned_at: self.pinned_at,
                // A summary that no longer decodes is dropped, not fatal: the
                // poller writes a fresh one.
                pr: self
                    .pr_summary
                    .as_deref()
                    .and_then(|s| from_json::<PrSummary>("workspaces.pr_summary", s).ok()),
                created_at: self.created_at,
                updated_at: self.updated_at,
                revision: self.revision as u64,
                short_id: self
                    .short_id
                    .and_then(|v| u64::try_from(v).ok())
                    .unwrap_or(0),
                status: self
                    .status
                    .as_deref()
                    .map(|v| parse_enum("workspaces.status", v))
                    .transpose()?,
                section_id: self.section_id,
                sort_order: self.sort_order,
                unread: self.unread,
                open_session_ids: from_json("workspaces.open_session_ids", &self.open_session_ids)
                    .unwrap_or_default(),
                source: opt_json("workspaces.source", self.source.as_deref()),
                intro: opt_json("workspaces.intro", self.intro.as_deref()),
                setup: opt_json("workspaces.setup", self.setup.as_deref()),
                run: None,
                spotlight: None,
                linked_pr: opt_json("workspaces.linked_pr", self.linked_pr.as_deref()),
                branch_named: self.branch_named,
                archived_at: self.archived_at,
                project_id: self.project_id,
                members: opt_json("workspaces.members", self.members.as_deref()),
                stack_parent_id: self.stack_parent_id,
            },
            lifecycle_step: self.lifecycle_step,
            archived_at: self.archived_at,
            unlinked_pr_number: self.unlinked_pr_number.and_then(|v| u64::try_from(v).ok()),
        })
    }
}

fn query(
    conn: &Connection,
    sql_where: &str,
    p: impl rusqlite::Params,
) -> Result<Vec<WorkspaceRecord>> {
    let sql = format!("SELECT {COLS} FROM workspaces {sql_where}");
    let mut stmt = conn.prepare_cached(&sql)?;
    let raws = stmt
        .query_map(p, raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    raws.into_iter().map(Raw::into_record).collect()
}

pub(crate) fn find(conn: &Connection, id: &str) -> Result<Option<WorkspaceRecord>> {
    let sql = format!("SELECT {COLS} FROM workspaces WHERE id = ?1");
    conn.query_row(&sql, [id], raw)
        .optional()?
        .map(Raw::into_record)
        .transpose()
}

pub(crate) fn get(conn: &Connection, id: &str) -> Result<WorkspaceRecord> {
    find(conn, id)?.ok_or_else(|| StoreError::not_found("workspace", id))
}

pub(crate) fn list(conn: &Connection, repo_id: Option<&str>) -> Result<Vec<WorkspaceRecord>> {
    match repo_id {
        Some(r) => query(conn, "WHERE repo_id = ?1 ORDER BY created_at, number", [r]),
        None => query(conn, "ORDER BY created_at, id", []),
    }
}

pub(crate) fn archived_before(conn: &Connection, ts: i64) -> Result<Vec<WorkspaceRecord>> {
    query(
        conn,
        "WHERE state = 'archived' AND archived_at IS NOT NULL AND archived_at < ?1 ORDER BY archived_at",
        [ts],
    )
}

pub(crate) fn changed_since(conn: &Connection, since: u64) -> Result<Vec<Workspace>> {
    Ok(query(
        conn,
        "WHERE revision > ?1 ORDER BY created_at, id",
        [since as i64],
    )?
    .into_iter()
    .map(|r| r.workspace)
    .collect())
}

impl WriteTx<'_> {
    /// Creates a workspace, allocating its number and port base.
    pub fn create_workspace(&mut self, new: NewWorkspace) -> Result<Workspace> {
        let repo = self.get_repo(&new.repo_id)?;
        let number: i64 = self.tx.query_row(
            "UPDATE repos SET next_workspace_number = next_workspace_number + 1 WHERE id = ?1
             RETURNING next_workspace_number - 1",
            [&new.repo_id],
            |r| r.get(0),
        )?;
        let number_u32 = u32_col("number", number)?;
        let key = repo_key(repo.remote_url.as_deref(), &repo.name);
        let ports = port_base(number_u32, &key);
        let id = new.id.unwrap_or_else(crate::new_id);
        let rev = self.revision()? as i64;
        let now = self.now();
        let archived_at = (new.state == WorkspaceState::Archived).then_some(now);
        let short_id = self.next_short_id()?;
        let source = json_col("workspaces.source", new.source.as_ref())?;
        let intro = json_col("workspaces.intro", new.intro.as_ref())?;
        let setup = json_col("workspaces.setup", new.setup.as_ref())?;
        let linked_pr = json_col("workspaces.linked_pr", new.linked_pr.as_ref())?;
        let members = members_col(new.members.as_deref())?;
        self.tx
            .execute(
                "INSERT INTO workspaces (id, repo_id, number, dir_name, title, branch, target_branch,
                    base_commit, path, state, port_base, lifecycle_step, archived_at,
                    created_at, updated_at, revision, short_id, source, intro, setup,
                    branch_named, section_id, linked_pr, project_id, members, stack_parent_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?15,
                    ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)",
                params![
                    id,
                    new.repo_id,
                    number,
                    new.dir_name,
                    new.title,
                    new.branch,
                    new.target_branch,
                    new.base_commit,
                    new.path,
                    enum_str(&new.state),
                    ports as i64,
                    new.lifecycle_step,
                    archived_at,
                    now,
                    rev,
                    short_id,
                    source,
                    intro,
                    setup,
                    new.branch_named,
                    new.section_id,
                    linked_pr,
                    new.project_id,
                    members,
                    new.stack_parent_id
                ],
            )
            .map_err(|e| {
                map_unique(e, || {
                    format!("workspace dir name {:?} is already used in this repo", new.dir_name)
                })
            })?;
        self.clear_tombstone("workspace", &id)?;
        self.get_workspace(&id)
    }

    /// The next global `shortId` (M3): one more than both the largest
    /// assigned id and the stored counter, so ids are never reused after a
    /// delete. Call inside the creating transaction.
    fn next_short_id(&mut self) -> Result<i64> {
        let max: Option<i64> =
            self.tx
                .query_row("SELECT MAX(short_id) FROM workspaces", [], |r| r.get(0))?;
        let seq = self
            .get_internal(SHORT_ID_SEQ)?
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let next = max.unwrap_or(0).max(seq) + 1;
        self.put_internal(SHORT_ID_SEQ, &next.to_string())?;
        Ok(next)
    }

    /// Applies a partial update, bumps the revision and returns the workspace.
    pub fn update_workspace(&mut self, id: &str, patch: WorkspacePatch) -> Result<Workspace> {
        let WorkspaceRecord {
            workspace: mut ws,
            mut lifecycle_step,
            mut archived_at,
            mut unlinked_pr_number,
        } = workspaces_get(self, id)?;
        if let Some(v) = patch.title {
            ws.title = v;
        }
        if let Some(v) = patch.branch {
            ws.branch = v;
        }
        if let Some(v) = patch.target_branch {
            ws.target_branch = v;
        }
        if let Some(v) = patch.base_commit {
            ws.base_commit = v;
        }
        if let Some(v) = patch.path {
            ws.path = v;
        }
        if let Some(state) = patch.state {
            if state == WorkspaceState::Archived {
                if ws.state != WorkspaceState::Archived || archived_at.is_none() {
                    archived_at = Some(self.now());
                }
            } else {
                archived_at = None;
            }
            ws.state = state;
        }
        if let Some(v) = patch.failure {
            ws.failure = v;
        }
        if let Some(v) = patch.active_session_id {
            ws.active_session_id = v;
        }
        if let Some(v) = patch.stats {
            ws.stats = v;
        }
        if let Some(v) = patch.pr_url {
            ws.pr_url = v;
        }
        if let Some(v) = patch.lifecycle_step {
            lifecycle_step = v;
        }
        if let Some(v) = patch.pinned_at {
            ws.pinned_at = v;
        }
        if let Some(v) = patch.pr {
            ws.pr = v;
        }
        if let Some(v) = patch.status {
            ws.status = v;
        }
        if let Some(v) = patch.section_id {
            ws.section_id = v;
        }
        if let Some(v) = patch.sort_order {
            ws.sort_order = v;
        }
        if let Some(v) = patch.open_session_ids {
            ws.open_session_ids = v;
        }
        if let Some(v) = patch.source {
            ws.source = v;
        }
        if let Some(v) = patch.intro {
            ws.intro = v;
        }
        if let Some(v) = patch.setup {
            ws.setup = v;
        }
        if let Some(v) = patch.linked_pr {
            ws.linked_pr = v;
        }
        if let Some(v) = patch.unlinked_pr_number {
            unlinked_pr_number = v;
        }
        if let Some(v) = patch.branch_named {
            ws.branch_named = v;
        }
        if let Some(v) = patch.dir_name {
            ws.dir_name = v;
        }
        if let Some(v) = patch.project_id {
            ws.project_id = v;
        }
        if let Some(v) = patch.members {
            ws.members = v;
        }
        if let Some(v) = patch.stack_parent_id {
            ws.stack_parent_id = v;
        }
        let members = members_col(ws.members.as_deref())?;
        let open_ids = to_json("workspaces.open_session_ids", &ws.open_session_ids)?;
        let source = json_col("workspaces.source", ws.source.as_ref())?;
        let intro = json_col("workspaces.intro", ws.intro.as_ref())?;
        let setup = json_col("workspaces.setup", ws.setup.as_ref())?;
        let linked_pr = json_col("workspaces.linked_pr", ws.linked_pr.as_ref())?;
        let status = ws.status.map(|s| s.as_str());
        let unlinked = unlinked_pr_number.map(|n| n as i64);
        let pr_json = ws
            .pr
            .as_ref()
            .map(|p| to_json("workspaces.pr_summary", p))
            .transpose()?;
        let rev = self.revision()? as i64;
        let now = self.now();
        let (fp, fc, fm) = match &ws.failure {
            Some(f) => (Some(&f.phase), Some(&f.code), Some(&f.message)),
            None => (None, None, None),
        };
        let (sf, sa, sd) = match ws.stats {
            Some(s) => (Some(s.files), Some(s.additions), Some(s.deletions)),
            None => (None, None, None),
        };
        self.tx.execute(
            "UPDATE workspaces SET title = ?2, branch = ?3, target_branch = ?4, base_commit = ?5,
                path = ?6, state = ?7, failure_phase = ?8, failure_code = ?9, failure_message = ?10,
                active_session_id = ?11, stats_files = ?12, stats_additions = ?13,
                stats_deletions = ?14, pr_url = ?15, lifecycle_step = ?16, archived_at = ?17,
                updated_at = ?18, revision = ?19, pinned_at = ?20, pr_summary = ?21,
                status = ?22, section_id = ?23, sort_order = ?24, open_session_ids = ?25,
                source = ?26, intro = ?27, setup = ?28, linked_pr = ?29,
                unlinked_pr_number = ?30, branch_named = ?31, dir_name = ?32,
                project_id = ?33, members = ?34, stack_parent_id = ?35
             WHERE id = ?1",
            params![
                id,
                ws.title,
                ws.branch,
                ws.target_branch,
                ws.base_commit,
                ws.path,
                enum_str(&ws.state),
                fp,
                fc,
                fm,
                ws.active_session_id,
                sf,
                sa,
                sd,
                ws.pr_url,
                lifecycle_step,
                archived_at,
                now,
                rev,
                ws.pinned_at,
                pr_json,
                status,
                ws.section_id,
                ws.sort_order,
                open_ids,
                source,
                intro,
                setup,
                linked_pr,
                unlinked,
                ws.branch_named,
                ws.dir_name,
                ws.project_id,
                members,
                ws.stack_parent_id
            ],
        )?;
        self.get_workspace(id)
    }

    /// Bumps a workspace's revision and `updatedAt` without other changes.
    pub fn touch_workspace(&mut self, id: &str) -> Result<()> {
        let rev = self.revision()? as i64;
        let n = self.tx.execute(
            "UPDATE workspaces SET revision = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, rev, self.now()],
        )?;
        if n == 0 {
            return Err(StoreError::not_found("workspace", id));
        }
        Ok(())
    }

    /// Deletes a workspace and its sessions (with their events, queue,
    /// interactions and checkpoints), recording tombstones.
    pub fn delete_workspace(&mut self, id: &str) -> Result<()> {
        workspaces_get(self, id)?;
        for s in self.list_sessions(Some(id))? {
            self.tombstone("session", &s.id)?;
        }
        self.tombstone("workspace", id)?;
        self.tx
            .execute("DELETE FROM workspaces WHERE id = ?1", [id])?;
        Ok(())
    }
}

/// Internal settings key holding the last allocated `shortId`.
pub const SHORT_ID_SEQ: &str = "seq.workspaceShortId";

fn workspaces_get(w: &WriteTx<'_>, id: &str) -> Result<WorkspaceRecord> {
    get(w.conn(), id)
}
