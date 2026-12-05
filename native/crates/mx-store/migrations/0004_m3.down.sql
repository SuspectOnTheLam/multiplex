DROP TABLE paired_devices;
DROP TABLE turn_usage;
DROP TABLE background_tasks;
DROP TABLE mcp_servers;
DROP TABLE snippets;
DROP TABLE review_comments;
DROP TABLE env_meta;
DROP TABLE env_vars;
DROP TABLE sections;

CREATE TABLE tombstones_m2 (
    entity   TEXT NOT NULL CHECK (entity IN ('repo', 'workspace', 'session')),
    id       TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (entity, id)
) WITHOUT ROWID;
INSERT INTO tombstones_m2 (entity, id, revision)
    SELECT entity, id, revision FROM tombstones WHERE entity != 'section';
DROP TABLE tombstones;
ALTER TABLE tombstones_m2 RENAME TO tombstones;
CREATE INDEX tombstones_by_revision ON tombstones (revision);

CREATE TABLE sessions_m2 (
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
    resume_at       TEXT,
    queue_paused    INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    revision        INTEGER NOT NULL,
    effort          TEXT CHECK (effort IS NULL OR effort IN ('low', 'medium', 'high', 'xhigh', 'max'))
);
INSERT INTO sessions_m2 (id, workspace_id, title, status, permission_mode, model, sdk_session_id,
                         cost_usd, context_tokens, context_window, resume_at, queue_paused,
                         created_at, updated_at, revision, effort)
    SELECT id, workspace_id, title, status,
           CASE permission_mode WHEN 'auto' THEN 'default' ELSE permission_mode END,
           model, sdk_session_id, cost_usd, context_tokens, context_window, resume_at, queue_paused,
           created_at, updated_at, revision, effort
    FROM sessions;
DROP TABLE sessions;
ALTER TABLE sessions_m2 RENAME TO sessions;
CREATE INDEX sessions_by_workspace ON sessions (workspace_id);
CREATE INDEX sessions_by_revision ON sessions (revision);

DROP INDEX workspaces_short_id;
ALTER TABLE workspaces DROP COLUMN branch_named;
ALTER TABLE workspaces DROP COLUMN unlinked_pr_number;
ALTER TABLE workspaces DROP COLUMN linked_pr;
ALTER TABLE workspaces DROP COLUMN setup;
ALTER TABLE workspaces DROP COLUMN intro;
ALTER TABLE workspaces DROP COLUMN source;
ALTER TABLE workspaces DROP COLUMN open_session_ids;
ALTER TABLE workspaces DROP COLUMN sort_order;
ALTER TABLE workspaces DROP COLUMN section_id;
ALTER TABLE workspaces DROP COLUMN status;
ALTER TABLE workspaces DROP COLUMN short_id;

ALTER TABLE repos DROP COLUMN icon;
ALTER TABLE repos DROP COLUMN remote;
ALTER TABLE repos DROP COLUMN sort_order;
ALTER TABLE repos DROP COLUMN hidden;
ALTER TABLE repos DROP COLUMN display_name;

DELETE FROM settings WHERE key LIKE 'seq.%' OR key LIKE 'migrate.%';
