-- Task boards (crate::tasks::board, crate::tasks::shared, docs/tasks.md):
-- any task list can be shown as a Kanban board, and a board can be shared
-- through a Matrix room (a task list of kind 'matrix').
--
-- V116 is left unused on purpose (taken by another branch).
--
-- task_lists' kind CHECK cannot be changed in place: task_lists and tasks are
-- copied out, created again and filled with the same ids (tasks dropped
-- first, so no ON DELETE CASCADE fires), as V082 did for the calendars.

CREATE TEMP TABLE keep_task_lists AS SELECT * FROM task_lists;
CREATE TEMP TABLE keep_tasks AS SELECT * FROM tasks;

DROP TABLE tasks;
DROP TABLE task_lists;

CREATE TABLE task_lists (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    -- local | caldav | google | matrix (a shared board: board_rooms)
    kind TEXT NOT NULL CHECK (kind IN ('local', 'caldav', 'google', 'matrix')),
    -- cal_sources.id (caldav) or google_accounts.id (google); NULL for local
    -- and matrix. No foreign key: removing an account detaches its lists
    -- first (their tasks stay in Rave as a local list unless the user asks
    -- otherwise).
    source_id INTEGER,
    -- The collection's URL (caldav), the tasklist id (google) or the room id
    -- (matrix).
    remote_id TEXT,
    name TEXT NOT NULL,
    color TEXT NOT NULL DEFAULT 'blue',
    can_write INTEGER NOT NULL DEFAULT 1,
    -- A synced list's switch (0: listed on the account's card, not synced, no tasks kept).
    enabled INTEGER NOT NULL DEFAULT 1,
    sync_token TEXT,
    ctag TEXT,
    -- A list that came from an account and was kept when it went away.
    detached INTEGER NOT NULL DEFAULT 0,
    position INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (strftime('%s', 'now')),
    -- The board layout of a list, as JSON in the shape of the shared board's
    -- state event: {"format": 1, "columns": [{"id", "name", "role"}], ...}.
    -- Unknown keys are kept. NULL: the default columns (To do, In progress,
    -- Done). A shared board's is the room's `se.sensnology.rave.board`.
    board TEXT,
    -- What the list opens as.
    view_mode TEXT NOT NULL DEFAULT 'list' CHECK (view_mode IN ('list', 'board')),
    UNIQUE (kind, source_id, remote_id)
);

INSERT INTO task_lists (id, kind, source_id, remote_id, name, color, can_write, enabled, sync_token, ctag, detached, position, created_at)
    SELECT id, kind, source_id, remote_id, name, color, can_write, enabled, sync_token, ctag, detached, position, created_at FROM keep_task_lists;

CREATE TABLE tasks (
    -- Rave's id (a UUID).
    id TEXT PRIMARY KEY,
    list_id INTEGER NOT NULL REFERENCES task_lists(id) ON DELETE CASCADE,
    -- The VTODO's UID (a Google task's id for Google lists, the card id on a
    -- shared board).
    uid TEXT NOT NULL,
    -- CalDAV: the object's path compared percent-decoded, as the server wrote
    -- it, and its etag. Google: the task's id in `href`, its etag.
    href TEXT,
    url_path TEXT,
    etag TEXT,
    raw TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    notes TEXT NOT NULL DEFAULT '',
    -- YYYY-MM-DD (all day), YYYY-MM-DDTHH:MM:SS (wall time in due_zone, or
    -- floating) or YYYY-MM-DDTHH:MM:SSZ.
    due TEXT,
    due_all_day INTEGER NOT NULL DEFAULT 0,
    due_zone TEXT,
    -- VTODO PRIORITY: 0 none, 1 highest .. 9 lowest.
    priority INTEGER NOT NULL DEFAULT 0,
    completed INTEGER NOT NULL DEFAULT 0,
    completed_at TEXT,
    status TEXT,
    -- RELATED-TO;RELTYPE=PARENT (a Google task's parent id).
    parent_uid TEXT,
    -- X-RAVE-MESSAGE: the mail the task was made from.
    mail_message_id TEXT,
    mail_folder TEXT,
    mail_uid INTEGER,
    -- The first VALARM: minutes before DUE (when relative to it) and when it
    -- fires (unix seconds).
    reminder_minutes INTEGER,
    reminder_at INTEGER,
    position TEXT NOT NULL DEFAULT '',
    created_at TEXT,
    updated_at TEXT,
    -- A card's place on its list's board.
    -- column_id: for Rave's own and CalDAV tasks the VTODO's X-RAVE-COLUMN (a
    --   column without a STATUS of its own), read from `raw` like the other
    --   columns; for Google tasks the column as Rave keeps it (Google holds
    --   only needsAction/completed); on a shared board the card's column as
    --   the room has it. The STATUS decides when it disagrees.
    -- order_key: a fractional index (base 62, at most 50 characters, compared
    --   byte-wise); '' sorts after every key, in the list's own order.
    -- archived: left off the board (kept in the list, the calendar and search).
    column_id TEXT,
    order_key TEXT NOT NULL DEFAULT '',
    archived INTEGER NOT NULL DEFAULT 0
);

