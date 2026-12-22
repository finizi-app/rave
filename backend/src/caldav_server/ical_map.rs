//! iCalendar objects and Rave's event rows, for the CalDAV server.
//!
//! - [`project`] reads a client's object (one UID: the master VEVENT and its
//!   overrides) into what Rave models of each VEVENT ([`Fields`]), in the
//!   stored forms of `calendar_events` (all-day events as the web form
//!   stores them, `T00:00:00` to `T23:59:59` of the last day; zoned times as
//!   wall-clock times with `time_zone`; UTC with `Z`; floating as is).
//! - [`render`] writes a resource from its rows. When the rows still say
//!   what the last object a client sent says (`raw_ical`), that object is
//!   served byte for byte, so X- properties, extra alarms, ATTACH, RDATE...
//!   survive; when Rave changed the event since, the object is changed field
//!   by field ([`merge`]): only what differs is rewritten, every other line
//!   stays as the client wrote it.
//! - Comparison is always projection against projection, so whatever the
//!   projection normalises (clipped text, unsafe links) cannot make a
//!   resource look changed.

use chrono::{Duration, NaiveDate, NaiveDateTime, TimeZone};
use chrono_tz::Tz;

use crate::calendar::ical_edit::{self as ie, Component, Dt, DtProp, Ical};
use crate::calendar::{feed, ics, tz};
use crate::db::calendar::{format_stored_time, parse_stored_time, CalendarEvent, TimeForm};

/// Largest object a client may PUT (bytes). Large enough for a long meeting
/// series whose hundreds of changed occurrences each repeat the guest list
/// and an HTML description (as Outlook writes them); attachments are links.
pub const MAX_OBJECT_BYTES: usize = 512 * 1024;
/// Changed occurrences (VEVENTs with RECURRENCE-ID) in one object.
pub const MAX_OVERRIDES: usize = 1000;
/// Longest text kept (characters) for the title and place.
const MAX_TEXT_CHARS: usize = ics::MAX_TEXT_CHARS;
/// Reminders further ahead than four weeks never fire.
const MAX_REMINDER_MINUTES: i64 = 28 * 24 * 60;
/// Years an event may start in.
const YEARS: std::ops::RangeInclusive<i32> = 1900..=2200;
/// The content type of a resource.
pub const CONTENT_TYPE: &str = "text/calendar; charset=utf-8; component=vevent";

/// What Rave models of one VEVENT, in stored forms.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Fields {
    pub title: String,
    pub description: String,
    pub location: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    /// IANA zone of zoned (stored as wall-clock) times.
    pub time_zone: Option<String>,
    /// The first RRULE (master only).
    pub rule: Option<String>,
    /// Removed occurrences, in the master's stored form (master only).
    pub exdates: Vec<String>,
    pub status: String,
    pub url: Option<String>,
    pub organizer: String,
    pub attendees: Vec<String>,
    pub reminder: Option<i64>,
}

/// A client's object as Rave stores it.
#[derive(Debug, Clone, PartialEq)]
pub struct Projected {
    pub uid: String,
    pub master: Fields,
    /// Timing Rave's rows cannot hold (RDATE, EXRULE, several RRULEs, a rule
    /// the web form cannot edit): kept in `raw_ical`, the web offers delete only.
    pub raw_timing: bool,
    /// Changed occurrences: (original start in the master's stored form, fields).
    pub overrides: Vec<(String, Fields)>,
}

/// Why an object is refused (a CalDAV precondition, 403).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not iCalendar (`CALDAV:valid-calendar-data`).
    NotCalendar,
    /// A VTODO, VJOURNAL... (`CALDAV:supported-calendar-component`).
    Component,
    /// Not one event: several UIDs, no master, METHOD, too many overrides,
    /// no usable start (`CALDAV:valid-calendar-object-resource`).
    Invalid,
}

impl Refusal {
    pub fn condition(self) -> &'static str {
        match self {
            Refusal::NotCalendar => "valid-calendar-data",
            Refusal::Component => "supported-calendar-component",
            Refusal::Invalid => "valid-calendar-object-resource",
        }
    }
}

