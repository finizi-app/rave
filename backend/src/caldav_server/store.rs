//! The CalDAV server's reads and writes of one calendar's events, on the
//! database that holds the calendar (the user's own, or the owner's for a
//! calendar shared with them). Every query is limited to `calendar_id`.
//!
//! A resource is one master row (`series_id IS NULL`) with its changed
//! occurrences (override rows); its name is `dav_href` (what a client
//! PUT it as) or `<uid>.ics`, exactly as the V155 triggers log it in
//! `calendar_changes`. Its ETag is a hash of the revisions of those rows.

use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use super::ical_map::{Fields, Projected};
use crate::db::calendar::{self as cal, CalendarEvent};

/// Resources one calendar may hold (as the CalDAV client's limit).
pub const MAX_RESOURCES: i64 = 20_000;
/// Bytes of objects from calendar apps (`raw_ical`) one calendar may hold:
/// years of a busy calendar written by Outlook, far below
/// [`MAX_RESOURCES`] × [`super::ical_map::MAX_OBJECT_BYTES`].
pub const MAX_CALENDAR_BYTES: i64 = 50 * 1024 * 1024;
/// Bumped when [`super::ical_map::render`] writes objects differently, so
/// clients fetch them again.
const RENDER_VERSION: &str = "4";

/// The name of a master row's resource, as the triggers log it.
const NAME_SQL: &str = "COALESCE(m.dav_href, m.uid || '.ics', m.id || '.ics')";

/// One resource of a calendar.
#[derive(Debug, Clone)]
pub struct Resource {
    pub master_id: String,
    pub name: String,
    pub etag: String,
    pub uid: String,
}

