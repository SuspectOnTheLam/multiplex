-- M3 (protocols.md §5.6): repo metadata, workspace organisation and intro,
-- chat tabs and session runtime fields, sections, env vars, review comments,
-- snippets, managed MCP servers, background tasks, turn usage and paired
-- devices. New settings keys need no DDL (they fall back to defaults);
-- internal keys `seq.*` and `migrate.*` live beside `cache.*`.
--
-- Deviations from the §5.6 listing, forced by the existing schema:
-- - `workspaces.archived_at` and `sessions.queue_paused` already exist (0001).
-- - `sessions` is rebuilt so its `permission_mode` CHECK accepts 'auto'.
-- - `tombstones` is rebuilt so its `entity` CHECK accepts 'section'.

-- repos
ALTER TABLE repos ADD COLUMN display_name TEXT;
ALTER TABLE repos ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
ALTER TABLE repos ADD COLUMN sort_order INTEGER;
ALTER TABLE repos ADD COLUMN remote TEXT NOT NULL DEFAULT 'origin';
ALTER TABLE repos ADD COLUMN icon TEXT;                 -- JSON RepoIcon
-- repo_settings is key/value: new keys need no DDL.

-- workspaces
ALTER TABLE workspaces ADD COLUMN short_id INTEGER;     -- backfilled 1..n by created_at
ALTER TABLE workspaces ADD COLUMN status TEXT CHECK (status IS NULL OR status IN ('backlog','inProgress','inReview','done','canceled'));
ALTER TABLE workspaces ADD COLUMN section_id TEXT;
ALTER TABLE workspaces ADD COLUMN sort_order INTEGER;
ALTER TABLE workspaces ADD COLUMN open_session_ids TEXT NOT NULL DEFAULT '[]';   -- JSON string[]
ALTER TABLE workspaces ADD COLUMN source TEXT;          -- JSON WorkspaceSource
ALTER TABLE workspaces ADD COLUMN intro TEXT;           -- JSON WorkspaceIntro
ALTER TABLE workspaces ADD COLUMN setup TEXT;           -- JSON SetupRun
ALTER TABLE workspaces ADD COLUMN linked_pr TEXT;       -- JSON {number,url,provenance}
ALTER TABLE workspaces ADD COLUMN unlinked_pr_number INTEGER;
ALTER TABLE workspaces ADD COLUMN branch_named INTEGER NOT NULL DEFAULT 1;

UPDATE workspaces SET short_id = (
    SELECT COUNT(*) FROM workspaces AS w2
    WHERE w2.created_at < workspaces.created_at
       OR (w2.created_at = workspaces.created_at AND w2.id <= workspaces.id)
);
UPDATE workspaces SET open_session_ids = json_array(active_session_id)
    WHERE active_session_id IS NOT NULL;
CREATE UNIQUE INDEX workspaces_short_id ON workspaces (short_id);
INSERT INTO settings (key, value, revision)
    SELECT 'seq.workspaceShortId', CAST(COALESCE(MAX(short_id), 0) AS TEXT), 0 FROM workspaces;

-- sessions: rebuilt with the M3 columns and 'auto' in the permission_mode CHECK.
CREATE TABLE sessions_m3 (
    id                   TEXT PRIMARY KEY,
    workspace_id         TEXT NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    title                TEXT NOT NULL,
    status               TEXT NOT NULL CHECK (status IN ('idle', 'working', 'needsPermission', 'needsAnswer', 'needsPlanReview', 'cancelling', 'error')),
    permission_mode      TEXT NOT NULL CHECK (permission_mode IN ('default', 'acceptEdits', 'plan', 'bypassPermissions', 'auto')),
    model                TEXT,
    sdk_session_id       TEXT,
    cost_usd             REAL NOT NULL DEFAULT 0,
    context_tokens       INTEGER,
    context_window       INTEGER,
    -- Rollback: the assistant message uuid the next sidecar start resumes at.
    resume_at            TEXT,
    -- The queue pauses after a turn that ended in error (§2.8) or by
    -- session.pauseQueue (M3).
    queue_paused         INTEGER NOT NULL DEFAULT 0,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL,
    revision             INTEGER NOT NULL,
    effort               TEXT CHECK (effort IS NULL OR effort IN ('low', 'medium', 'high', 'xhigh', 'max')),
    agent                TEXT NOT NULL DEFAULT 'claude',
    title_source         TEXT NOT NULL DEFAULT 'workspace',
    unread               INTEGER NOT NULL DEFAULT 0,
    closed_at            INTEGER,
    forked_from          TEXT,                          -- JSON {sessionId, turnId}
    fast_mode            INTEGER,
    auto_resume          INTEGER,
    waiting_for          TEXT,
    usage_resets_at      INTEGER,
    linked_workspace_ids TEXT NOT NULL DEFAULT '[]',
    linked_directories   TEXT NOT NULL DEFAULT '[]'     -- JSON string[]
);
INSERT INTO sessions_m3 (id, workspace_id, title, status, permission_mode, model, sdk_session_id,
                         cost_usd, context_tokens, context_window, resume_at, queue_paused,
                         created_at, updated_at, revision, effort)
    SELECT id, workspace_id, title, status, permission_mode, model, sdk_session_id,
           cost_usd, context_tokens, context_window, resume_at, queue_paused,
           created_at, updated_at, revision, effort
    FROM sessions;
