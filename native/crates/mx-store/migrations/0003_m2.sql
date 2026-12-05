-- M2 (protocols.md §2.7 "M2 migration"): session effort, workspace pins and
-- the PR poller's cached summary. Settings need no schema change: new keys
-- fall back to the app's defaults, and internal cache keys ("cache.*") live in
-- the same table without bumping the state revision.

-- One of low | medium | high | xhigh | max; NULL = the model's default.
ALTER TABLE sessions ADD COLUMN effort TEXT
    CHECK (effort IS NULL OR effort IN ('low', 'medium', 'high', 'xhigh', 'max'));

-- Set by workspace.update {pinned: true}; pins sort by it.
ALTER TABLE workspaces ADD COLUMN pinned_at INTEGER;
-- JSON PrSummary written by the PR poller.
ALTER TABLE workspaces ADD COLUMN pr_summary TEXT;