// ---------------------------------------------------------------------------
// Reading an object
// ---------------------------------------------------------------------------

/// Whether `c` may stand in an XML 1.0 document (a REPORT's
/// `calendar-data`): no C0 controls but tab and line ends, no U+FFFE/U+FFFF.
/// iCalendar (RFC 5545 §3.1, `CONTROL`) does not allow those in values either.
pub fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{FFFE}' && c != '\u{FFFF}')
}

/// `s` with each character [`xml_char`] refuses as a space (borrowed when there is none).
pub fn xml_clean(s: &str) -> std::borrow::Cow<'_, str> {
    if s.chars().all(xml_char) {
        return std::borrow::Cow::Borrowed(s);
    }
    std::borrow::Cow::Owned(s.chars().map(|c| if xml_char(c) { c } else { ' ' }).collect())
}

fn clip_chars(s: &str, max: usize) -> String {
    ics::clip_chars(s, max)
}

/// A cal-address (`mailto:a@b`) as a lower-case address.
pub fn address(v: &str) -> String {
    let v = v.trim();
    let v = if v.len() >= 7 && v[..7].eq_ignore_ascii_case("mailto:") { &v[7..] } else { v };
    v.trim().to_lowercase()
}

/// An attendee as Rave stores it (`Name <a@b>` or `a@b`) as an address.
fn stored_address(v: &str) -> String {
    let v = v.trim();
    let inner = match (v.rfind('<'), v.rfind('>')) {
        (Some(a), Some(b)) if a < b => &v[a + 1..b],
        _ => v,
    };
    address(inner)
}

/// The wall-clock time of `dt` in the shape of `shape` (a start): instants
/// moved into its zone (or UTC), floating times and dates as they read.
fn in_shape(dt: Dt, shape: Dt) -> NaiveDateTime {
    match (shape, dt) {
        (_, Dt::Date(d)) => d.and_hms_opt(0, 0, 0).unwrap_or_default(),
        (Dt::Utc(_), other) => other.instant(),
        (Dt::Zoned(_, z), Dt::Utc(_) | Dt::Zoned(..)) => z.from_utc_datetime(&dt.instant()).naive_local(),
        (_, other) => other.wall(),
    }
}

/// How a start is stored: the text, its form, and the zone of a zoned time.
fn stored_start(dt: Dt) -> (String, TimeForm, Option<String>) {
    match dt {
        Dt::Date(d) => (format_stored_time(d.and_hms_opt(0, 0, 0).unwrap_or_default(), TimeForm::Floating), TimeForm::Floating, None),
        Dt::Utc(t) => (format_stored_time(t, TimeForm::Utc), TimeForm::Utc, None),
        Dt::Zoned(t, z) => (format_stored_time(t, TimeForm::Floating), TimeForm::Floating, (z != chrono_tz::UTC).then(|| z.name().to_string())),
        Dt::Floating(t) => (format_stored_time(t, TimeForm::Floating), TimeForm::Floating, None),
    }
}

/// A zoned time in UTC is stored as UTC (no zone to keep).
fn normal(dt: Dt) -> Dt {
    match dt {
        Dt::Zoned(t, z) if z == chrono_tz::UTC => Dt::Utc(t),
        other => other,
    }
}

/// The first usable reminder: a DISPLAY or AUDIO alarm relative to the start.
fn reminder_of(c: &Component) -> Option<i64> {
    c.subs("VALARM").into_iter().take(ics::MAX_ALARMS_PER_EVENT).find_map(|lines| {
        let alarm = Component::from_lines(&lines, "\r\n");
        let action = alarm.value("ACTION").map(str::trim).unwrap_or("DISPLAY");
        if !action.eq_ignore_ascii_case("DISPLAY") && !action.eq_ignore_ascii_case("AUDIO") {
            return None;
        }
        let trigger = alarm.get("TRIGGER")?;
        if trigger.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE-TIME"))
            || trigger.param("RELATED").is_some_and(|v| v.eq_ignore_ascii_case("END"))
        {
            return None;
        }
        let seconds = ics::parse_duration_seconds(trigger.value())?;
        let minutes = (-seconds).div_euclid(60);
        (seconds <= 0 && minutes <= MAX_REMINDER_MINUTES).then_some(minutes)
    })
}

