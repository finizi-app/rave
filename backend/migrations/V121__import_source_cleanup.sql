-- Other accounts: remove imported mail at the source (fetch/source_cleanup.rs,
-- #36). After "Import the whole account" the user previews, per folder here,
-- the imported messages whose originals can go, confirms a batch, and Rave
-- moves those originals to the source's trash in the background.
--
-- One batch per account at a time. state: 'running', 'done', 'stopped' (by
-- the user: the rest of the batch stays at the source), 'error' (cannot go
-- on; last_error says why). folders: the folders here chosen (JSON list).
-- total: messages confirmed; moved / gone / skipped: how they went so far.
CREATE TABLE IF NOT EXISTS import_cleanups (
    account_id  INTEGER PRIMARY KEY REFERENCES fetch_accounts(id) ON DELETE CASCADE,
    state       TEXT    NOT NULL,
    folders     TEXT    NOT NULL,
    total       INTEGER NOT NULL,
    moved       INTEGER NOT NULL DEFAULT 0,
    gone        INTEGER NOT NULL DEFAULT 0,
    skipped     INTEGER NOT NULL DEFAULT 0,
    trash       TEXT,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    finished_at INTEGER,
    wait_until  INTEGER,
    last_error  TEXT
);

-- An import row confirmed in the account's batch and not handled yet. Once
-- handled it is cleared and the result goes in mirrored_at / mirror_result
-- (V119), as for mirrored deletions: 'moved' (to the source's trash) and
-- 'gone' (no longer at the source) are final; 'skipped: <why>' (changed at
-- the source, no copy here any more, ambiguous) leaves the message at the
-- source, and a later batch may choose it again.
ALTER TABLE fetch_ledger ADD COLUMN cleanup_queued INTEGER;
CREATE INDEX IF NOT EXISTS idx_fetch_ledger_cleanup_queued ON fetch_ledger(account_id, cleanup_queued) WHERE cleanup_queued IS NOT NULL;
