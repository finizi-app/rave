-- Other accounts: mirror deletions to the source on the next run, whatever
-- the message's age (fetch/mirror.rs).
-- mirror_deletes:
--   'off'      nothing (the default, also for existing accounts)
--   'deleted'  a fetched message deleted for good here (Delete forever, the
--              Trash emptied) is moved to the source's trash
--   'trash'    also one moved to the Trash here (moved back out before the
--              next run: nothing happens)
-- mirror_since: when it was turned on; only deletions for good from then on
-- count (mail deleted before stays at the source, as it did).
ALTER TABLE fetch_accounts ADD COLUMN mirror_deletes TEXT NOT NULL DEFAULT 'off';
ALTER TABLE fetch_accounts ADD COLUMN mirror_since INTEGER;

-- Per ledger row: when the deletion was mirrored, and how it went: 'moved'
-- (to the source's trash), 'gone' (no longer at the source), 'different'
-- (the message at the source with that Message-ID is not this one: left
-- there). A row with one is never looked at again.
ALTER TABLE fetch_ledger ADD COLUMN mirrored_at INTEGER;
ALTER TABLE fetch_ledger ADD COLUMN mirror_result TEXT;
