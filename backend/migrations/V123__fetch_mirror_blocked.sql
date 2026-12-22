-- Other accounts: why deletions are not mirrored to the source
-- (fetch/mirror.rs), noted at the last run that had something to mirror:
--   'no_trash'  the other account marks no folder `\Trash`: mail is only
--               ever moved to a trash there, never expunged outright
--   'no_move'   the server offers neither MOVE nor UIDPLUS: moving would
--               need a plain EXPUNGE, which removes other messages too
-- NULL: nothing in the way. The deletions wait (unsettled) until it clears.
ALTER TABLE fetch_accounts ADD COLUMN mirror_blocked TEXT;

-- Ledger rows (V119 mirror_result) gain two settled results that neither
-- mirroring nor removing imported mail at the source ever act on:
--   'trashed_before'  in the Trash here when mirroring (or its Trash level)
--                     was turned on: not deleted after the user chose it
--   'stale'           fetched from the account's old server or login (the
--                     server or user name was changed since)
