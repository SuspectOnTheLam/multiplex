-- M4 (protocols.md §6.9): org settings and content, team sharing, notifications and pokes,
-- published artifacts, feedback, and cloud-workspace columns.

CREATE TABLE org_settings (org_id TEXT PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
  managed TEXT NOT NULL DEFAULT '{}', prompts TEXT NOT NULL DEFAULT '{}', updated_at INTEGER NOT NULL, updated_by TEXT);
CREATE TABLE org_snippets (id TEXT PRIMARY KEY, org_id TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  name TEXT NOT NULL, keyword TEXT, body TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL, UNIQUE (org_id, keyword));
CREATE TABLE org_mcp_servers (id TEXT PRIMARY KEY, org_id TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  name TEXT NOT NULL, url TEXT NOT NULL, transport TEXT NOT NULL CHECK (transport IN ('http','sse')),
  auth TEXT NOT NULL CHECK (auth IN ('none','oauth')), created_by TEXT NOT NULL, created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL, UNIQUE (org_id, name));
CREATE TABLE org_templates (id TEXT PRIMARY KEY, org_id TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  name TEXT NOT NULL, description TEXT, r2_key TEXT NOT NULL, created_by TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE shared_workspaces (id TEXT PRIMARY KEY, org_id TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  owner_id TEXT NOT NULL, device_id TEXT NOT NULL, workspace_id TEXT NOT NULL, title TEXT NOT NULL, data TEXT NOT NULL DEFAULT '{}',
  access TEXT NOT NULL CHECK (access IN ('org','users')), snapshot_key TEXT, snapshot_at INTEGER,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, revoked_at INTEGER,
  UNIQUE (org_id, owner_id, workspace_id));
CREATE TABLE shared_workspace_users (share_id TEXT NOT NULL REFERENCES shared_workspaces(id) ON DELETE CASCADE,
  user_id TEXT NOT NULL, PRIMARY KEY (share_id, user_id));
CREATE TABLE share_watchers (share_id TEXT NOT NULL REFERENCES shared_workspaces(id) ON DELETE CASCADE,
  user_id TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (share_id, user_id));
CREATE TABLE share_comments (id TEXT PRIMARY KEY, share_id TEXT NOT NULL REFERENCES shared_workspaces(id) ON DELETE CASCADE,
  user_id TEXT NOT NULL, body TEXT NOT NULL, mentions TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL, deleted_at INTEGER);
CREATE TABLE notifications (id TEXT PRIMARY KEY, user_id TEXT NOT NULL, org_id TEXT NOT NULL, kind TEXT NOT NULL,
  actor_id TEXT NOT NULL, share_id TEXT, title TEXT NOT NULL, body TEXT, created_at INTEGER NOT NULL, read_at INTEGER);
CREATE INDEX notifications_user ON notifications(user_id, created_at);
CREATE TABLE pokes (from_id TEXT NOT NULL, to_id TEXT NOT NULL, org_id TEXT NOT NULL, at INTEGER NOT NULL,
  PRIMARY KEY (from_id, to_id, org_id));
CREATE TABLE artifacts (id TEXT PRIMARY KEY, org_id TEXT NOT NULL, owner_id TEXT NOT NULL, title TEXT NOT NULL,
  visibility TEXT NOT NULL CHECK (visibility IN ('private','org','public')), current_version INTEGER NOT NULL,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted_at INTEGER);
CREATE TABLE artifact_versions (artifact_id TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE, version INTEGER NOT NULL,
  r2_key TEXT NOT NULL, size INTEGER NOT NULL, sha256 TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL,
  PRIMARY KEY (artifact_id, version));
CREATE TABLE artifact_comments (id TEXT PRIMARY KEY, artifact_id TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
  version INTEGER NOT NULL, user_id TEXT NOT NULL, body TEXT NOT NULL, anchor TEXT, created_at INTEGER NOT NULL,
  resolved_at INTEGER, resolved_by TEXT);
CREATE TABLE feedback (id TEXT PRIMARY KEY, user_id TEXT, kind TEXT NOT NULL CHECK (kind IN ('feedback','prompt')),
  body TEXT NOT NULL, meta TEXT NOT NULL DEFAULT '{}', ip_hash TEXT, created_at INTEGER NOT NULL);
CREATE INDEX feedback_ip ON feedback(ip_hash, created_at);
ALTER TABLE cloud_workspaces ADD COLUMN title TEXT;
ALTER TABLE cloud_workspaces ADD COLUMN session_id TEXT;
ALTER TABLE cloud_workspaces ADD COLUMN updated_at INTEGER;
