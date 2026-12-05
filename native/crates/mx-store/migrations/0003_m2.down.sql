ALTER TABLE workspaces DROP COLUMN pr_summary;
ALTER TABLE workspaces DROP COLUMN pinned_at;
ALTER TABLE sessions DROP COLUMN effort;
DELETE FROM settings WHERE key LIKE 'cache.%';
