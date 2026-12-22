-- Merging duplicate contacts (Contacts → Duplicates), and contact ids that
-- stay the same when an address book is switched off and on.

-- Pairs the user said are not duplicates, by contact id (a < b, so each pair
-- is stored once). Ids of address-book contacts survive the book being
-- switched off and on (card_contact_ids below), so a dismissal does too.
CREATE TABLE IF NOT EXISTS contact_dup_dismissals (
    a TEXT NOT NULL,
    b TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (a, b)
) WITHOUT ROWID;

-- Merges, for Recent merges and Undo: one row per merged pair or group, also
-- in a "Merge all likely" run (`batch` names the run), so each can be undone
-- on its own. `before` is a JSON snapshot of every member as it was (all
-- `contacts` columns, its groups, its chat links), `after` the survivor as
-- written. `state`: done | undone.
CREATE TABLE IF NOT EXISTS contact_merges (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch TEXT,
    created_at INTEGER NOT NULL,
    survivor TEXT NOT NULL,
    before TEXT NOT NULL,
    after TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'done',
    error TEXT
);
CREATE INDEX IF NOT EXISTS contact_merges_created ON contact_merges (created_at);

-- The photos of Rave's own (contact_photos) of a merge's members as they
-- were, so an undo can put them back.
CREATE TABLE IF NOT EXISTS contact_merge_photos (
    merge_id INTEGER NOT NULL REFERENCES contact_merges(id) ON DELETE CASCADE,
    contact_id TEXT NOT NULL,
    mime TEXT NOT NULL,
    data BLOB NOT NULL,
    version TEXT NOT NULL,
    PRIMARY KEY (merge_id, contact_id)
);

-- The id a card's contact had when it was removed in Rave (its book
-- switched off, Google's contacts off, the card gone at its server), so the
-- contact made when the card comes back has the same id: chat contact links
-- (V112), dismissals and merges name contacts by id. `owner` is the book's
-- account and remote id (a book switched off and on keeps its row, one
-- listed again or a Google account's contacts switched on again gets a new
-- one). `local_extra` is the contact's, as below.
CREATE TABLE IF NOT EXISTS card_contact_ids (
    owner TEXT NOT NULL,
    href TEXT NOT NULL,
    contact_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    local_extra TEXT,
    PRIMARY KEY (owner, href)
) WITHOUT ROWID;

-- What contacts of Rave's own merged into an address-book contact brought
-- (their addresses, phone numbers and postal addresses), kept in Rave only:
-- JSON, shown after the card's own entries and never written to its server.
-- NULL: nothing.
ALTER TABLE contacts ADD COLUMN local_extra TEXT;

-- People in chats the user said are not a contact (Contacts → Duplicates,
-- "People in chats who look like a contact"): the person's Matrix ID and the
-- contact, with the name the chat showed (for the Not the same list).
CREATE TABLE IF NOT EXISTS chat_link_dismissals (
    user_id TEXT NOT NULL,
    contact_id TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, contact_id)
) WITHOUT ROWID;

-- Chat contact links made from a suggestion, for Recent and Undo: one row
-- per link, also in a "Link all certain" run (`batch` names the run), so
-- each can be undone on its own. `name` is what the chat called the person.
-- `state`: done | undone.
CREATE TABLE IF NOT EXISTS chat_link_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch TEXT,
    created_at INTEGER NOT NULL,
    user_id TEXT NOT NULL,
    contact_id TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT 'done'
);
CREATE INDEX IF NOT EXISTS chat_link_log_created ON chat_link_log (created_at);
