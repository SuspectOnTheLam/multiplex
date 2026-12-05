-- Reverts 0005_m4.sql: drops the M4 tables and columns and project
-- tombstones.

CREATE TABLE tombstones_m3 (
    entity   TEXT NOT NULL CHECK (entity IN ('repo', 'workspace', 'session', 'section')),
    id       TEXT NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (entity, id)
) WITHOUT ROWID;
INSERT INTO tombstones_m3 (entity, id, revision)
    SELECT entity, id, revision FROM tombstones WHERE entity != 'project';
DROP TABLE tombstones;
ALTER TABLE tombstones_m3 RENAME TO tombstones;
CREATE INDEX tombstones_by_revision ON tombstones (revision);

DROP TABLE team_shares;
DROP TABLE artifact_publications;
DROP TABLE project_repos;
DROP INDEX projects_revision;
DROP INDEX projects_name;
DROP TABLE projects;

ALTER TABLE workspaces DROP COLUMN stack_parent_id;
ALTER TABLE workspaces DROP COLUMN members;
ALTER TABLE workspaces DROP COLUMN project_id;

ALTER TABLE sessions DROP COLUMN compacting;
