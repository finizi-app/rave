-- The Activity log (#113, `crate::activity_log`, Settings → Server → Activity):
-- one log of what Rave did on the user's behalf, filterable by source and
-- kind. Phase 1 records the connected accounts (fetches, cleanup at the
-- source, mirrored deletions, spam moves, imports and removing imported mail
-- at the source); later sources (agents over MCP, webhooks, sign-ins) use the
-- same tables with their own `source` and `kind`.
--
-- Separate from the fetch ledger: expiring the log (after the user's
-- retention, 14 days by default) never touches deduplication, cleanup
-- eligibility or mirroring. Never holds credentials, message bodies,
-- attachments or raw protocol traffic.

CREATE TABLE activity_log (
    -- Never reused after a delete (expiry, a removed account): later phases
    -- refer to entries by id.
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    -- When it started (for a quiet-check summary: the first check of its hour).
    at           INTEGER NOT NULL,
    -- When it ended or was last updated (the last check of a summary).
    last_at      INTEGER NOT NULL,
    -- Who or what acted: "account" (a connected account; later "mcp",
    -- "webhook", "signin", ...), its id (the account's id, a token's id), and
    -- its name at the time (the log outlives renames).
    source       TEXT NOT NULL,
    source_id    TEXT NOT NULL DEFAULT '',
    source_name  TEXT NOT NULL DEFAULT '',
    -- The job: fetch, backfill, import, cleanup, mirror, import_cleanup,
    -- spam, quiet (a summary of uneventful automatic checks).
    kind         TEXT NOT NULL,
    -- What started it: auto, manual, schedule, retry, resume, local_move.
    trigger      TEXT NOT NULL,
    -- running, ok, recovered, failed, interrupted, stopped, waiting, blocked.
    outcome      TEXT NOT NULL,
    -- The folder it ran on (the remote folder of a fetch); '' when none, so
    -- the quiet summaries' unique index also holds for sources without
    -- folders (a NULL would make every row distinct).
    folder       TEXT NOT NULL DEFAULT '',
    -- A short English line for sources the app has no text of its own for.
    summary      TEXT NOT NULL DEFAULT '',
    -- Messages changed at the source (confirmed moves): "Changes at source".
    changes      INTEGER NOT NULL DEFAULT 0,
    -- How many checks (or failed attempts) the row stands for.
    checks       INTEGER NOT NULL DEFAULT 1,
    -- The hour (Unix time / 3600) of a quiet-check summary: one row per
    -- source, folder and hour.
    bucket       INTEGER,
    -- A sanitized failure: a code the app translates and a short text.
    error_code   TEXT,
    error        TEXT,
    -- When it is tried again, when known.
    retry_at     INTEGER,
    -- JSON: counts, the policy in effect at the time, per-folder results.
    details      TEXT NOT NULL DEFAULT '{}'
);

-- The log newest first, and its next page ((at, id) < cursor).
CREATE INDEX activity_log_at ON activity_log (at DESC, id DESC);
-- One source's log in the same order, its latest entries (folding a repeated
-- failure into its row), and clearing a removed account's.
CREATE INDEX activity_log_source ON activity_log (source, source_id, at DESC, id DESC);
-- Expiry by the time an entry was last updated.
CREATE INDEX activity_log_last_at ON activity_log (last_at);
-- Entries still running that were cut off (a restart, a job dropped).
CREATE INDEX activity_log_running ON activity_log (last_at) WHERE outcome = 'running';
-- One quiet-check summary per source, folder and hour (the upsert's target).
CREATE UNIQUE INDEX activity_log_quiet ON activity_log (source, source_id, folder, bucket) WHERE kind = 'quiet';

-- The messages a job changed (or tried to) at the source: enough to find a
-- message again after it left the folder. No bodies.
CREATE TABLE activity_log_messages (
    id           INTEGER PRIMARY KEY,
    entry_id     INTEGER NOT NULL REFERENCES activity_log (id) ON DELETE CASCADE,
    -- moved (confirmed), unconfirmed (the connection broke during the move),
    -- failed (the server refused the move: not moved), gone (already missing
    -- at the source: not a move by Rave), different, ambiguous, unchanged
    -- (already where it should be).
    status       TEXT NOT NULL,
    from_folder  TEXT,
    to_folder    TEXT,
    subject      TEXT NOT NULL DEFAULT '',
    sender       TEXT NOT NULL DEFAULT '',
    -- The Date header as sent.
    date         TEXT NOT NULL DEFAULT '',
    message_id   TEXT
);

CREATE INDEX activity_log_messages_entry ON activity_log_messages (entry_id);
