-- Contacts of different address books (Google, CardDAV accounts, Rave's own)
-- linked as one person in Rave (Contacts → Duplicates, Link as one person):
-- shown as one in the list, with every member's fields on its card. Nothing
-- is written to the address books; unlinking (or undoing the link) only
-- deletes these rows. Members are named by contact id, which stays the same
-- while a book is switched off and on (card_contact_ids, V157), so a link
-- outlives that; a member whose contact is not there is ignored meanwhile.
CREATE TABLE IF NOT EXISTS contact_people (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;

-- One row per member; `is_primary`: the member whose name and photo the
-- person shows (one per person).
CREATE TABLE IF NOT EXISTS contact_person_members (
    member TEXT PRIMARY KEY,
    person_id TEXT NOT NULL REFERENCES contact_people(id) ON DELETE CASCADE,
    is_primary INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS contact_person_members_person ON contact_person_members (person_id);

-- The merge log (V157) also logs links, so each can be undone on its own
-- under Recent merges: `kind` 'merge' (as before) or 'link' (`before` then
-- holds the members' person memberships as they were, `after` the person).
ALTER TABLE contact_merges ADD COLUMN kind TEXT NOT NULL DEFAULT 'merge';