fn etag(parts: &str) -> String {
    let mut h = Sha256::new();
    h.update(RENDER_VERSION.as_bytes());
    h.update(parts.as_bytes());
    let d = h.finalize();
    d.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

fn resources_where(conn: &Connection, calendar: i64, extra: &str, arg: Option<&str>) -> Result<Vec<Resource>, String> {
    let q = format!(
        "SELECT m.id, {NAME_SQL}, m.revision || ':' || m.updated_at || ':' || m.calendar_id,
                (SELECT group_concat(x, ',') FROM (SELECT o.id || ':' || o.revision || ':' || o.updated_at AS x
                    FROM calendar_events o WHERE o.series_id = m.id ORDER BY o.id)),
                COALESCE(m.uid, '')
         FROM calendar_events m WHERE m.calendar_id = ?1 AND m.series_id IS NULL{extra} ORDER BY m.id"
    );
    let mut st = conn.prepare(&q).map_err(sql)?;
    let map = |r: &rusqlite::Row| -> rusqlite::Result<Resource> {
        let (id, name, own, others): (String, String, String, Option<String>) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        Ok(Resource { etag: etag(&format!("{id}|{own}|{}", others.unwrap_or_default())), master_id: id, name, uid: r.get(4)? })
    };
    let rows = match arg {
        Some(a) => st.query_map(params![calendar, a], map).map_err(sql)?.collect::<Result<Vec<_>, _>>(),
        None => st.query_map(params![calendar], map).map_err(sql)?.collect::<Result<Vec<_>, _>>(),
    }
    .map_err(sql)?;
    // Two masters of the same name (an UID imported twice): the oldest one is served.
    let mut seen = std::collections::HashSet::new();
    Ok(rows.into_iter().filter(|r| seen.insert(r.name.clone())).collect())
}

/// Every resource of a calendar.
pub fn list(conn: &Connection, calendar: i64) -> Result<Vec<Resource>, String> {
    resources_where(conn, calendar, "", None)
}

/// The resource of that name.
pub fn find(conn: &Connection, calendar: i64, name: &str) -> Result<Option<Resource>, String> {
    Ok(resources_where(conn, calendar, &format!(" AND {NAME_SQL} = ?2"), Some(name))?.into_iter().next())
}

/// The name of the resource holding an UID (another PUT of the same event under another name is refused).
pub fn name_of_uid(conn: &Connection, calendar: i64, uid: &str) -> Result<Option<String>, String> {
    conn.query_row(
        &format!("SELECT {NAME_SQL} FROM calendar_events m WHERE m.calendar_id = ?1 AND m.series_id IS NULL AND m.uid = ?2 ORDER BY m.id LIMIT 1"),
        params![calendar, uid],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql)
}

/// How many resources a calendar holds.
pub fn count(conn: &Connection, calendar: i64) -> Result<i64, String> {
    conn.query_row("SELECT COUNT(*) FROM calendar_events WHERE calendar_id = ?1 AND series_id IS NULL", [calendar], |r| r.get(0)).map_err(sql)
}

/// Bytes of the objects from calendar apps a calendar holds (see [`MAX_CALENDAR_BYTES`]).
pub fn stored_bytes(conn: &Connection, calendar: i64) -> Result<i64, String> {
    conn.query_row("SELECT COALESCE(SUM(octet_length(raw_ical)), 0) FROM calendar_events WHERE calendar_id = ?1", [calendar], |r| r.get(0)).map_err(sql)
}

/// Bytes of the object a resource holds now (0 without one).
pub fn object_bytes(conn: &Connection, master_id: &str) -> Result<i64, String> {
    conn.query_row("SELECT COALESCE(octet_length(raw_ical), 0) FROM calendar_events WHERE id = ?1", [master_id], |r| r.get(0))
        .optional()
        .map(Option::unwrap_or_default)
        .map_err(sql)
}

/// A resource's rows: the master (as stored, not an occurrence), its changed
/// occurrences, the last object a client sent.
pub struct Loaded {
    pub master: CalendarEvent,
    pub overrides: Vec<CalendarEvent>,
    pub raw: Option<String>,
    /// A meeting Rave sent the invitations of (`i_organize`): the guests'
    /// answers that came back by mail (address → PARTSTAT). `None` for
    /// everything else (the object says what it says).
    pub answers: Option<BTreeMap<String, String>>,
}

impl Loaded {
    /// The object a client gets: the rows (and the last object a client
    /// sent) with the guests' answers on their ATTENDEE lines. A meeting
    /// that names no organizer is its organizer's by the sharing rules
    /// (`sharing::organizer_of`: who made it while they may still change
    /// the calendar, else the calendar's owner).
    pub fn render(&self, who: &crate::calendar::sharing::Organizers) -> Option<String> {
        let organizer = crate::calendar::sharing::organizer_of(&self.master, who).unwrap_or_else(|| who.owner.clone());
        let text = super::ical_map::render(&self.master, &self.overrides, self.raw.as_deref(), &organizer)?;
        Some(match &self.answers {
            Some(answers) => super::ical_map::with_answers(&text, answers),
            None => text,
        })
    }
}

fn answers_of(json: Option<&str>) -> BTreeMap<String, String> {
    crate::calendar::scheduling::own::read_statuses(json).into_iter().map(|(k, v)| (k, v.partstat)).collect()
}

pub fn load(conn: &Connection, calendar: i64, master_id: &str) -> Result<Option<Loaded>, String> {
    let row: Option<(Option<String>, bool, Option<String>)> = conn
        .query_row(
            "SELECT raw_ical, i_organize, guest_status FROM calendar_events WHERE id = ?1 AND calendar_id = ?2 AND series_id IS NULL",
            params![master_id, calendar],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?)),
        )
        .optional()
        .map_err(sql)?;
    let Some((raw, organizes, answers)) = row else { return Ok(None) };
    let answers = organizes.then(|| answers_of(answers.as_deref()));
    let Some(master) = cal::get_row(conn, master_id)? else { return Ok(None) };
    let ids: Vec<String> = conn
        .prepare("SELECT id FROM calendar_events WHERE series_id = ?1 AND calendar_id = ?2 ORDER BY id")
        .and_then(|mut st| st.query_map(params![master_id, calendar], |r| r.get(0))?.collect())
        .map_err(sql)?;
    let mut overrides = Vec::new();
    for id in ids {
        if let Some(o) = cal::get_row(conn, &id)? {
            overrides.push(o);
        }
    }
    Ok(Some(Loaded { master, overrides, raw, answers }))
}

/// The calendar's newest change (its ctag), and the highest change pruned
/// from the log (a sync token below it may have missed changes).
pub fn sync_state(conn: &Connection, calendar: i64) -> Result<(i64, i64), String> {
    let ctag = crate::db::calendars::ctag(conn, calendar).map_err(|e| e.to_string())?;
    let pruned = crate::db::calendars::pruned_seq(conn).map_err(|e| e.to_string())?;
    Ok((ctag, pruned))
}