/// What Rave models of one VEVENT. `master_shape`: the master's start (for
/// EXDATE and RECURRENCE-ID values), `None` for the master itself.
fn fields_of(cal: &Ical, c: &Component) -> Option<(Fields, Dt)> {
    let start_dt = normal(cal.dt(c.get("DTSTART")?)?.dt);
    if !YEARS.contains(&chrono::Datelike::year(&start_dt.wall())) {
        return None;
    }
    let (start, form, time_zone) = stored_start(start_dt);
    let all_day = start_dt.is_date();
    let end = if let Dt::Date(s) = start_dt {
        let last = match (c.get("DTEND").and_then(|l| cal.dt(l)), c.value("DURATION").and_then(ics::parse_duration_seconds)) {
            (Some(DtProp { dt: Dt::Date(e), .. }), _) => e.pred_opt().unwrap_or(e),
            (None, Some(secs)) if secs > 0 => s + Duration::days((secs + 86_399) / 86_400 - 1),
            _ => s,
        };
        format!("{}T23:59:59", last.max(s).format("%Y-%m-%d"))
    } else {
        let start_wall = in_shape(start_dt, start_dt);
        let end_wall = match (c.get("DTEND").and_then(|l| cal.dt(l)), c.value("DURATION").and_then(ics::parse_duration_seconds)) {
            (Some(e), _) => in_shape(normal(e.dt), start_dt),
            (None, Some(secs)) => start_wall + Duration::seconds(secs.clamp(0, 366 * 86_400)),
            _ => start_wall,
        };
        format_stored_time(end_wall.max(start_wall), form)
    };
    let text = |name: &str| c.value(name).map(feed::unescape).unwrap_or_default();
    let mut title = clip_chars(text("SUMMARY").trim(), MAX_TEXT_CHARS);
    if title.is_empty() {
        title = "(No title)".to_string();
    }
    let status = match c.value("STATUS").map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some(s @ ("tentative" | "cancelled")) => s.to_string(),
        _ => "confirmed".to_string(),
    };
    let mut attendees: Vec<String> = Vec::new();
    for l in c.get_all("ATTENDEE") {
        let a = clip_chars(&address(l.value()), MAX_TEXT_CHARS);
        if !a.is_empty() && !attendees.contains(&a) && attendees.len() < ics::MAX_ATTENDEES {
            attendees.push(a);
        }
    }
    let shape_form = |dt: Dt| format_stored_time(in_shape(normal(dt), start_dt), form);
    let exdates = c.get_all("EXDATE").into_iter().flat_map(|l| cal.dts(l)).map(|d| shape_form(d.dt)).collect();
    let fields = Fields {
        title,
        description: ics::clip_bytes(&text("DESCRIPTION"), ics::MAX_DESCRIPTION_BYTES),
        location: clip_chars(text("LOCATION").trim(), MAX_TEXT_CHARS),
        start,
        end,
        all_day,
        time_zone,
        rule: c.value("RRULE").map(str::trim).filter(|r| !r.is_empty() && r.len() <= ics::MAX_RRULE_LEN).map(str::to_string),
        exdates,
        status,
        url: c.value("URL").and_then(|u| crate::calendar::safe_link(u.trim(), false)),
        organizer: c.value("ORGANIZER").map(|o| clip_chars(&address(o), MAX_TEXT_CHARS)).unwrap_or_default(),
        attendees,
        reminder: reminder_of(c),
    };
    Some((fields, start_dt))
}

/// The original start a RECURRENCE-ID names, in the master's stored form.
fn rid_of(cal: &Ical, c: &Component, master: Dt, form: TimeForm) -> Option<String> {
    let rid = cal.dt(c.get("RECURRENCE-ID")?)?;
    Some(format_stored_time(in_shape(normal(rid.dt), master), form))
}

