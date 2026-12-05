-- Multiplex cloud D1 schema, M1 (docs/protocols.md §4 "D1 schema").
-- Timestamps are integer milliseconds since the Unix epoch. IDs are UUIDv7 strings.

CREATE TABLE users (
  id          TEXT PRIMARY KEY,
  github_id   INTEGER NOT NULL UNIQUE,
  login       TEXT NOT NULL,
  name        TEXT,
  avatar_url  TEXT,
  created_at  INTEGER NOT NULL
);

CREATE TABLE device_sessions (
  id            TEXT PRIMARY KEY,
  user_id       TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  device_name   TEXT NOT NULL,
  created_at    INTEGER NOT NULL,
  last_seen_at  INTEGER NOT NULL,
  revoked_at    INTEGER
);
CREATE INDEX device_sessions_user ON device_sessions(user_id);

-- Opaque refresh tokens, stored as hex SHA-256. Rotated on every use; a rotated token that is
-- presented again revokes its device session.
CREATE TABLE refresh_tokens (
  hash               TEXT PRIMARY KEY,
  device_session_id  TEXT NOT NULL REFERENCES device_sessions(id) ON DELETE CASCADE,
  expires_at         INTEGER NOT NULL,
  rotated_at         INTEGER
);
CREATE INDEX refresh_tokens_session ON refresh_tokens(device_session_id);

-- Desktop sign-in (PKCE). `code` holds the hex SHA-256 of the one-time code once GitHub calls back.
CREATE TABLE auth_states (
  state        TEXT PRIMARY KEY,
  challenge    TEXT NOT NULL,
  device_name  TEXT NOT NULL,
  code         TEXT UNIQUE,
  user_id      TEXT REFERENCES users(id) ON DELETE CASCADE,
  expires_at   INTEGER NOT NULL,
  consumed_at  INTEGER
);
CREATE INDEX auth_states_expiry ON auth_states(expires_at);

CREATE TABLE orgs (
  id          TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  kind        TEXT NOT NULL CHECK (kind IN ('personal', 'team')),
  created_at  INTEGER NOT NULL
);

CREATE TABLE memberships (
  org_id   TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  user_id  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  role     TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'member')),
  PRIMARY KEY (org_id, user_id)
);
CREATE INDEX memberships_user ON memberships(user_id);

-- Synced metadata. `revision` is the client's per-entity revision (newest wins);
-- `server_revision` is the user's monotonically increasing sync cursor (one per accepted push).
CREATE TABLE sync_entities (
  user_id          TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  entity           TEXT NOT NULL CHECK (entity IN ('repo', 'workspace', 'session')),
  id               TEXT NOT NULL,
  revision         INTEGER NOT NULL,
  deleted          INTEGER NOT NULL DEFAULT 0,
  data             TEXT,
  server_revision  INTEGER NOT NULL,
  updated_at       INTEGER NOT NULL,
  PRIMARY KEY (user_id, entity, id)
);
CREATE INDEX sync_entities_cursor ON sync_entities(user_id, server_revision);

CREATE TABLE user_revisions (
  user_id   TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  revision  INTEGER NOT NULL
);

CREATE TABLE cloud_workspaces (
  id          TEXT PRIMARY KEY,
  org_id      TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  created_by  TEXT NOT NULL REFERENCES users(id),
  repo_url    TEXT NOT NULL,
  branch      TEXT NOT NULL,
  state       TEXT NOT NULL,
  created_at  INTEGER NOT NULL
);
CREATE INDEX cloud_workspaces_org ON cloud_workspaces(org_id);
