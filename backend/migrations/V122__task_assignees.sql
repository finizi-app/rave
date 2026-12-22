-- Who a task is assigned to (crate::tasks::shared, docs/tasks.md "Assignees").
-- A JSON array: on a shared board the card's `assignees` (Matrix IDs) as the
-- room has them, drawn with the rest of the card; on any other list only
-- "me" (the user) or nothing, kept in Rave (never written to a CalDAV or
-- Google server).
ALTER TABLE tasks ADD COLUMN assignees TEXT NOT NULL DEFAULT '[]';

-- Who sent the card's place event held (a move of the user's that lost to
-- someone else's at the same time names them).
ALTER TABLE board_cards ADD COLUMN place_by TEXT;