/// RDATE values read per object at most (as `feed` reads them).
const MAX_RDATES: usize = 1_000;

/// One occurrence an RDATE adds to a series, in the master's stored form.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RDate {
    /// Its start (wall-clock for floating and zoned series, UTC for UTC ones).
    pub start: NaiveDateTime,
    /// A PERIOD value's length; `None`: the series' own.
    pub duration: Option<Duration>,
}

/// The occurrences the master's RDATEs add, read from the object a client
/// stored (`raw_ical`), in the stored form of the master's start: the same
/// conversion as EXDATE and RECURRENCE-ID (zoned and UTC values on the
/// master's clock, dates at midnight). `rule`, `all_day` and `form` are the
/// master row's: when the web changed the repetition since, the object
/// served no longer has the RDATEs (see [`merge_component`]), and none are
/// returned; the same when the start changed between dates and times.
pub fn rdates(raw: &str, rule: Option<&str>, all_day: bool, form: TimeForm) -> Vec<RDate> {
    let Some(cal) = Ical::parse(raw) else { return Vec::new() };
    let Some(master) = cal.components().find(|c| c.kind() == "VEVENT" && c.get("RECURRENCE-ID").is_none()) else { return Vec::new() };
    let Some((f, shape)) = fields_of(&cal, master) else { return Vec::new() };
    let raw_form = parse_stored_time(&f.start).map(|(_, x)| x);
    if f.rule.as_deref() != rule || f.all_day != all_day || raw_form != Some(form) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in master.get_all("RDATE") {
        for (p, end) in cal.periods(line) {
            if out.len() >= MAX_RDATES {
                return out;
            }
            let start = in_shape(normal(p.dt), shape);
            if !YEARS.contains(&chrono::Datelike::year(&start)) {
                continue;
            }
            let duration = match end {
                Some(ie::PeriodEnd::At(e)) => Some(in_shape(normal(e), shape) - start),
                Some(ie::PeriodEnd::Seconds(s)) => Some(Duration::seconds(s)),
                None => None,
            }
            .map(|d| d.clamp(Duration::zero(), Duration::days(366)));
            out.push(RDate { start, duration });
        }
    }
    out
}

/// Whether the master's timing needs `raw_ical` to be complete.
fn raw_timing(master: &Component) -> bool {
    master.get("RDATE").is_some()
        || master.get("EXRULE").is_some()
        || master.get_all("RRULE").len() > 1
        || master.value("RRULE").is_some_and(|r| crate::db::calendar_series::validate_rule(r).is_err())
}

/// A client's object, checked: one UID, VEVENTs (and VTIMEZONEs) only, one
/// master, at most [`MAX_OVERRIDES`] changed occurrences.
pub fn project(text: &str) -> Result<(Ical, Projected), Refusal> {
    let cal = Ical::parse(text).ok_or(Refusal::NotCalendar)?;
    project_parsed(&cal).map(|p| (cal, p))
}

fn project_parsed(cal: &Ical) -> Result<Projected, Refusal> {
    // RFC 4791 4.1: a calendar object resource has no METHOD.
    let mut without = cal.clone();
    without.remove_property("METHOD");
    if without != *cal {
        return Err(Refusal::Invalid);
    }
    let mut uid: Option<String> = None;
    let mut master: Option<&Component> = None;
    let mut overrides: Vec<&Component> = Vec::new();
    for c in cal.components() {
        match c.kind().as_str() {
            "VTIMEZONE" => continue,
            "VEVENT" => {}
            _ => return Err(Refusal::Component),
        }
        let u = c.uid().filter(|u| !u.is_empty() && u.len() <= ics::MAX_UID_LEN).ok_or(Refusal::Invalid)?;
        match &uid {
            None => uid = Some(u.to_string()),
            Some(prev) if prev != u => return Err(Refusal::Invalid),
            _ => {}
        }
        if c.get("RECURRENCE-ID").is_some() {
            overrides.push(c);
        } else if master.replace(c).is_some() {
            return Err(Refusal::Invalid);
        }
    }
    let (Some(uid), Some(master)) = (uid, master) else { return Err(Refusal::Invalid) };
    if overrides.len() > MAX_OVERRIDES {
        return Err(Refusal::Invalid);
    }
    let (fields, shape) = fields_of(cal, master).ok_or(Refusal::Invalid)?;
    let form = parse_stored_time(&fields.start).map_or(TimeForm::Floating, |(_, f)| f);
    let mut outs: Vec<(String, Fields)> = Vec::new();
    for o in overrides {
        let rid = rid_of(cal, o, shape, form).ok_or(Refusal::Invalid)?;
        let (mut f, _) = fields_of(cal, o).ok_or(Refusal::Invalid)?;
        f.rule = None;
        f.exdates.clear();
        if outs.iter().any(|(r, _)| *r == rid) {
            return Err(Refusal::Invalid);
        }
        outs.push((rid, f));
    }
    Ok(Projected { uid, master: fields, raw_timing: raw_timing(master), overrides: outs })
}