/// Resource names changed or removed after change `since`, each once, in
/// the order of their last change: (name, that change).
pub fn changes_since(conn: &Connection, calendar: i64, since: i64) -> Result<Vec<(String, i64)>, String> {
    let mut st = conn
        .prepare("SELECT href, MAX(seq) AS s FROM calendar_changes WHERE calendar_id = ?1 AND seq > ?2 GROUP BY href ORDER BY s")
        .map_err(sql)?;
    let rows = st.query_map(params![calendar, since], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql)
}

fn json(list: &[String]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".to_string())
}

/// One row's modelled columns from fields.
fn write_fields(conn: &Connection, id: &str, f: &Fields) -> Result<(), String> {
    conn.execute(
        "UPDATE calendar_events SET title = ?2, description = ?3, location = ?4, start_time = ?5, end_time = ?6,
            all_day = ?7, recurrence_rule = ?8, attendees = ?9, organizer = ?10, status = ?11, meeting_url = ?12,
            reminder_minutes = ?13, time_zone = ?14, exdates = ?15,
            updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
         WHERE id = ?1",
        params![
            id,
            f.title,
            f.description,
            f.location,
            f.start,
            f.end,
            f.all_day as i32,
            f.rule,
            json(&f.attendees),
            f.organizer,
            f.status,
            f.url,
            f.reminder,
            f.time_zone,
            (!f.exdates.is_empty()).then(|| json(&f.exdates)),
        ],
    )
    .map(|_| ())
    .map_err(sql)
}

/// A new row of a calendar: its id, calendar, UID and series columns; the
/// rest follows in [`write_fields`] (one change logged by the insert, one by the update).
fn insert_row(conn: &Connection, id: &str, calendar: i64, uid: &str, series: Option<(&str, &str)>, href: Option<&str>, actor: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO calendar_events (id, title, start_time, end_time, source, calendar_id, uid, series_id, recurrence_id, dav_href, created_by, updated_by)
         VALUES (?1, '', '', '', 'manual', ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![id, calendar, uid, series.map(|s| s.0), series.map(|s| s.1), href, actor],
    )
    .map(|_| ())
    .map_err(sql)
}

/// A write transaction of its own, or the caller's already open on the
/// connection (which the caller commits).
enum Tx<'a> {
    Own(rusqlite::Transaction<'a>),
    Joined(&'a Connection),
}

impl<'a> Tx<'a> {
    fn begin(conn: &'a Connection) -> rusqlite::Result<Self> {
        Ok(if conn.is_autocommit() { Tx::Own(crate::db::write_tx(conn)?) } else { Tx::Joined(conn) })
    }

    fn commit(self) -> rusqlite::Result<()> {
        match self {
            Tx::Own(t) => t.commit(),
            Tx::Joined(_) => Ok(()),
        }
    }
}

impl std::ops::Deref for Tx<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            Tx::Own(t) => t,
            Tx::Joined(c) => c,
        }
    }
}

/// Store a client's object as the resource `name`: the master row (made,
/// or changed in place so its id, author and change log go on), its
/// changed occurrences replaced, the object kept in `raw_ical`. Returns the
/// master's id. In one transaction: the caller's when one is open (a PUT
/// checks its preconditions in it), else its own.
pub fn put(conn: &Connection, calendar: i64, existing: Option<&str>, name: &str, p: &Projected, raw: &str, actor: &str) -> Result<String, String> {
    let tx = Tx::begin(conn).map_err(sql)?;
    let master = match existing {
        Some(id) => id.to_string(),
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            insert_row(&tx, &id, calendar, &p.uid, None, Some(name), actor)?;
            id
        }
    };
    write_fields(&tx, &master, &p.master)?;
    // The client's SEQUENCE (it raises it for its changes): the scheduling
    // engine goes on from it when the web changes the event later.
    tx.execute(
        "UPDATE calendar_events SET uid = ?2, raw_ical = ?3, raw_timing = ?4, updated_by = ?5,
                sequence = MAX(sequence, ?6)
         WHERE id = ?1",
        params![master, p.uid, raw, p.raw_timing as i32, actor, sequence_of(raw, &p.uid)],
    )
    .map_err(sql)?;
    tx.execute("DELETE FROM calendar_events WHERE series_id = ?1 AND calendar_id = ?2", params![master, calendar]).map_err(sql)?;
    for (rid, f) in &p.overrides {
        let id = cal::occurrence_id(&master, rid);
        insert_row(&tx, &id, calendar, &p.uid, Some((&master, rid)), None, actor)?;
        write_fields(&tx, &id, f)?;
    }
    tx.commit().map_err(sql)?;
    Ok(master)
}

