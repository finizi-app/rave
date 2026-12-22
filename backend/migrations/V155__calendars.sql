-- Rave's own calendars: several per user (calendar suite P0, docs/calendar.md).
-- The events there are become calendar 1, the default, which looks as before:
-- blue and without a name of its own (the app shows its word for it, "Rave").
CREATE TABLE calendars (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Random 16 bytes hex: the CalDAV collection name and what shares point to
    -- (ids are local; uid survives an export/import and LOGIN_CASE moves).
    uid         TEXT NOT NULL UNIQUE,
    -- '' only for the default calendar until it is renamed.
    name        TEXT NOT NULL,
    color       TEXT NOT NULL DEFAULT 'blue',      -- palette name (calendar::store::PALETTE)
    is_default  INTEGER NOT NULL DEFAULT 0,        -- where new events go; exactly one
    position    INTEGER NOT NULL DEFAULT 0,
    -- Identity whose address organizes events with guests (scheduling; NULL = primary).
    organizer_identity_id INTEGER,
    created_at  INTEGER NOT NULL DEFAULT (unixepoch())
);
INSERT INTO calendars (id, uid, name, is_default) VALUES (1, lower(hex(randomblob(16))), '', 1);

-- No REFERENCES: SQLite refuses ADD COLUMN with an FK and a non-NULL default. Checked in code;
-- deleting a calendar deletes its events in the same transaction.
ALTER TABLE calendar_events ADD COLUMN calendar_id INTEGER NOT NULL DEFAULT 1;
-- iCalendar UID of every event (CalDAV, iTIP); a changed occurrence has its series'.
-- Back-filled: source_uid, else id || '@rave'.
ALTER TABLE calendar_events ADD COLUMN uid TEXT;
-- Bumped on every change: ETag = "<revision>-<hash>" of the master row + its overrides.
ALTER TABLE calendar_events ADD COLUMN revision INTEGER NOT NULL DEFAULT 1;
-- The resource name a CalDAV client chose on PUT (master rows only); NULL -> '<uid>.ics'.
ALTER TABLE calendar_events ADD COLUMN dav_href TEXT;
-- The last iCalendar object a DAV client sent (master rows only), so properties Rave does not model
-- (X-, VALARMs, ATTACH, CATEGORIES, RDATE ...) survive; Rave's edits are applied to it via ical_edit.
ALTER TABLE calendar_events ADD COLUMN raw_ical TEXT;
-- 1 when raw_ical has timing Rave's model cannot express (RDATE, several RRULEs, rule parts
-- validate_rule refuses): expanded from raw_ical with `rrule`; the web form offers delete only.
ALTER TABLE calendar_events ADD COLUMN raw_timing INTEGER NOT NULL DEFAULT 0;
-- Who made / last changed it (login), for shared calendars' "changed by".
ALTER TABLE calendar_events ADD COLUMN created_by TEXT;
ALTER TABLE calendar_events ADD COLUMN updated_by TEXT;
UPDATE calendar_events SET uid = COALESCE(source_uid, id || '@rave') WHERE uid IS NULL AND series_id IS NULL;
UPDATE calendar_events SET uid = COALESCE(
    (SELECT COALESCE(m.source_uid, m.id || '@rave') FROM calendar_events m WHERE m.id = calendar_events.series_id),
    source_uid, id || '@rave')
WHERE uid IS NULL;
CREATE INDEX idx_calendar_events_cal ON calendar_events(calendar_id, start_time);
CREATE UNIQUE INDEX idx_calendar_events_href ON calendar_events(calendar_id, dav_href) WHERE dav_href IS NOT NULL;

-- Change log for ctag / sync-collection (RFC 6578): one row per changed or removed resource.
CREATE TABLE calendar_changes (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    calendar_id INTEGER NOT NULL,
    href        TEXT NOT NULL,          -- resource name in the collection
    removed     INTEGER NOT NULL DEFAULT 0,
    at          INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX calendar_changes_cal ON calendar_changes(calendar_id, seq);

-- The log and the revision are kept by triggers, so no way of writing an event (the web, agents,
-- imports, invitations, later CalDAV) can miss them. A changed occurrence (series_id) is part of
-- its series' resource. INSERT OR REPLACE (whole rows of a series) runs the insert trigger only
-- and writes its revision itself.
CREATE TRIGGER calendar_events_added AFTER INSERT ON calendar_events
BEGIN
    INSERT INTO calendar_changes (calendar_id, href) VALUES (NEW.calendar_id, COALESCE(
        (SELECT COALESCE(m.dav_href, m.uid || '.ics') FROM calendar_events m WHERE m.id = NEW.series_id),
        NEW.dav_href, NEW.uid || '.ics', NEW.id || '.ics'));
END;
CREATE TRIGGER calendar_events_changed AFTER UPDATE ON calendar_events
BEGIN
    UPDATE calendar_events SET revision = OLD.revision + 1 WHERE id = NEW.id AND NEW.revision = OLD.revision;
    -- Moved to another calendar: gone from the old one (a whole series moves together).
    INSERT INTO calendar_changes (calendar_id, href, removed)
        SELECT OLD.calendar_id, COALESCE(OLD.dav_href, OLD.uid || '.ics', OLD.id || '.ics'), 1
        WHERE OLD.calendar_id != NEW.calendar_id AND OLD.series_id IS NULL;
    INSERT INTO calendar_changes (calendar_id, href) VALUES (NEW.calendar_id, COALESCE(
        (SELECT COALESCE(m.dav_href, m.uid || '.ics') FROM calendar_events m WHERE m.id = NEW.series_id),
        NEW.dav_href, NEW.uid || '.ics', NEW.id || '.ics'));
END;
CREATE TRIGGER calendar_events_removed AFTER DELETE ON calendar_events
BEGIN
    -- A removed changed occurrence changes its series; a removed master removes the resource.
    INSERT INTO calendar_changes (calendar_id, href, removed) VALUES (OLD.calendar_id, COALESCE(
        (SELECT COALESCE(m.dav_href, m.uid || '.ics') FROM calendar_events m WHERE m.id = OLD.series_id),
        OLD.dav_href, OLD.uid || '.ics', OLD.id || '.ics'), OLD.series_id IS NULL);
END;
