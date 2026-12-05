-- Multiplex cloud D1 schema, M3 (docs/protocols.md §5.9): emails, plans, invites, share links,
-- the device that pushed each synced entity, and `section` sync entities.
-- Timestamps are integer milliseconds since the Unix epoch.

ALTER TABLE users ADD COLUMN email TEXT;

ALTER TABLE orgs ADD COLUMN plan TEXT NOT NULL DEFAULT 'free'
  CHECK (plan IN ('free', 'pro', 'team', 'enterprise'));

-- When a member joined (0 for memberships created before M3).
ALTER TABLE memberships ADD COLUMN joined_at INTEGER NOT NULL DEFAULT 0;

-- Invites: single use, 7 days. Only the hex SHA-256 of the token is stored.
CREATE TABLE org_invites (
  token_hash   TEXT PRIMARY KEY,
  org_id       TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  role         TEXT NOT NULL CHECK (role IN ('admin', 'member')),
  created_by   TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at   INTEGER NOT NULL,
  expires_at   INTEGER NOT NULL,
  accepted_by  TEXT REFERENCES users(id) ON DELETE SET NULL,
  accepted_at  INTEGER
);
CREATE INDEX org_invites_org ON org_invites(org_id);

-- Share links (loadouts and themes). `data` is JSON, at most 32 KiB.
CREATE TABLE shares (
  id          TEXT PRIMARY KEY,
  user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind        TEXT NOT NULL CHECK (kind IN ('loadout', 'theme')),
  data        TEXT NOT NULL,
  created_at  INTEGER NOT NULL
);
CREATE INDEX shares_user ON shares(user_id);

-- sync_entities gains device_id and the 'section' entity. SQLite cannot change a CHECK in place,
-- so the table is rebuilt (nothing references it).
CREATE TABLE sync_entities_m3 (
  user_id          TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  entity           TEXT NOT NULL CHECK (entity IN ('repo', 'workspace', 'session', 'section')),
  id               TEXT NOT NULL,
  revision         INTEGER NOT NULL,
  deleted          INTEGER NOT NULL DEFAULT 0,
  data             TEXT,
  server_revision  INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  device_id        TEXT,
  PRIMARY KEY (user_id, entity, id)
);
INSERT INTO sync_entities_m3 (user_id, entity, id, revision, deleted, data, server_revision, updated_at)
  SELECT user_id, entity, id, revision, deleted, data, server_revision, updated_at FROM sync_entities;
DROP TABLE sync_entities;
ALTER TABLE sync_entities_m3 RENAME TO sync_entities;
CREATE INDEX sync_entities_cursor ON sync_entities(user_id, server_revision);
