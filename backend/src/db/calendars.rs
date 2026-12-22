//! Rave's own calendars (V155): several per user, one of them the default
//! (where new events go; it cannot be deleted). Events are in
//! `calendar_events.calendar_id`. The change log (`calendar_changes`) and
//! each event's `revision` are kept by the migration's triggers, so every way
//! of writing an event updates them.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::calendar::CalendarEvent;

/// Most own calendars a user has.
pub const MAX_CALENDARS: i64 = 50;
/// Longest calendar name (characters).
pub const MAX_NAME: usize = 100;

/// One of the user's own calendars.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Calendar {
    pub id: i64,
    /// Random, stable: the CalDAV collection name and what shares point to.
    pub uid: String,
    /// Empty for the default calendar until the user names it (the app shows
    /// its own word for it).
    pub name: String,
    /// A palette name (`calendar::store::PALETTE`).
    pub color: String,
    #[serde(rename = "default")]
    pub is_default: bool,
    pub position: i64,
    /// Events (stored rows: a series counts once, with its changed occurrences).
    pub events: i64,
    /// The identity whose address organizes the meetings of this calendar
    /// and sends their invitations (`calendar::scheduling`); `None`: the
    /// default identity. Never served to members of a shared calendar.
    pub organizer_identity_id: Option<i64>,
}

/// Why a change to a calendar was refused.
#[derive(Debug, PartialEq)]
pub enum CalendarsError {
    NotFound,
    /// The default calendar cannot be deleted.
    IsDefault,
    /// [`MAX_CALENDARS`] reached.
    Limit,
    /// The name is empty or longer than [`MAX_NAME`].
    InvalidName,
    /// Not a palette colour.
    InvalidColor,
    /// A calendar of that uid exists (a CalDAV client's MKCALENDAR).
    Exists,
    /// The organizer identity is not one of the user's own addresses.
    InvalidOrganizer,
    Db(String),
}

impl std::fmt::Display for CalendarsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CalendarsError::NotFound => write!(f, "No such calendar"),
            CalendarsError::IsDefault => write!(f, "The default calendar cannot be deleted"),
            CalendarsError::Limit => write!(f, "At most {MAX_CALENDARS} calendars"),
            CalendarsError::InvalidName => write!(f, "A calendar needs a name of at most {MAX_NAME} characters"),
            CalendarsError::InvalidColor => write!(f, "Not a calendar colour"),
            CalendarsError::Exists => write!(f, "A calendar of that name exists"),
            CalendarsError::InvalidOrganizer => write!(f, "Not one of your own addresses"),
            CalendarsError::Db(e) => write!(f, "calendars: {e}"),
        }
    }
}

impl From<rusqlite::Error> for CalendarsError {
    fn from(e: rusqlite::Error) -> Self {
        CalendarsError::Db(e.to_string())
    }
}

impl From<String> for CalendarsError {
    fn from(e: String) -> Self {
        CalendarsError::Db(e)
    }
}

const COLS: &str = "c.id, c.uid, c.name, c.color, c.is_default, c.position, \
    (SELECT COUNT(*) FROM calendar_events e WHERE e.calendar_id = c.id AND e.series_id IS NULL), c.organizer_identity_id";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Calendar> {
    Ok(Calendar {
        id: r.get(0)?,
        uid: r.get(1)?,
        name: r.get(2)?,
        color: r.get(3)?,
        is_default: r.get::<_, i64>(4)? != 0,
        position: r.get(5)?,
        events: r.get(6)?,
        organizer_identity_id: r.get(7)?,
    })
}

/// The user's calendars: the default first, then by position and age.
pub fn list(conn: &Connection) -> Result<Vec<Calendar>, CalendarsError> {
    let mut st = conn.prepare(&format!("SELECT {COLS} FROM calendars c ORDER BY c.is_default DESC, c.position, c.id"))?;
    let rows = st.query_map([], row)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Calendar>, CalendarsError> {
    Ok(conn.query_row(&format!("SELECT {COLS} FROM calendars c WHERE c.id = ?1"), [id], row).optional()?)
}

/// The default calendar's id (the oldest calendar should the mark be lost).
pub fn default_id(conn: &Connection) -> Result<i64, CalendarsError> {
    conn.query_row("SELECT id FROM calendars ORDER BY is_default DESC, id LIMIT 1", [], |r| r.get(0))
        .optional()?
        .ok_or(CalendarsError::NotFound)
}

/// The calendar a new event goes into: `id` when it is one of the user's,
/// the default when none is given.
pub fn resolve(conn: &Connection, id: Option<i64>) -> Result<i64, CalendarsError> {
    match id {
        None => default_id(conn),
        Some(id) => {
            let found: Option<i64> = conn.query_row("SELECT id FROM calendars WHERE id = ?1", [id], |r| r.get(0)).optional()?;
            found.ok_or(CalendarsError::NotFound)
        }
    }
}

fn checked_name(name: &str) -> Result<String, CalendarsError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(CalendarsError::InvalidName);
    }
    Ok(name.to_string())
}