INSERT INTO tasks (id, list_id, uid, href, url_path, etag, raw, title, notes, due, due_all_day, due_zone, priority, completed,
        completed_at, status, parent_uid, mail_message_id, mail_folder, mail_uid, reminder_minutes, reminder_at, position,
        created_at, updated_at)
    SELECT id, list_id, uid, href, url_path, etag, raw, title, notes, due, due_all_day, due_zone, priority, completed,
        completed_at, status, parent_uid, mail_message_id, mail_folder, mail_uid, reminder_minutes, reminder_at, position,
        created_at, updated_at FROM keep_tasks;

CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_href ON tasks(list_id, href) WHERE href IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_tasks_list ON tasks(list_id, completed);
CREATE INDEX IF NOT EXISTS idx_tasks_due ON tasks(due) WHERE due IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_tasks_reminder ON tasks(reminder_at) WHERE reminder_at IS NOT NULL;

DROP TABLE keep_tasks;
DROP TABLE keep_task_lists;

-- A shared board: the Matrix room behind a list of kind 'matrix'. The board
-- tables are a projection of the room's state and can be read again from
-- the homeserver at any time (crate::tasks::shared).
CREATE TABLE board_rooms (
    list_id INTEGER PRIMARY KEY REFERENCES task_lists(id) ON DELETE CASCADE,
    -- Which of the user's Matrix accounts is in the room.
    account TEXT NOT NULL CHECK (account IN ('main', 'external')),
    room_id TEXT NOT NULL,
    -- The user's Matrix ID on that account.
    user_id TEXT NOT NULL DEFAULT '',
    -- The `se.sensnology.rave.board` event held, and its content as it came
    -- (unknown keys kept; the list's `board` is the readable part of it).
    board_event TEXT,
    board_json TEXT,
    -- Power levels as Rave reads them from m.room.power_levels: the user's,
    -- and what changing cards, the board (columns, settings), invites,
    -- removing people and roles need; members' default.
    my_level INTEGER NOT NULL DEFAULT 0,
    card_level INTEGER NOT NULL DEFAULT 0,
    manage_level INTEGER NOT NULL DEFAULT 50,
    invite_level INTEGER NOT NULL DEFAULT 0,
    kick_level INTEGER NOT NULL DEFAULT 50,
    roles_level INTEGER NOT NULL DEFAULT 100,
    users_default INTEGER NOT NULL DEFAULT 0,
    -- Joined members (for the list's people count).
    members INTEGER NOT NULL DEFAULT 0,
    -- When the whole state was last read (ms); NULL: not yet.
    state_synced_at INTEGER,
    -- When the user's last change notice went to the room (ms).
    notice_at INTEGER,
    UNIQUE (account, room_id)
);

-- One row per card id the room has ever had (a deleted card's state keys
-- stay in the room: counted against the limits).
CREATE TABLE board_cards (
    list_id INTEGER NOT NULL REFERENCES task_lists(id) ON DELETE CASCADE,
    card_id TEXT NOT NULL,
    -- The card's tasks row; NULL while it is deleted or unreadable.
    task_id TEXT,
    -- The `se.sensnology.rave.card` and `.card.place` events held, and their
    -- content as received (unknown keys kept).
    content_event TEXT,
    place_event TEXT,
    content_json TEXT NOT NULL DEFAULT '{}',
    place_json TEXT NOT NULL DEFAULT '{}',
    -- Who last changed it, and when (ms).
    updated_by TEXT,
    updated_ts INTEGER,
    PRIMARY KEY (list_id, card_id)
);
CREATE INDEX idx_board_cards_task ON board_cards(task_id) WHERE task_id IS NOT NULL;

-- The user's changes to shared boards not yet confirmed by the homeserver
-- (also while it cannot be reached). The projection shows them at once.
CREATE TABLE board_outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    list_id INTEGER NOT NULL REFERENCES task_lists(id) ON DELETE CASCADE,
    -- '' for the board and notices.
    card_id TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL CHECK (kind IN ('content', 'place', 'board', 'notice')),
    -- The event the change was made against (content and board: the fields
    -- the user changed are merged into a newer one), and its content.
    base_event TEXT,
    base_json TEXT,
    -- content/board: the fields changed (null: removed); place: the whole
    -- place; notice: one change.
    patch_json TEXT NOT NULL,
    -- Exactly this content goes out (set after a change came in between).
    exact_json TEXT,
    -- Sent: the event id the homeserver gave it and the event it replaced
    -- as Rave saw it; done when the echo shows nothing came in between.
    sent_event TEXT,
    sent_on TEXT,
    sent_at INTEGER,
    -- Sent again once after a change that came in between.
    retried INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_board_outbox_list ON board_outbox(list_id, kind, card_id);
