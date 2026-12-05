-- Session runtime (protocols.md §2.7, §2.8): the append-only event log,
-- the follow-up queue, interactions and turn checkpoints.

-- Append-only. `idx` is 0-based per session; `event_id` makes appends
-- idempotent (INSERT ... ON CONFLICT DO NOTHING RETURNING). `payload` is the
-- event JSON without its `type`, which lives in the `type` column.
CREATE TABLE session_events (
    session_id  TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    idx         INTEGER NOT NULL,
    event_id    TEXT NOT NULL,
    type        TEXT NOT NULL CHECK (type IN ('user_message', 'sdk', 'turn_started', 'turn_ended', 'interaction', 'interaction_resolved', 'notice', 'rollback')),
    payload     TEXT NOT NULL,
    ts          INTEGER NOT NULL,
    reverted_at INTEGER,
    PRIMARY KEY (session_id, idx),
    UNIQUE (session_id, event_id)
) WITHOUT ROWID;

CREATE TABLE message_queue (
    id                TEXT PRIMARY KEY,
    session_id        TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    position          INTEGER NOT NULL,
    text              TEXT NOT NULL,
    attachments       TEXT NOT NULL DEFAULT '[]',
    client_message_id TEXT,
    state             TEXT NOT NULL CHECK (state IN ('queued', 'sending', 'sent', 'cancelled')),
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    UNIQUE (session_id, position),
    UNIQUE (session_id, client_message_id)
);
CREATE INDEX message_queue_by_state ON message_queue (session_id, state, position);

CREATE TABLE interactions (
    id          TEXT PRIMARY KEY,
    session_id  TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    payload     TEXT NOT NULL,
    status      TEXT NOT NULL CHECK (status IN ('pending', 'resolved', 'cancelled')),
    resolution  TEXT,
    created_at  INTEGER NOT NULL,
    resolved_at INTEGER
);
CREATE INDEX interactions_by_session ON interactions (session_id, status);

CREATE TABLE checkpoints (
    id         TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    turn_id    TEXT NOT NULL,
    phase      TEXT NOT NULL CHECK (phase IN ('start', 'end')),
    ref        TEXT NOT NULL,
    "commit"   TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (session_id, turn_id, phase)
);
