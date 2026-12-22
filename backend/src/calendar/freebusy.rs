//! Free/busy (#20): when a calendar is busy, without what for.
//!
//! One computation for every place busy time is shown: a calendar shared
//! "Free/busy only" in the web app (`calendar::sharing`), the CalDAV
//! `free-busy-query` REPORT (RFC 4791 §7.10) and a VFREEBUSY request POSTed
//! to the schedule outbox (RFC 6638), both in `crate::caldav_server`.
//!
//! [`busy_in`] reads one database's calendars and returns [`Period`]s:
//! instants (and, for an all-day event, its days) and whether the time is
//! busy or tentative, never a title, place, note, guest, colour or UID.
//!
//! - Cancelled events (`STATUS:CANCELLED`) are not busy; tentative ones are
//!   `BUSY-TENTATIVE`.
//! - Transparent events (`TRANSP:TRANSPARENT`, kept in the object a CalDAV
//!   client wrote) are not busy. An event without TRANSP is busy when it has
//!   times, free when it is all-day: what Apple Calendar and Google write
//!   for new all-day events and what `find_free_time` already assumes
//!   (birthdays and holidays do not block a day). An all-day event written
//!   `TRANSP:OPAQUE` is busy.
//! - Repeating events count per occurrence (the calendar listing's
//!   expansion: changed and removed occurrences as they are).
//! - Floating times are on the event's zone, else the calendar owner's
//!   (`calendar_settings.time_zone`), else UTC; all-day events run from
//!   midnight to midnight on the owner's clock.
//! - Overlapping or touching periods of the same kind are merged, so the
//!   number and edges of back-to-back events are not shown.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension};

use crate::calendar::ical_edit::Ical;
use crate::db;

/// The longest span asked about at once; longer requests are cut to it.
pub const MAX_RANGE_DAYS: i64 = 366;

/// What kind of busy (iCalendar `FBTYPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Busy,
    Tentative,
}

impl Kind {
    pub fn fbtype(self) -> &'static str {
        match self {
            Kind::Busy => "BUSY",
            Kind::Tentative => "BUSY-TENTATIVE",
        }
    }
}

/// A stretch of busy time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub kind: Kind,
    /// An all-day block: its first day and the day after its last, on the
    /// owner's calendar (the instants are those days' midnights there).
    pub days: Option<(NaiveDate, NaiveDate)>,
}

/// `[from, to)` cut to [`MAX_RANGE_DAYS`]; `None` when empty.
pub fn clamp_range(from: DateTime<Utc>, to: DateTime<Utc>) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    if to <= from {
        return None;
    }
    Some((from, to.min(from + Duration::days(MAX_RANGE_DAYS))))
}

/// The owner's calendar zone (UTC when none is saved).
pub fn owner_zone(conn: &Connection) -> Tz {
    db::calendar::saved_time_zone(conn).and_then(|z| z.parse::<Tz>().ok()).unwrap_or(chrono_tz::UTC)
}

/// A RECURRENCE-ID or stored occurrence start, compared by its digits
/// (`2027-03-01T09:00:00Z`, `20270301T090000Z` and `20270301T090000` alike).
fn rid_key(v: &str) -> String {
    let mut k: String = v.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase();
    if k.ends_with('Z') {
        k.pop();
    }
    k
}

/// TRANSP of a master's object: the master's, and changed occurrences' by RECURRENCE-ID.
#[derive(Debug, Default)]
struct Transp {
    master: Option<bool>,
    by_rid: HashMap<String, bool>,
}

/// TRANSP as written in each object a client stored (`raw_ical`), for the
/// masters that have one. `true`: transparent.
fn transparency(conn: &Connection, masters: &HashSet<String>) -> Result<HashMap<String, Transp>, String> {
    let mut out = HashMap::new();
    let mut st = conn
        .prepare("SELECT raw_ical FROM calendar_events WHERE id = ?1 AND raw_ical IS NOT NULL AND instr(upper(raw_ical), 'TRANSP') > 0")
        .map_err(|e| e.to_string())?;
    for id in masters {
        let Some(raw) = st.query_row([id], |r| r.get::<_, String>(0)).optional().map_err(|e| e.to_string())? else { continue };
        let Some(cal) = Ical::parse(&raw) else { continue };
        let mut t = Transp::default();
        for c in cal.components().filter(|c| c.kind() == "VEVENT") {
            let Some(v) = c.value("TRANSP") else { continue };
            let transparent = v.trim().eq_ignore_ascii_case("TRANSPARENT");
            match c.value("RECURRENCE-ID") {
                Some(rid) => {
                    t.by_rid.insert(rid_key(rid), transparent);
                }
                None => t.master = Some(transparent),
            }
        }
        out.insert(id.clone(), t);
    }
    Ok(out)
}

/// An all-day event's first day and the day after its last.
fn all_day_span(start: &str, end: &str) -> Option<(NaiveDate, NaiveDate)> {
    let (s, _) = db::calendar::parse_stored_time(start)?;
    let first = s.date();
    let last = crate::caldav_server::ical_map::all_day_last(first, end);
    Some((first, last.succ_opt()?))
}