DROP TABLE sessions;
ALTER TABLE sessions_m3 RENAME TO sessions;
CREATE INDEX sessions_by_workspace ON sessions (workspace_id);
CREATE INDEX sessions_by_revision ON sessions (revision);
-- Every non-active session of a workspace becomes a closed tab.
UPDATE sessions SET closed_at = updated_at
    WHERE id NOT IN (SELECT active_session_id FROM workspaces WHERE active_session_id IS NOT NULL);

-- tombstones: rebuilt so sections can be tombstoned.
CREATE TABLE tombstones_m3 (
    entity   TEXT NOT NULL CHECK (entity IN ('repo', 'workspace', 'session', 'section')),
    id       TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (entity, id)
) WITHOUT ROWID;
INSERT INTO tombstones_m3 (entity, id, revision) SELECT entity, id, revision FROM tombstones;
DROP TABLE tombstones;
ALTER TABLE tombstones_m3 RENAME TO tombstones;
CREATE INDEX tombstones_by_revision ON tombstones (revision);

CREATE TABLE sections (id TEXT PRIMARY KEY, name TEXT NOT NULL, sort_order INTEGER NOT NULL,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, revision INTEGER NOT NULL);
CREATE INDEX sections_by_revision ON sections (revision);
CREATE TABLE env_vars (scope TEXT NOT NULL CHECK (scope IN ('user','repo')), repo_id TEXT NOT NULL DEFAULT '',
  key TEXT NOT NULL, value TEXT, secret INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL,
  PRIMARY KEY (scope, repo_id, key));                   -- value NULL when secret (Keychain)
CREATE TABLE env_meta (scope TEXT NOT NULL, repo_id TEXT NOT NULL DEFAULT '', files TEXT NOT NULL DEFAULT '[]',
  unset TEXT NOT NULL DEFAULT '[]', PRIMARY KEY (scope, repo_id));
CREATE TABLE review_comments (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
  path TEXT NOT NULL, line INTEGER NOT NULL, side TEXT NOT NULL, line_text TEXT NOT NULL, body TEXT NOT NULL,
  author TEXT NOT NULL, session_id TEXT, state TEXT NOT NULL DEFAULT 'draft', content_hash TEXT,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE INDEX review_comments_ws ON review_comments(workspace_id);
CREATE TABLE snippets (id TEXT PRIMARY KEY, name TEXT NOT NULL, keyword TEXT UNIQUE, body TEXT NOT NULL,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE mcp_servers (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, url TEXT NOT NULL, transport TEXT NOT NULL,
  auth TEXT NOT NULL, header_names TEXT NOT NULL DEFAULT '[]', client_id TEXT, scope TEXT NOT NULL DEFAULT 'user',
  repo_id TEXT, enabled INTEGER NOT NULL DEFAULT 1, source TEXT NOT NULL DEFAULT 'manual',
  status TEXT NOT NULL DEFAULT 'unknown', error TEXT, tool_count INTEGER, updated_at INTEGER NOT NULL);
CREATE TABLE background_tasks (id TEXT NOT NULL, session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  kind TEXT NOT NULL, description TEXT NOT NULL, state TEXT NOT NULL, tool_use_id TEXT, output_file TEXT,
  started_at INTEGER NOT NULL, ended_at INTEGER, PRIMARY KEY (session_id, id));
CREATE TABLE turn_usage (session_id TEXT NOT NULL, turn_id TEXT NOT NULL, workspace_id TEXT NOT NULL, ts INTEGER NOT NULL,
  model TEXT, input INTEGER NOT NULL DEFAULT 0, output INTEGER NOT NULL DEFAULT 0, cache_read INTEGER NOT NULL DEFAULT 0,
  cache_write INTEGER NOT NULL DEFAULT 0, cost_usd REAL NOT NULL DEFAULT 0, PRIMARY KEY (session_id, turn_id));
CREATE INDEX turn_usage_ts ON turn_usage(ts);
CREATE TABLE paired_devices (id TEXT PRIMARY KEY, name TEXT NOT NULL, public_key BLOB NOT NULL UNIQUE,
  created_at INTEGER NOT NULL, last_connected_at INTEGER, last_disconnected_at INTEGER, revoked_at INTEGER);