fn checked_color(color: &str) -> Result<String, CalendarsError> {
    crate::calendar::store::PALETTE
        .iter()
        .find(|(n, _)| *n == color)
        .map(|(n, _)| n.to_string())
        .ok_or(CalendarsError::InvalidColor)
}

/// A new calendar, after the others.
pub fn create(conn: &Connection, name: &str, color: &str) -> Result<Calendar, CalendarsError> {
    create_as(conn, None, name, color)
}

/// [`create`] with the collection name a CalDAV client chose (MKCALENDAR;
/// `crate::caldav_server` checks its shape). `None`: a random one.
/// [`CalendarsError::Exists`] when the user has a calendar of that uid.
pub fn create_as(conn: &Connection, uid: Option<&str>, name: &str, color: &str) -> Result<Calendar, CalendarsError> {
    let (name, color) = (checked_name(name)?, checked_color(color)?);
    super::write_atomic_typed(conn, |c| {
        let count: i64 = c.query_row("SELECT COUNT(*) FROM calendars", [], |r| r.get(0))?;
        if count >= MAX_CALENDARS {
            return Err(CalendarsError::Limit);
        }
        if let Some(uid) = uid
            && c.query_row("SELECT 1 FROM calendars WHERE uid = ?1", [uid], |_| Ok(())).optional()?.is_some()
        {
            return Err(CalendarsError::Exists);
        }
        c.execute(
            "INSERT INTO calendars (uid, name, color, position)
             VALUES (COALESCE(?3, lower(hex(randomblob(16)))), ?1, ?2, (SELECT COALESCE(MAX(position), 0) + 1 FROM calendars))",
            params![name, color, uid],
        )?;
        let id = c.last_insert_rowid();
        get(c, id)?.ok_or(CalendarsError::NotFound)
    })
}

/// What `PUT /api/calendar/calendars/{id}` changes.
#[derive(Debug, Default, Deserialize)]
pub struct CalendarChange {
    pub name: Option<String>,
    pub color: Option<String>,
    /// `true` makes it the default (the old one stops being it); `false` is ignored.
    pub default: Option<bool>,
    pub position: Option<i64>,
    /// The identity that organizes the calendar's meetings; 0: the default identity.
    pub organizer_identity_id: Option<i64>,
}

pub fn update(conn: &Connection, id: i64, change: &CalendarChange) -> Result<Calendar, CalendarsError> {
    let name = change.name.as_deref().map(checked_name).transpose()?;
    let color = change.color.as_deref().map(checked_color).transpose()?;
    super::write_atomic_typed(conn, |c| {
        if get(c, id)?.is_none() {
            return Err(CalendarsError::NotFound);
        }
        if let Some(name) = &name {
            c.execute("UPDATE calendars SET name = ?2 WHERE id = ?1", params![id, name])?;
        }
        if let Some(color) = &color {
            c.execute("UPDATE calendars SET color = ?2 WHERE id = ?1", params![id, color])?;
        }
        if let Some(position) = change.position {
            c.execute("UPDATE calendars SET position = ?2 WHERE id = ?1", params![id, position.clamp(0, 10_000)])?;
        }
        if change.default == Some(true) {
            c.execute("UPDATE calendars SET is_default = (id = ?1)", [id])?;
        }
        match change.organizer_identity_id {
            None => {}
            Some(0) => {
                c.execute("UPDATE calendars SET organizer_identity_id = NULL WHERE id = ?1", [id])?;
            }
            Some(identity) => {
                // One of the user's own addresses (a shared mailbox's sends for the mailbox).
                let own: bool = c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM identities WHERE id = ?1 AND shared_mailbox_id IS NULL)",
                    [identity],
                    |r| r.get(0),
                )?;
                if !own {
                    return Err(CalendarsError::InvalidOrganizer);
                }
                c.execute("UPDATE calendars SET organizer_identity_id = ?2 WHERE id = ?1", params![id, identity])?;
            }
        }
        get(c, id)?.ok_or(CalendarsError::NotFound)
    })
}

/// Deletes a calendar that is not the default, with its events, and its
/// change log. Returns how many events (series counted once) went.
pub fn delete(conn: &Connection, id: i64) -> Result<i64, CalendarsError> {
    super::write_atomic_typed(conn, |c| {
        let cal = get(c, id)?.ok_or(CalendarsError::NotFound)?;
        if cal.is_default {
            return Err(CalendarsError::IsDefault);
        }
        c.execute("DELETE FROM calendar_events WHERE calendar_id = ?1", [id])?;
        c.execute("DELETE FROM calendars WHERE id = ?1", [id])?;
        // The collection is gone (a sync client is told by a 404): its log goes too.
        c.execute("DELETE FROM calendar_changes WHERE calendar_id = ?1", [id])?;
        Ok(cal.events)
    })
}

