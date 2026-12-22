-- Scheduling (calendar suite P3, docs/calendar.md "Invitations"): Rave mails
-- invitations, updates and cancellations (iMIP, RFC 6047 / iTIP, RFC 5546) for
-- the events of its own calendars, and applies the answers, updates and
-- cancellations that come back by mail (`crate::calendar::scheduling`).

-- SEQUENCE of the event's iCalendar object (raised for changes the guests
-- must answer again), and the DTSTAMP of the last iTIP message sent or applied.
ALTER TABLE calendar_events ADD COLUMN sequence INTEGER NOT NULL DEFAULT 0;
ALTER TABLE calendar_events ADD COLUMN dtstamp TEXT;
-- 1: the user organizes it (Rave sends its invitations); 0: someone else's
-- meeting (an accepted invitation) or an event without guests.
ALTER TABLE calendar_events ADD COLUMN i_organize INTEGER NOT NULL DEFAULT 0;
-- The guests' answers as the organizer knows them (master rows), JSON keyed by
-- the lower-case address: {"partstat":"ACCEPTED","dtstamp":"20261221T100000Z"}.
-- `attendees` keeps the list of addresses as before; missing = NEEDS-ACTION.
ALTER TABLE calendar_events ADD COLUMN guest_status TEXT;

-- iTIP messages: incoming ones applied (or refused) once each, and outgoing
-- ones (their recipients count against the hourly and daily limits).
CREATE TABLE itip_log (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    at            INTEGER NOT NULL,
    direction     TEXT NOT NULL CHECK (direction IN ('in', 'out')),
    method        TEXT NOT NULL,        -- REQUEST | REPLY | CANCEL | COUNTER | REFRESH
    ical_uid      TEXT NOT NULL,
    -- '' for the whole event (not NULL: the UNIQUE below must hold for it).
    recurrence_id TEXT NOT NULL DEFAULT '',
    sequence      INTEGER NOT NULL,
    -- in: the mail's Message-ID (else a hash of its calendar part); out: the outbox entry.
    message_id    TEXT NOT NULL,
    peer          TEXT NOT NULL,        -- the other address (out: the first recipient)
    recipients    INTEGER NOT NULL DEFAULT 1,
    target        TEXT NOT NULL,        -- the event's id as the API names it
    outcome       TEXT NOT NULL,        -- applied | stale | refused_sender | no_event | ignored | queued
    UNIQUE (direction, message_id, ical_uid, recurrence_id)
);
CREATE INDEX itip_log_uid ON itip_log (ical_uid);
CREATE INDEX itip_log_out ON itip_log (direction, at);

-- An iTIP message waiting in the outbox: its text/calendar part.
ALTER TABLE outbox ADD COLUMN calendar TEXT;