// ---------------------------------------------------------------------------
// Writing an object from the rows
// ---------------------------------------------------------------------------

/// What the rows of an event hold, as [`Fields`].
pub fn fields_of_row(e: &CalendarEvent, master: bool) -> Fields {
    let attendees: Vec<String> = serde_json::from_str::<Vec<String>>(&e.attendees).unwrap_or_default();
    let mut seen: Vec<String> = Vec::new();
    for a in attendees.iter().map(|a| stored_address(a)).filter(|a| a.contains('@')) {
        if !seen.contains(&a) {
            seen.push(a);
        }
    }
    Fields {
        title: e.title.clone(),
        description: e.description.clone(),
        location: e.location.clone(),
        start: e.start_time.clone(),
        end: e.end_time.clone(),
        all_day: e.all_day,
        time_zone: e.time_zone.clone(),
        rule: if master { e.recurrence_rule.clone() } else { None },
        exdates: if master { e.exdates.as_deref().map(crate::db::calendar::parse_exdates).unwrap_or_default() } else { Vec::new() },
        status: e.status.clone(),
        url: e.meeting_url.clone(),
        organizer: e.organizer.trim().to_lowercase(),
        attendees: seen,
        reminder: e.reminder_minutes,
    }
}

/// The start of stored fields as a date-time of their shape.
fn shape_of(f: &Fields) -> Option<DtProp> {
    let (t, form) = parse_stored_time(&f.start)?;
    if f.all_day {
        return Some(DtProp { dt: Dt::Date(t.date()), tzid: None });
    }
    Some(match form {
        TimeForm::Utc => DtProp { dt: Dt::Utc(t), tzid: None },
        TimeForm::Date => DtProp { dt: Dt::Date(t.date()), tzid: None },
        TimeForm::Floating => match f.time_zone.as_deref().and_then(tz::resolve_tzid) {
            Some(z) if z != chrono_tz::UTC => DtProp { dt: Dt::Zoned(t, z), tzid: Some(z.name().to_string()) },
            _ => DtProp { dt: Dt::Floating(t), tzid: None },
        },
    })
}

/// The last day of an all-day event as stored: the web form's inclusive
/// `T23:59:59` end, or an imported object's exclusive date.
pub(crate) fn all_day_last(start: NaiveDate, end: &str) -> NaiveDate {
    let last = match parse_stored_time(end) {
        Some((t, TimeForm::Date)) => t.date().pred_opt().unwrap_or(t.date()),
        Some((t, _)) if t.time() == chrono::NaiveTime::MIN && t.date() > start => t.date().pred_opt().unwrap_or(t.date()),
        Some((t, _)) => t.date(),
        None => start,
    };
    last.max(start)
}

/// A stored time (`at`, any form) as a value in the shape of `shape`.
fn stored_in_shape(at: &str, shape: &DtProp) -> Option<DtProp> {
    let (t, _) = parse_stored_time(at)?;
    Some(shape.with(shape.dt.with_wall(t)))
}