/// SEQUENCE of an object's master event (0 when it has none).
fn sequence_of(raw: &str, uid: &str) -> i64 {
    let Some(ical) = crate::calendar::ical_edit::Ical::parse(raw) else { return 0 };
    ical.events_of(uid)
        .find(|c| c.get("RECURRENCE-ID").is_none())
        .and_then(|c| c.value("SEQUENCE"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// Delete a resource (the master and its changed occurrences), in the
/// caller's transaction when one is open, else in one of its own.
pub fn delete(conn: &Connection, calendar: i64, master_id: &str) -> Result<bool, String> {
    crate::db::write_atomic(conn, |tx| {
        tx.execute("DELETE FROM calendar_events WHERE series_id = ?1 AND calendar_id = ?2", params![master_id, calendar]).map_err(sql)?;
        let n = tx.execute("DELETE FROM calendar_events WHERE id = ?1 AND calendar_id = ?2", params![master_id, calendar]).map_err(sql)?;
        Ok(n > 0)
    })
}

/// The colours the web gave changed occurrences of a series (a client's
/// object does not carry them), by RECURRENCE-ID as stored.
pub fn override_colors(conn: &Connection, master_id: &str) -> Result<Vec<(String, String)>, String> {
    let mut st = conn
        .prepare("SELECT recurrence_id, color FROM calendar_events WHERE series_id = ?1 AND recurrence_id IS NOT NULL AND color IS NOT NULL")
        .map_err(sql)?;
    let rows = st.query_map([master_id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(sql)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql)
}

/// After a PUT replaced the changed occurrences: the colours of those that
/// are still there (same RECURRENCE-ID) back on them.
pub fn restore_override_colors(conn: &Connection, master_id: &str, colors: &[(String, String)]) -> Result<(), String> {
    for (rid, color) in colors {
        conn.execute(
            "UPDATE calendar_events SET color = ?3 WHERE series_id = ?1 AND recurrence_id = ?2 AND color IS NOT ?3",
            params![master_id, rid, color],
        )
        .map_err(sql)?;
    }
    Ok(())
}

/// After a client changed a meeting (`before` → `after`, as the client
/// sees them): the guests' stored answers still hold for guests who stay,
/// and none hold after a significant change (new time, place, repetition:
/// RFC 5546 §2.1.4, they are asked again), as the web form does. Writes
/// only when something changes (each write bumps the revision).
pub fn keep_answers(conn: &Connection, master_id: &str, before: &str, after: &str) -> Result<(), String> {
    use crate::calendar::scheduling::{significant_change, Object};
    let stored: Option<Option<String>> =
        conn.query_row("SELECT guest_status FROM calendar_events WHERE id = ?1", [master_id], |r| r.get(0)).optional().map_err(sql)?;
    let Some(Some(json)) = stored else { return Ok(()) };
    let statuses = crate::calendar::scheduling::own::read_statuses(Some(&json));
    if statuses.is_empty() {
        return Ok(());
    }
    let (Some(b), Some(a)) = (Object::parse(before, None), Object::parse(after, None)) else { return Ok(()) };
    let kept: crate::calendar::scheduling::own::Statuses = if significant_change(&b, &a) {
        Default::default()
    } else {
        let guests: Vec<String> = a.guests().into_iter().map(|g| g.email).collect();
        statuses.iter().filter(|(k, _)| guests.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    if kept == statuses {
        return Ok(());
    }
    let json = (!kept.is_empty()).then(|| serde_json::to_string(&kept).unwrap_or_default());
    conn.execute("UPDATE calendar_events SET guest_status = ?2 WHERE id = ?1", params![master_id, json]).map_err(sql)?;
    Ok(())
}
