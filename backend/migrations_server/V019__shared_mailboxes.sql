-- Shared mailboxes (board #122, discussion #125; `crate::shared_mailbox`):
-- one mailbox several users see in Mail with one read state. The mailbox is
-- a user of the mail server nobody signs in as (its *owner*, `login`); its
-- members reach it under `shared/<login>/` with their own login, with the
-- rights Rave sets through the doveadm API from `shared_members`.

CREATE TABLE shared_mailboxes (
    id           INTEGER PRIMARY KEY,
    -- The owner's login in the user directory (lower case).
    login        TEXT NOT NULL UNIQUE,
    user_hash    TEXT NOT NULL,
    -- The name members see ("Family"); never in a path or sent to Dovecot.
    name         TEXT NOT NULL,
    -- The owner's password (random, only Rave knows it), sealed with
    -- DATA_DIR/shared_mailbox.key and bound to the login.
    password_enc BLOB NOT NULL,
    created_at   INTEGER NOT NULL,
    created_by   TEXT NOT NULL,
    -- Deleted (the owner is in the deletion flow): no members, no sending.
    disabled_at  INTEGER
);

CREATE TABLE shared_members (
    mailbox_id INTEGER NOT NULL REFERENCES shared_mailboxes(id) ON DELETE CASCADE,
    login      TEXT NOT NULL,
    -- 'read' or 'send' ('manage' comes later)
    role       TEXT NOT NULL,
    -- 'active', or 'revoking' until the rights are confirmed gone in Dovecot
    -- (a revoking member is no member: nothing is served or sent for them)
    state      TEXT NOT NULL DEFAULT 'active',
    added_at   INTEGER NOT NULL,
    added_by   TEXT NOT NULL,
    PRIMARY KEY (mailbox_id, login)
);
CREATE INDEX shared_members_login ON shared_members (login);