/// The stored row an event id stands for: the series' master for one of its
/// occurrences (stored or not), else the row itself.
fn master_id(conn: &Connection, event_id: &str) -> Result<Option<String>, CalendarsError> {
    let row: Option<(String, Option<String>)> = conn
        .query_row("SELECT id, series_id FROM calendar_events WHERE id = ?1", [event_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((id, series)) = row {
        return Ok(Some(series.unwrap_or(id)));
    }
    let Some((master, _)) = super::calendar::split_occurrence_id(event_id) else { return Ok(None) };
    let found: Option<String> = conn.query_row("SELECT id FROM calendar_events WHERE id = ?1", [master], |r| r.get(0)).optional()?;
    Ok(found)
}

/// The calendar an event (or an occurrence of a series) is in.
pub fn calendar_of(conn: &Connection, event_id: &str) -> Result<Option<i64>, CalendarsError> {
    let Some(master) = master_id(conn, event_id)? else { return Ok(None) };
    Ok(conn.query_row("SELECT calendar_id FROM calendar_events WHERE id = ?1", [master], |r| r.get(0)).optional()?)
}

/// Moves an event to another of the user's calendars: a series moves whole
/// (its changed occurrences with it). Returns the calendar it was in, or
/// `None` when there is no such event.
pub fn move_event(conn: &Connection, event_id: &str, to: i64) -> Result<Option<i64>, CalendarsError> {
    super::write_atomic_typed(conn, |c| {
        resolve(c, Some(to))?;
        let Some(master) = master_id(c, event_id)? else { return Ok(None) };
        let from: i64 = c.query_row("SELECT calendar_id FROM calendar_events WHERE id = ?1", [&master], |r| r.get(0))?;
        if from != to {
            c.execute(
                "UPDATE calendar_events SET calendar_id = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                 WHERE id = ?1 OR series_id = ?1",
                params![master, to],
            )?;
        }
        Ok(Some(from))
    })
}

/// Events of Rave's own calendars without a colour of their own take their
/// calendar's (so recolouring a calendar recolours them).
pub fn fill_colors(conn: &Connection, events: &mut [CalendarEvent]) -> Result<(), CalendarsError> {
    if !events.iter().any(|e| e.calendar_id.is_some() && e.color.as_deref().is_none_or(str::is_empty)) {
        return Ok(());
    }
    let mut st = conn.prepare("SELECT id, color FROM calendars")?;
    let colors: std::collections::HashMap<i64, String> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    for e in events.iter_mut() {
        if let Some(cal) = e.calendar_id
            && e.color.as_deref().is_none_or(str::is_empty)
        {
            e.color = Some(colors.get(&cal).cloned().unwrap_or_else(|| "blue".to_string()));
        }
    }
    Ok(())
}

/// The calendar's ctag: the last change logged for it (0: none yet). What
/// the CalDAV server serves as getctag and in its sync tokens.
pub fn ctag(conn: &Connection, id: i64) -> Result<i64, CalendarsError> {
    Ok(conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM calendar_changes WHERE calendar_id = ?1", [id], |r| r.get(0))?)
}

/// How long the change log keeps a change: a sync token older than the
/// oldest change left makes a client sync the calendar again.
pub const CHANGES_KEPT_SECS: i64 = 90 * 24 * 3600;

/// `user_meta` key: the highest change number pruned so far. A CalDAV sync
/// token below it may have missed changes and is refused (the client syncs
/// the calendar again).
pub const META_PRUNED_SEQ: &str = "calendar.changes_pruned_seq";

/// Drops changes older than [`CHANGES_KEPT_SECS`], keeping each calendar's
/// last one (its ctag), and remembers the highest one dropped
/// ([`META_PRUNED_SEQ`]).
pub fn prune_changes(conn: &Connection, now: i64) -> Result<usize, CalendarsError> {
    let cut = now - CHANGES_KEPT_SECS;
    let keep = "SELECT MAX(seq) FROM calendar_changes GROUP BY calendar_id";
    let top: Option<i64> = conn.query_row(
        &format!("SELECT MAX(seq) FROM calendar_changes WHERE at < ?1 AND seq NOT IN ({keep})"),
        [cut],
        |r| r.get(0),
    )?;
    let Some(top) = top else { return Ok(0) };
    let n = conn.execute(&format!("DELETE FROM calendar_changes WHERE at < ?1 AND seq NOT IN ({keep})"), [cut])?;
    conn.execute(
        "INSERT INTO user_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = MAX(CAST(value AS INTEGER), CAST(excluded.value AS INTEGER))",
        params![META_PRUNED_SEQ, top.to_string()],
    )?;
    Ok(n)
}

/// The highest change number pruned ([`META_PRUNED_SEQ`]; 0: none).
pub fn pruned_seq(conn: &Connection) -> Result<i64, CalendarsError> {
    let v: Option<String> = conn.query_row("SELECT value FROM user_meta WHERE key = ?1", [META_PRUNED_SEQ], |r| r.get(0)).optional()?;
    Ok(v.and_then(|v| v.parse().ok()).unwrap_or(0))
}

#[cfg(test)]
#[path = "calendars_tests.rs"]
mod tests;
