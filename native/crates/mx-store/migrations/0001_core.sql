-- Core entities (protocols.md §2.3, §2.7): global revision, tombstones,
-- user settings, repos, workspaces and sessions.

-- One row. Every entity write bumps it once per transaction.
CREATE TABLE state_revision (
    id       INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL
);
INSERT INTO state_revision (id, revision) VALUES (1, 0);

-- Deleted entities, for `state` deltas and sync.
CREATE TABLE tombstones (
    entity   TEXT NOT NULL CHECK (entity IN ('repo', 'workspace', 'session')),
    id       TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (entity, id)
) WITHOUT ROWID;
CREATE INDEX tombstones_by_revision ON tombstones (revision);

-- User-level settings, one JSON value per key (camelCase Settings field).
-- Keys that are absent fall back to the app's defaults.
CREATE TABLE settings (
    key      TEXT PRIMARY KEY,
    value    TEXT NOT NULL,
    revision INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE repos (
    id                    TEXT PRIMARY KEY,
    name                  TEXT NOT NULL,
    path                  TEXT NOT NULL UNIQUE,
    default_branch        TEXT NOT NULL,
    remote_url            TEXT,
    next_workspace_number INTEGER NOT NULL DEFAULT 1,
    created_at            INTEGER NOT NULL,
    updated_at            INTEGER NOT NULL,
    revision              INTEGER NOT NULL
);
CREATE INDEX repos_by_revision ON repos (revision);

-- Per-repo settings, one JSON value per key (camelCase RepoSettings field).
CREATE TABLE repo_settings (
    repo_id TEXT NOT NULL REFERENCES repos (id) ON DELETE CASCADE,
    key     TEXT NOT NULL,
    value   TEXT NOT NULL,
    PRIMARY KEY (repo_id, key)
) WITHOUT ROWID;

CREATE TABLE workspaces (
    id                TEXT PRIMARY KEY,
    repo_id           TEXT NOT NULL REFERENCES repos (id) ON DELETE CASCADE,
    number            INTEGER NOT NULL,
    dir_name          TEXT NOT NULL,
    title             TEXT NOT NULL,
    branch            TEXT NOT NULL,
    target_branch     TEXT NOT NULL,
    base_commit       TEXT NOT NULL,
    path              TEXT NOT NULL,
    state             TEXT NOT NULL CHECK (state IN ('initializing', 'settingUp', 'ready', 'failed', 'archiving', 'archived')),
    failure_phase     TEXT,
    failure_code      TEXT,
    failure_message   TEXT,
    port_base         INTEGER NOT NULL,
    active_session_id TEXT,
    stats_files       INTEGER,
    stats_additions   INTEGER,
    stats_deletions   INTEGER,
    pr_url            TEXT,
    lifecycle_step    TEXT,
    archived_at       INTEGER,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    revision          INTEGER NOT NULL,
    UNIQUE (repo_id, number),
    UNIQUE (repo_id, dir_name)
);
CREATE INDEX workspaces_by_revision ON workspaces (revision);

CREATE TABLE sessions (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    title           TEXT NOT NULL,
    status          TEXT NOT NULL CHECK (status IN ('idle', 'working', 'needsPermission', 'needsAnswer', 'needsPlanReview', 'cancelling', 'error')),
    permission_mode TEXT NOT NULL CHECK (permission_mode IN ('default', 'acceptEdits', 'plan', 'bypassPermissions')),
    model           TEXT,
    sdk_session_id  TEXT,
    cost_usd        REAL NOT NULL DEFAULT 0,
    context_tokens  INTEGER,
    context_window  INTEGER,
    -- Rollback: the assistant message uuid the next sidecar start resumes at
    -- (resume + resumeSessionAt + forkSession).
    resume_at       TEXT,
    -- The queue pauses after a turn that ended in error (§2.8).
    queue_paused    INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    revision        INTEGER NOT NULL
);
CREATE INDEX sessions_by_workspace ON sessions (workspace_id);
CREATE INDEX sessions_by_revision ON sessions (revision);