fn midnight(zone: Tz, d: NaiveDate) -> Option<DateTime<Utc>> {
    zone.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).earliest().map(|t| t.with_timezone(&Utc))
}

/// The busy time of `calendars` (ids in this database) that overlaps
/// `[from, to)`, merged, earliest first. Periods are not cut to the range.
pub fn busy_in(conn: &Connection, calendars: &[i64], from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Period>, String> {
    if calendars.is_empty() || to <= from {
        return Ok(Vec::new());
    }
    let zone = owner_zone(conn);
    // Stored times are compared as text, floating ones on any clock: two
    // days either side, never too few; each is checked exactly below.
    let fmt = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%S").to_string();
    let (lo, hi) = (fmt(from - Duration::days(2)), fmt(to + Duration::days(2)));
    let events = db::calendar::list_events_in(conn, &lo, &hi, Some(calendars))?;
    let masters: HashSet<String> = events.iter().map(|e| e.series_id.clone().unwrap_or_else(|| e.id.clone())).collect();
    let transp = transparency(conn, &masters)?;
    let mut out = Vec::new();
    for e in &events {
        if e.status.eq_ignore_ascii_case("cancelled") {
            continue;
        }
        let master = e.series_id.as_deref().unwrap_or(&e.id);
        let written = transp.get(master).and_then(|t| e.recurrence_id.as_deref().and_then(|r| t.by_rid.get(&rid_key(r)).copied()).or(t.master));
        if written.unwrap_or(e.all_day) {
            continue;
        }
        let kind = if e.status.eq_ignore_ascii_case("tentative") { Kind::Tentative } else { Kind::Busy };
        let (start, end, days) = if e.all_day {
            let Some((first, after)) = all_day_span(&e.start_time, &e.end_time) else { continue };
            let (Some(s), Some(x)) = (midnight(zone, first), midnight(zone, after)) else { continue };
            (s, x, Some((first, after)))
        } else {
            let z = e.time_zone.as_deref().and_then(|z| z.parse::<Tz>().ok()).unwrap_or(zone);
            let (Some(s), Some(x)) = (crate::mcp::free_time::parse_time(&e.start_time, z), crate::mcp::free_time::parse_time(&e.end_time, z)) else { continue };
            (s, x, None)
        };
        if end <= start || end <= from || start >= to {
            continue;
        }
        out.push(Period { start, end, kind, days });
    }
    Ok(merge(out))
}

/// Overlapping or touching periods of the same kind (and both all-day or
/// both timed) as one; earliest first.
pub fn merge(mut periods: Vec<Period>) -> Vec<Period> {
    periods.sort_by_key(|p| (p.kind, p.days.is_some(), p.start, p.end));
    let mut out: Vec<Period> = Vec::with_capacity(periods.len());
    for p in periods {
        match out.last_mut() {
            Some(cur) if cur.kind == p.kind && cur.days.is_some() == p.days.is_some() && p.start <= cur.end => {
                cur.end = cur.end.max(p.end);
                if let (Some((a, b)), Some((c, d))) = (cur.days, p.days) {
                    cur.days = Some((a.min(c), b.max(d)));
                }
            }
            _ => out.push(p),
        }
    }
    out.sort_by_key(|p| (p.start, p.end, p.kind));
    out
}

/// A UTC time as iCalendar writes it.
pub fn ical_utc(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

/// A VCALENDAR with one VFREEBUSY for `[from, to)`: the periods cut to the
/// range, one FREEBUSY line each. `method`: `REPLY` for the schedule
/// outbox, none for a free-busy-query. `extra`: lines of the VFREEBUSY
/// (ORGANIZER, ATTENDEE, UID), already in iCalendar form.
pub fn vfreebusy(periods: &[Period], from: DateTime<Utc>, to: DateTime<Utc>, method: Option<&str>, extra: &[String]) -> String {
    let mut lines = vec!["BEGIN:VCALENDAR".to_string(), "VERSION:2.0".to_string(), "PRODID:-//Rave//EN".to_string()];
    if let Some(m) = method {
        lines.push(format!("METHOD:{m}"));
    }
    lines.push("BEGIN:VFREEBUSY".to_string());
    lines.push(format!("DTSTAMP:{}", ical_utc(Utc::now())));
    lines.push(format!("DTSTART:{}", ical_utc(from)));
    lines.push(format!("DTEND:{}", ical_utc(to)));
    lines.extend(extra.iter().cloned());
    for p in periods {
        let (s, e) = (p.start.max(from), p.end.min(to));
        if e <= s {
            continue;
        }
        let param = match p.kind {
            Kind::Busy => String::new(),
            k => format!(";FBTYPE={}", k.fbtype()),
        };
        lines.push(format!("FREEBUSY{param}:{}/{}", ical_utc(s), ical_utc(e)));
    }
    lines.push("END:VFREEBUSY".to_string());
    lines.push("END:VCALENDAR".to_string());
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    out
}

#[cfg(test)]
#[path = "freebusy_tests.rs"]
mod tests;