/// `20261221T101500Z` of a stored timestamp (`updated_at`: RFC 3339 or SQLite's `datetime()`).
fn stamp_of(ts: &str) -> String {
    let t = chrono::DateTime::parse_from_rfc3339(ts)
        .map(|d| d.naive_utc())
        .or_else(|_| NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S"))
        .unwrap_or_default();
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

/// A zone an event's times use: TZID, the zone and the earliest wall time (its VTIMEZONE).
type ZoneUse = (String, Tz, NaiveDateTime);

/// The VEVENT lines of stored fields. `rid`: an override's original start.
fn vevent(uid: &str, f: &Fields, rid: Option<&str>, master: &DtProp, updated_at: &str, organizer: &str) -> Option<(Vec<String>, Option<ZoneUse>)> {
    let start = shape_of(f)?;
    let end = if f.all_day {
        let s = start.dt.wall().date();
        DtProp { dt: Dt::Date(all_day_last(s, &f.end).succ_opt()?), tzid: None }
    } else {
        stored_in_shape(&f.end, &start)?
    };
    let stamp = stamp_of(updated_at);
    let mut lines = vec!["BEGIN:VEVENT".to_string(), format!("UID:{uid}"), format!("DTSTAMP:{stamp}")];
    if let Some(r) = rid {
        lines.push(stored_in_shape(r, master)?.line("RECURRENCE-ID"));
    }
    lines.push(start.line("DTSTART"));
    lines.push(end.line("DTEND"));
    lines.push(format!("SUMMARY:{}", ie::escape_text(&f.title)));
    if !f.location.is_empty() {
        lines.push(format!("LOCATION:{}", ie::escape_text(&f.location)));
    }
    if !f.description.is_empty() {
        lines.push(format!("DESCRIPTION:{}", ie::escape_text(&f.description)));
    }
    if let Some(u) = &f.url {
        lines.push(format!("URL:{}", u.replace(['\r', '\n'], "")));
    }
    if f.status != "confirmed" && !f.status.is_empty() {
        lines.push(format!("STATUS:{}", f.status.to_ascii_uppercase()));
    }
    if let Some(r) = &f.rule {
        lines.push(format!("RRULE:{}", r.replace(['\r', '\n'], "")));
    }
    let ex: Vec<DtProp> = f.exdates.iter().filter_map(|x| stored_in_shape(x, &start)).collect();
    if let Some(l) = DtProp::list_line("EXDATE", &ex) {
        lines.push(l);
    }
    if !f.attendees.is_empty() {
        let org = if f.organizer.is_empty() { organizer.to_lowercase() } else { f.organizer.clone() };
        lines.push(format!("ORGANIZER:mailto:{}", org.replace(['\r', '\n', ';', ':', ','], "")));
        for a in &f.attendees {
            lines.push(format!("ATTENDEE:mailto:{}", a.replace(['\r', '\n', ';', ':', ','], "")));
        }
    }
    lines.push(format!("LAST-MODIFIED:{stamp}"));
    if let Some(m) = f.reminder.filter(|m| (0..=MAX_REMINDER_MINUTES).contains(m)) {
        lines.extend(["BEGIN:VALARM".into(), "ACTION:DISPLAY".into(), "DESCRIPTION:Reminder".into(), format!("TRIGGER:-PT{m}M"), "END:VALARM".into()]);
    }
    lines.push("END:VEVENT".to_string());
    let zone = match start.dt {
        Dt::Zoned(t, z) => Some((start.zone_id().unwrap_or_else(|| z.name().to_string()), z, t)),
        _ => None,
    };
    Some((lines, zone))
}

/// An object written from the rows alone: the master, its changed
/// occurrences, a VTIMEZONE per zone. `organizer`: whose meeting an event
/// with guests and no stored organizer is.
pub fn generate(master: &CalendarEvent, overrides: &[CalendarEvent], organizer: &str) -> Option<Ical> {
    let uid = master.uid.clone().unwrap_or_else(|| format!("{}@rave", master.id));
    let mf = fields_of_row(master, true);
    let shape = shape_of(&mf)?;
    let mut cal = Ical::empty();
    let eol = cal.eol().to_string();
    let mut zones: Vec<(String, Tz, NaiveDateTime)> = Vec::new();
    let (lines, zone) = vevent(&uid, &mf, None, &shape, &master.updated_at, organizer)?;
    zones.extend(zone);
    cal.add_component(Component::from_lines(&lines, &eol));
    for o in overrides {
        let Some(rid) = o.recurrence_id.as_deref() else { continue };
        let Some((lines, zone)) = vevent(&uid, &fields_of_row(o, false), Some(rid), &shape, &o.updated_at, organizer) else { continue };
        zones.extend(zone);
        cal.add_component(Component::from_lines(&lines, &eol));
    }
    for (tzid, z, around) in zones {
        if !cal.has_vtimezone(&tzid) {
            let lines = ie::vtimezone(z, &tzid, around - Duration::days(366), around + Duration::days(5 * 366));
            cal.add_component(Component::from_lines(&lines, &eol));
        }
    }
    Some(cal)
}

/// Each VEVENT of an object by occurrence (`None`: the master), with its
/// fields. An ORGANIZER without guests counts for nothing (Rave writes one
/// only with guests), so an object that names one is not taken as changed
/// and keeps it.
fn by_occurrence(cal: &Ical) -> Vec<(Option<String>, Fields, Component)> {
    let Some(master) = cal.components().find(|c| c.kind() == "VEVENT" && c.get("RECURRENCE-ID").is_none()) else { return Vec::new() };
    let Some((mut mf, shape)) = fields_of(cal, master) else { return Vec::new() };
    let lone_organizer = |f: &mut Fields| {
        if f.attendees.is_empty() {
            f.organizer.clear();
        }
    };
    lone_organizer(&mut mf);
    let form = parse_stored_time(&mf.start).map_or(TimeForm::Floating, |(_, f)| f);
    let mut out = vec![(None, mf, master.clone())];
    for c in cal.components().filter(|c| c.kind() == "VEVENT" && c.get("RECURRENCE-ID").is_some()) {
        if let (Some(rid), Some((mut f, _))) = (rid_of(cal, c, shape, form), fields_of(cal, c)) {
            f.rule = None;
            f.exdates.clear();
            lone_organizer(&mut f);
            out.push((Some(rid), f, c.clone()));
        }
    }
    out
}

/// The lines of `from`'s property `name` replace those of `into`.
fn copy_prop(into: &mut Component, from: &Component, name: &str) {
    into.remove(name);
    for l in from.get_all(name) {
        into.add(l.text());
    }
}

/// `raw`'s VEVENT with what differs from `made`'s rewritten.
fn merge_component(raw: &Component, rf: &Fields, made: &Component, gf: &Fields) -> Component {
    let mut c = raw.clone();
    let props: [(&str, bool); 5] = [
        ("SUMMARY", rf.title != gf.title),
        ("DESCRIPTION", rf.description != gf.description),
        ("LOCATION", rf.location != gf.location),
        ("STATUS", rf.status != gf.status),
        ("URL", rf.url != gf.url),
    ];
    for (name, differs) in props {
        if differs {
            copy_prop(&mut c, made, name);
        }
    }
    let start_moved = rf.start != gf.start || rf.all_day != gf.all_day || rf.time_zone != gf.time_zone;
    if start_moved {
        copy_prop(&mut c, made, "DTSTART");
    }
    if start_moved || rf.end != gf.end {
        c.remove("DURATION");
        copy_prop(&mut c, made, "DTEND");
    }
    if rf.rule != gf.rule {
        c.remove("RDATE");
        c.remove("EXRULE");
        copy_prop(&mut c, made, "RRULE");
    }
    if rf.exdates != gf.exdates || start_moved {
        copy_prop(&mut c, made, "EXDATE");
    }
    if rf.organizer != gf.organizer {
        copy_prop(&mut c, made, "ORGANIZER");
    }
    if rf.attendees != gf.attendees {
        let keep = gf.attendees.clone();
        c.retain("ATTENDEE", |l| keep.contains(&address(l.value())));
        let had: Vec<String> = c.get_all("ATTENDEE").iter().map(|l| address(l.value())).collect();
        for l in made.get_all("ATTENDEE") {
            if !had.contains(&address(l.value())) {
                c.add(l.text());
            }
        }
        if c.get("ORGANIZER").is_none() {
            copy_prop(&mut c, made, "ORGANIZER");
        }
    }
    if rf.reminder != gf.reminder {
        c.remove_subs("VALARM");
        for sub in made.subs("VALARM") {
            c.add_sub(&sub);
        }
    }
    c
}

/// `raw` (the last object a client sent) brought up to the rows' `made`.
pub fn merge(raw: &Ical, made: &Ical) -> Ical {
    let raw_parts = by_occurrence(raw);
    let gen_parts = by_occurrence(made);
    let mut out = raw.clone();
    let mut merged: Vec<Component> = Vec::new();
    for (key, gf, gc) in &gen_parts {
        match raw_parts.iter().find(|(k, _, _)| k == key) {
            Some((_, rf, rc)) => merged.push(merge_component(rc, rf, gc, gf)),
            None => merged.push(gc.clone()),
        }
    }
    out.retain_components(|c| c.kind() != "VEVENT");
    for c in merged {
        out.add_component(c);
    }
    for z in made.components().filter(|c| c.kind() == "VTIMEZONE") {
        let id = z.value("TZID").map(str::trim).unwrap_or_default().to_string();
        if !out.has_vtimezone(&id) {
            out.add_component(z.clone());
        }
    }
    out
}

/// The object a client gets for a resource: the stored object while the
/// rows still say what it says, else the rows' changes applied to it, else
/// (no stored object) the object written from the rows.
pub fn render(master: &CalendarEvent, overrides: &[CalendarEvent], raw: Option<&str>, organizer: &str) -> Option<String> {
    let made = generate(master, overrides, organizer)?;
    let Some((text, raw)) = raw.and_then(|t| Ical::parse(t).map(|c| (t, c))) else { return Some(made.text()) };
    let strip = |parts: Vec<(Option<String>, Fields, Component)>| -> Vec<(Option<String>, Fields)> {
        let mut v: Vec<(Option<String>, Fields)> = parts.into_iter().map(|(k, f, _)| (k, f)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    if strip(by_occurrence(&raw)) == strip(by_occurrence(&made)) {
        return Some(text.to_string());
    }
    Some(merge(&raw, &made).text())
}

/// A meeting Rave sends the invitations of, with the guests' answers that
/// came back by mail (`calendar_events.guest_status`: address → PARTSTAT)
/// on their ATTENDEE lines, so the organizer's calendar app shows who comes.
/// Rave holds the answers: a guest without one is NEEDS-ACTION, whatever the
/// last object a client sent says (after a new time everyone is asked
/// again). The organizer's own line is left alone; `text` comes back
/// unchanged when no line differs.
pub fn with_answers(text: &str, answers: &std::collections::BTreeMap<String, String>) -> String {
    let Some(mut cal) = Ical::parse(text) else { return text.to_string() };
    let mut changed = false;
    for comp in cal.components_mut() {
        if comp.kind() != "VEVENT" {
            continue;
        }
        let organizer = comp.value("ORGANIZER").map(address);
        for l in comp.get_all("ATTENDEE").into_iter().cloned().collect::<Vec<_>>() {
            let who = address(l.value());
            let answer = answers.get(&who).map_or("NEEDS-ACTION", String::as_str);
            let current = l.param("PARTSTAT").unwrap_or_else(|| "NEEDS-ACTION".to_string());
            if !who.contains('@') || organizer.as_deref() == Some(who.as_str()) || current.eq_ignore_ascii_case(answer) {
                continue;
            }
            comp.replace_line(&l, &l.with_param("PARTSTAT", answer));
            changed = true;
        }
    }
    if changed { cal.text() } else { text.to_string() }
}

#[cfg(test)]
#[path = "ical_map_tests.rs"]
mod tests;
