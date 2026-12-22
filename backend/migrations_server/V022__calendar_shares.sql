-- Calendar sharing (#170, crate::calendar::sharing). In the server database
-- because one user's request reads another user's database: the events stay
-- in the owner's per-user database (`calendars.uid` there), only who may see
-- them is here. Deleting a row is the whole revocation.
CREATE TABLE calendar_shares (
    -- Random 16 bytes, hex: what the API, event ids (`share:<id>:<event>`)
    -- and later the CalDAV path name a share by.
    id              TEXT PRIMARY KEY,
    owner_hash      TEXT NOT NULL,
    owner_login     TEXT NOT NULL,
    calendar_uid    TEXT NOT NULL,
    member_hash     TEXT NOT NULL,
    member_login    TEXT NOT NULL,
    -- 'freebusy' is reserved for free/busy sharing (#20) so the CHECK needs
    -- no table rebuild later; nothing makes such rows yet.
    role            TEXT NOT NULL CHECK (role IN ('freebusy', 'read', 'write')),
    -- The member's own view of it (never the owner's): a palette colour, and
    -- reminders: NULL = as the event says, -1 = off, n = n minutes before
    -- every timed event.
    member_color    TEXT,
    member_reminder INTEGER,
    created_at      INTEGER NOT NULL,
    created_by      TEXT NOT NULL,
    last_access_at  INTEGER,
    UNIQUE (owner_hash, calendar_uid, member_hash)
);

CREATE INDEX calendar_shares_member ON calendar_shares (member_hash);
CREATE INDEX calendar_shares_owner ON calendar_shares (owner_hash, calendar_uid);

-- Membership changes, for the owner (no event contents).
CREATE TABLE calendar_share_log (
    id           INTEGER PRIMARY KEY,
    at           INTEGER NOT NULL,
    owner_hash   TEXT NOT NULL,
    calendar_uid TEXT NOT NULL,
    actor_login  TEXT NOT NULL,
    -- added | role_changed | removed | left | calendar_deleted | user_deleted
    event        TEXT NOT NULL,
    detail       TEXT
);

CREATE INDEX calendar_share_log_owner ON calendar_share_log (owner_hash, at);
