-- A card's contact's favourite mark (kept in Rave only for CardDAV and
-- read-only books, Google's starred group for Google's) remembered with its
-- id when the card is removed in Rave (card_contact_ids, V157), so it is
-- starred again when the card comes back (its book switched off and on).
ALTER TABLE card_contact_ids ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0;
