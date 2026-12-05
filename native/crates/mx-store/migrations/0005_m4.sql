-- M4 (protocols.md §6.7): multi-repo projects, workspace members and stacks,
-- live compaction state, published artifacts and team shares.
--
-- Notes:
-- - `workspaces.members` holds JSON `WorkspaceMember[]` with the persisted
--   fields only (repoId, path, dir, branch, baseBranch, targetBranch, prUrl,
--   state, error); `pr` and `stats` are live.
-- - `tombstones` is rebuilt so its `entity` CHECK accepts 'project'.
-- - New internal settings keys need no DDL: `cache.org.<orgId>.settings`,
--   `cache.org.<orgId>.snippets`, `cache.org.<orgId>.mcp`,
--   `cache.org.<orgId>.templates`, `mcp.orgDisabled`.

-- sessions
ALTER TABLE sessions ADD COLUMN compacting INTEGER NOT NULL DEFAULT 0;

-- workspaces
ALTER TABLE workspaces ADD COLUMN project_id TEXT;
ALTER TABLE workspaces ADD COLUMN members TEXT;           -- JSON WorkspaceMember[]
ALTER TABLE workspaces ADD COLUMN stack_parent_id TEXT;

-- projects (local only, part of `state`)
CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL, revision INTEGER NOT NULL);
CREATE UNIQUE INDEX projects_name ON projects(name COLLATE NOCASE);
CREATE INDEX projects_revision ON projects(revision);
CREATE TABLE project_repos (project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  repo_id TEXT NOT NULL REFERENCES repos(id) ON DELETE CASCADE, sort_order INTEGER NOT NULL,
  PRIMARY KEY (project_id, repo_id));

-- published artifacts: workspace path -> artifact id (cloud)
CREATE TABLE artifact_publications (workspace_id TEXT NOT NULL, path TEXT NOT NULL, artifact_id TEXT NOT NULL,
  version INTEGER NOT NULL, visibility TEXT NOT NULL, url TEXT NOT NULL, updated_at INTEGER NOT NULL,
  PRIMARY KEY (workspace_id, path));

-- team shares of local workspaces (team)
CREATE TABLE team_shares (workspace_id TEXT PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
  share_id TEXT NOT NULL, org_id TEXT NOT NULL, access TEXT NOT NULL, snapshot_at INTEGER);

-- tombstones: rebuilt so projects can be tombstoned.
CREATE TABLE tombstones_m4 (
    entity   TEXT NOT NULL CHECK (entity IN ('repo', 'workspace', 'session', 'section', 'project')),
    id       TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (entity, id)
) WITHOUT ROWID;
INSERT INTO tombstones_m4 (entity, id, revision) SELECT entity, id, revision FROM tombstones;
DROP TABLE tombstones;
ALTER TABLE tombstones_m4 RENAME TO tombstones;
CREATE INDEX tombstones_by_revision ON tombstones (revision);
