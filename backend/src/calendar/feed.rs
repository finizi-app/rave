//! Reading a whole iCalendar feed (a calendar subscription) into event
//! instances for storage: shared with any later source that delivers
//! iCalendar objects (CalDAV).
//!
//! - Hostile input is expected. The text is split into its VEVENT and
//!   VTIMEZONE blocks first and each is parsed on its own, so one bad line
//!   costs one event, not the feed. Blocks, lines per event, dates per rule,
//!   instances per series and in all, and the time spent are capped; text
//!   fields are cut ([`super::ics`] limits); links are http(s) only.
//! - Times: `TZID` through [`super::tz`] (IANA, Windows, VTIMEZONE match,
//!   else UTC with a warning); UTC stays UTC; times without a zone stay
//!   floating unless the feed names one (`X-WR-TIMEZONE`). Instants are
//!   stored in UTC; dates as dates (end exclusive).
//! - Recurrence: RRULE expanded on the event's own wall clock (so 09:00 stays
//!   09:00 across daylight saving), plus RDATE, minus EXDATE; overrides
//!   (`RECURRENCE-ID`) replace or cancel their instance, matched by instant
//!   whatever form they are written in (or by day when one side is a date);
//!   an override without its series is shown on its own. Instances are kept
//!   for a window around now ([`window`]).
//! - Alarms (VALARM) are ignored: a subscription reminds only when the user
//!   asks for it per calendar.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use chrono_tz::Tz;
use ical::parser::ical::component::{IcalEvent, IcalTimeZone};
use ical::property::Property;
use sha2::{Digest, Sha256};

use super::http::codes;
use super::ics::{clip_bytes, clip_chars, parse_duration_seconds, MAX_DESCRIPTION_BYTES, MAX_TEXT_CHARS};
use super::tz::{self, Resolved};
use crate::db::calendar::TimeForm;

/// VEVENTs in one feed (series, single events and overrides).
pub const MAX_COMPONENTS: usize = 20_000;
/// Event instances kept from one feed after expansion.
pub const MAX_INSTANCES: usize = 20_000;
/// Instances kept per series in the window (a daily event over three years).
pub const MAX_SERIES_INSTANCES: usize = 1_200;
/// Lines in one VEVENT (with its alarms); a longer one is skipped.
const MAX_EVENT_LINES: usize = 2_000;
/// RDATE and EXDATE values looked at per event.
const MAX_DATES_PER_EVENT: usize = 1_000;
/// Attendees kept per event.
const MAX_ATTENDEES: usize = 100;
/// Lines of calendar properties (name, zone) looked at.
const MAX_HEADER_LINES: usize = 500;
/// Longest calendar name taken from the feed.
const MAX_NAME_CHARS: usize = 200;
/// Wall time for expanding the whole feed.
const EXPAND_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
const YEARS: std::ops::RangeInclusive<i32> = 1900..=2200;

/// Instances are kept from a year back to two years ahead.
pub fn window(now: DateTime<Utc>) -> (NaiveDateTime, NaiveDateTime) {
    let now = now.naive_utc();
    (now - Duration::days(365), now + Duration::days(730))
}

/// One event instance, ready to store.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedEvent {
    /// Stable per series and occurrence (a hash of the UID and the
    /// occurrence's original start), unique in the feed.
    pub key: String,
    /// The feed's UID, when it has one.
    pub uid: Option<String>,
    pub summary: String,
    pub description: String,
    pub location: String,
    /// RFC 3339 UTC, `YYYY-MM-DD` (all day) or floating `YYYY-MM-DDTHH:MM:SS`.
    pub start: String,
    /// As `start`; for all-day events the day after the last.
    pub end: String,
    pub all_day: bool,
    pub status: String,
    pub organizer: String,
    pub attendees: Vec<String>,
    pub url: Option<String>,
    /// For an occurrence of a recurring object: its original start as
    /// [`occurrence_key`] writes it (what RECURRENCE-ID and EXDATE name).
    pub occurrence: Option<String>,
    /// The series' RRULE (an occurrence of a recurring object).
    pub rule: Option<String>,
}

/// How an occurrence is named: `D<yyyymmdd>` for a date, `T<utc>` for a UTC
/// or zoned time (by instant, whatever zone it is written in), `F<wall>`
/// for a floating time.
pub fn occurrence_key(date: Option<NaiveDate>, utc: Option<NaiveDateTime>, floating: Option<NaiveDateTime>) -> Option<String> {
    match (date, utc, floating) {
        (Some(d), _, _) => Some(format!("D{}", d.format("%Y%m%d"))),
        (_, Some(t), _) => Some(format!("T{}", t.format("%Y%m%dT%H%M%S"))),
        (_, _, Some(t)) => Some(format!("F{}", t.format("%Y%m%dT%H%M%S"))),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct ParsedFeed {
    /// `X-WR-CALNAME`.
    pub name: Option<String>,
    pub events: Vec<FeedEvent>,
    /// VEVENTs that could not be read.
    pub skipped: usize,
    /// Time zones read as UTC (nothing matched).
    pub unknown_zones: Vec<String>,
    /// Instances were left out (a cap or the time budget).
    pub truncated: bool,
}

/// Why a feed was not read at all (the last good copy stays).
#[derive(Debug, PartialEq)]
pub struct FeedError(pub &'static str);

/// Whether the body looks like iCalendar (not a login or error page).
pub fn looks_like_calendar(text: &str) -> bool {
    let head = text.trim_start_matches('\u{feff}').trim_start();
    head.get(..15).is_some_and(|h| h.eq_ignore_ascii_case("BEGIN:VCALENDAR"))
}

/// Read a feed. `prefer`: the user's zone, picked among equal VTIMEZONE matches.
pub fn parse_feed(text: &str, now: DateTime<Utc>, prefer: Option<Tz>) -> Result<ParsedFeed, FeedError> {
    if !looks_like_calendar(text) {
        return Err(FeedError(codes::NOT_CALENDAR));
    }
    let blocks = split(text)?;
    let mut out = ParsedFeed { skipped: blocks.skipped, ..ParsedFeed::default() };

    let header = parse_block(&blocks.header.join("\r\n"), false);
    let header_props: Vec<Property> = header.map(|c| c.properties).unwrap_or_default();
    out.name = prop(&header_props, "X-WR-CALNAME").map(|n| clip_chars(unescape(n).trim(), MAX_NAME_CHARS)).filter(|n| !n.is_empty());

    let mut vtimezones: HashMap<String, IcalTimeZone> = HashMap::new();
    for block in &blocks.timezones {
        if let Some(tz) = parse_block(block, true).and_then(|c| c.timezones.into_iter().next())
            && let Some(id) = prop(&tz.properties, "TZID")
        {
            vtimezones.insert(id.to_string(), tz);
        }
    }
    let mut ctx = Ctx { vtimezones, cache: HashMap::new(), prefer, default_zone: None, unknown: Vec::new() };
    ctx.default_zone = prop(&header_props, "X-WR-TIMEZONE").and_then(tz::resolve_tzid);

    let mut masters: Vec<Raw> = Vec::new();
    let mut overrides: HashMap<String, Vec<Raw>> = HashMap::new();
    for block in &blocks.events {
        let Some(ev) = parse_block(block, true).and_then(|c| c.events.into_iter().next()) else {
            out.skipped += 1;
            continue;
        };
        match Raw::read(&ev, &mut ctx) {
            Some(raw) if raw.recurrence_id.is_some() => overrides.entry(raw.uid.clone()).or_default().push(raw),
            Some(raw) => masters.push(raw),
            None => out.skipped += 1,
        }
    }

    let (lo, hi) = window(now);
    let deadline = Instant::now() + EXPAND_BUDGET;
    let mut seen_keys = HashSet::new();
    let mut push = |out: &mut ParsedFeed, ev: FeedEvent| {
        if out.events.len() >= MAX_INSTANCES {
            out.truncated = true;
            return;
        }
        if seen_keys.insert(ev.key.clone()) {
            out.events.push(ev);
        }
    };
    // Master UIDs seen, so a second copy of a series does not take its overrides twice.
    let mut used_uids = HashSet::new();
    for master in &masters {
        if Instant::now() > deadline {
            out.truncated = true;
            break;
        }
        let mut ovs = if used_uids.insert(master.uid.clone()) { overrides.remove(&master.uid).unwrap_or_default() } else { Vec::new() };
        let (instances, cut) = master.instances(lo, hi, deadline, &mut ovs);
        out.truncated |= cut;
        for ev in instances {
            push(&mut out, ev);
        }
        // Overrides that matched no instance of the series: shown on their own.
        for ov in ovs {
            if let Some(ev) = ov.single(lo, hi) {
                push(&mut out, ev);
            }
        }
    }
    // Overrides without a series (invited to one occurrence).
    let mut orphans: Vec<Raw> = overrides.into_values().flatten().collect();
    orphans.sort_by(|a, b| a.uid.cmp(&b.uid));
    for ov in orphans {
        if let Some(ev) = ov.single(lo, hi) {
            push(&mut out, ev);
        }
    }
    out.unknown_zones = ctx.unknown;
    Ok(out)
}

/// The blocks of a feed.
#[derive(Default)]
struct Blocks {
    /// Calendar property lines (folded lines kept with their property).
    header: Vec<String>,
    events: Vec<String>,
    timezones: Vec<String>,
    skipped: usize,
}

fn split(text: &str) -> Result<Blocks, FeedError> {
    let mut b = Blocks::default();
    // (kind, depth, lines, too long)
    let mut current: Option<(&'static str, usize, Vec<&str>, bool)> = None;
    let mut in_calendar = 0usize;
    for line in text.trim_start_matches('\u{feff}').split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let folded = line.starts_with([' ', '\t']);
        let upper = if folded { String::new() } else { line.trim_end().to_ascii_uppercase() };
        let begin = upper.strip_prefix("BEGIN:");
        let end = upper.strip_prefix("END:");
        if let Some((_, depth, lines, too_long)) = current.as_mut() {
            if lines.len() < MAX_EVENT_LINES {
                lines.push(line);
            } else {
                *too_long = true;
            }
            if begin.is_some() {
                *depth += 1;
            } else if end.is_some() {
                *depth -= 1;
                if *depth == 0 {
                    let (kind, _, lines, too_long) = current.take().unwrap_or_default();
                    match (kind, too_long) {
                        (_, true) => b.skipped += 1,
                        ("VEVENT", _) => {
                            if b.events.len() >= MAX_COMPONENTS {
                                return Err(FeedError(codes::TOO_MANY_EVENTS));
                            }
                            b.events.push(lines.join("\r\n"));
                        }
                        ("VTIMEZONE", _) if b.timezones.len() < 200 => b.timezones.push(lines.join("\r\n")),
                        _ => {}
                    }
                }
            }
            continue;
        }
        match (begin, end) {
            (Some("VCALENDAR"), _) => in_calendar += 1,
            (_, Some("VCALENDAR")) => in_calendar = in_calendar.saturating_sub(1),
            (Some(kind), _) if in_calendar > 0 => {
                let kind = match kind {
                    "VEVENT" => "VEVENT",
                    "VTIMEZONE" => "VTIMEZONE",
                    _ => "OTHER",
                };
                current = Some((kind, 1, vec![line], false));
            }
            _ if in_calendar > 0 && b.header.len() < MAX_HEADER_LINES && !line.trim().is_empty() => b.header.push(line.to_string()),
            _ => {}
        }
    }
    Ok(b)
}

/// Parse one block (or the header lines) as a calendar of its own.
fn parse_block(block: &str, component: bool) -> Option<ical::parser::ical::component::IcalCalendar> {
    let text = if component {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{block}\r\nEND:VCALENDAR\r\n")
    } else {
        format!("BEGIN:VCALENDAR\r\n{block}\r\nEND:VCALENDAR\r\n")
    };
    ical::IcalParser::new(std::io::BufReader::new(text.as_bytes())).next()?.ok()
}

fn prop<'a>(props: &'a [Property], name: &str) -> Option<&'a str> {
    props.iter().find(|p| p.name.eq_ignore_ascii_case(name)).and_then(|p| p.value.as_deref())
}

fn param<'a>(p: &'a Property, name: &str) -> Option<&'a str> {
    p.params.as_ref()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(name))?.1.first().map(String::as_str)
}

/// RFC 5545 TEXT escapes: `\n`, `\,`, `\;`, `\\`.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Time zones of the feed, resolved once each.
struct Ctx {
    vtimezones: HashMap<String, IcalTimeZone>,
    cache: HashMap<String, Tz>,
    prefer: Option<Tz>,
    /// `X-WR-TIMEZONE`: the zone of times written without one.
    default_zone: Option<Tz>,
    unknown: Vec<String>,
}

impl Ctx {
    fn zone(&mut self, tzid: &str) -> Tz {
        if let Some(tz) = self.cache.get(tzid) {
            return *tz;
        }
        if self.cache.len() >= 500 {
            return chrono_tz::UTC;
        }
        let r = tz::resolve(tzid, self.vtimezones.get(tzid), self.prefer);
        if r == Resolved::Unknown && self.unknown.len() < 10 {
            self.unknown.push(clip_chars(tzid, 100));
        }
        self.cache.insert(tzid.to_string(), r.zone());
        r.zone()
    }

    /// A DATE or DATE-TIME property value.
    fn when(&mut self, value: &str, p: &Property) -> Option<When> {
        let v = value.trim();
        let date_only = param(p, "VALUE").is_some_and(|x| x.eq_ignore_ascii_case("DATE")) || (v.len() == 8 && !v.contains('T'));
        if date_only {
            let d = NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok()?;
            return YEARS.contains(&chrono::Datelike::year(&d)).then_some(When::Date(d));
        }
        let (body, utc) = match v.strip_suffix(['Z', 'z']) {
            Some(b) => (b, true),
            None => (v, false),
        };
        let t = NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M%S")
            .or_else(|_| NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M"))
            .ok()?;
        if !YEARS.contains(&chrono::Datelike::year(&t)) {
            return None;
        }
        Some(if utc {
            When::Utc(t)
        } else if let Some(tzid) = param(p, "TZID") {
            When::Zoned(t, self.zone(tzid))
        } else if let Some(tz) = self.default_zone {
            When::Zoned(t, tz)
        } else {
            When::Floating(t)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum When {
    Date(NaiveDate),
    Utc(NaiveDateTime),
    Zoned(NaiveDateTime, Tz),
    Floating(NaiveDateTime),
}

impl When {
    /// The wall-clock (or UTC) date-time as written.
    fn wall(self) -> NaiveDateTime {
        match self {
            When::Date(d) => d.and_hms_opt(0, 0, 0).unwrap_or_default(),
            When::Utc(t) | When::Zoned(t, _) | When::Floating(t) => t,
        }
    }

    /// The instant, with dates and floating times read as UTC (close enough
    /// for windows and durations).
    fn approx_utc(self) -> NaiveDateTime {
        match self {
            When::Zoned(t, tz) => tz::to_utc(tz, t).map_or(t, |d| d.naive_utc()),
            other => other.wall(),
        }
    }

    /// The same kind of time at another wall-clock time.
    fn with_wall(self, t: NaiveDateTime) -> When {
        match self {
            When::Date(_) => When::Date(t.date()),
            When::Utc(_) => When::Utc(t),
            When::Zoned(_, tz) => When::Zoned(t, tz),
            When::Floating(_) => When::Floating(t),
        }
    }

    /// Identifies an occurrence: by instant for zoned and UTC times, so a
    /// RECURRENCE-ID or EXDATE written in another zone still matches.
    fn key(self) -> String {
        let k = match self {
            When::Date(d) => occurrence_key(Some(d), None, None),
            When::Utc(_) | When::Zoned(..) => occurrence_key(None, Some(self.approx_utc()), None),
            When::Floating(t) => occurrence_key(None, None, Some(t)),
        };
        k.unwrap_or_default()
    }

    /// The day as written, for matching a date against a date-time.
    fn day(self) -> NaiveDate {
        self.wall().date()
    }

    fn form(self) -> TimeForm {
        match self {
            When::Date(_) => TimeForm::Date,
            When::Utc(_) => TimeForm::Utc,
            // Zoned times recur on their own wall clock.
            When::Zoned(..) | When::Floating(_) => TimeForm::Floating,
        }
    }

    fn stored(self) -> String {
        match self {
            When::Date(d) => d.format("%Y-%m-%d").to_string(),
            When::Utc(_) | When::Zoned(..) => format!("{}Z", self.approx_utc().format("%Y-%m-%dT%H:%M:%S")),
            When::Floating(t) => t.format("%Y-%m-%dT%H:%M:%S").to_string(),
        }
    }

    /// The end of an instance starting here and lasting `secs`.
    fn end_after(self, secs: i64) -> When {
        match self {
            // At least the day itself; whole days, rounded up.
            When::Date(d) => When::Date(d + Duration::days(((secs + 86_399) / 86_400).max(1))),
            When::Utc(t) => When::Utc(t + Duration::seconds(secs)),
            // An exact duration from the instant (stored as UTC).
            When::Zoned(..) => When::Utc(self.approx_utc() + Duration::seconds(secs)),
            When::Floating(t) => When::Floating(t + Duration::seconds(secs)),
        }
    }
}

/// One VEVENT as read.
#[derive(Debug, Clone)]
struct Raw {
    uid: String,
    real_uid: bool,
    recurrence_id: Option<When>,
    start: When,
    /// Seconds.
    duration: i64,
    rrule: Option<String>,
    rdates: Vec<When>,
    /// Lengths (seconds) of RDATE PERIOD values, by occurrence key.
    rdate_lengths: HashMap<String, i64>,
    exdates: Vec<When>,
    cancelled: bool,
    summary: String,
    description: String,
    location: String,
    status: String,
    organizer: String,
    attendees: Vec<String>,
    url: Option<String>,
}

fn mail_of(v: &str) -> String {
    let v = v.trim();
    let v = v.get(..7).filter(|p| p.eq_ignore_ascii_case("mailto:")).map_or(v, |_| &v[7..]);
    clip_chars(v, MAX_TEXT_CHARS)
}

impl Raw {
    fn read(ev: &IcalEvent, ctx: &mut Ctx) -> Option<Raw> {
        let props = &ev.properties;
        let get = |name: &str| props.iter().find(|p| p.name.eq_ignore_ascii_case(name));
        let start_p = get("DTSTART")?;
        let start = ctx.when(start_p.value.as_deref()?, start_p)?;
        let end = get("DTEND").and_then(|p| ctx.when(p.value.as_deref()?, p));
        let duration = match (end, get("DURATION").and_then(|p| parse_duration_seconds(p.value.as_deref()?))) {
            (Some(end), _) => (end.approx_utc() - start.approx_utc()).num_seconds(),
            (None, Some(d)) => d,
            (None, None) if matches!(start, When::Date(_)) => 86_400,
            (None, None) => 0,
        }
        .clamp(0, 366 * 86_400);
        let summary = clip_chars(unescape(prop(props, "SUMMARY").unwrap_or_default()).trim(), MAX_TEXT_CHARS);
        let dtstart_raw = start_p.value.clone().unwrap_or_default();
        let (uid, real_uid) = match prop(props, "UID").map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) if u.len() <= super::ics::MAX_UID_LEN => (u.to_string(), true),
            Some(_) => return None,
            // No UID: one from the start and title (not promised to be stable).
            None => (format!("synthetic-{}", &hex(&format!("{dtstart_raw}|{summary}"))[..24]), false),
        };
        let mut dates = |name: &str| -> Vec<(When, Option<i64>)> {
            let mut out = Vec::new();
            for p in props.iter().filter(|p| p.name.eq_ignore_ascii_case(name)) {
                for v in p.value.as_deref().unwrap_or_default().split(',') {
                    if out.len() >= MAX_DATES_PER_EVENT {
                        return out;
                    }
                    // A PERIOD (start/end or start/duration): its start, and its length.
                    let (v, end) = v.split_once('/').map_or((v, None), |(v, e)| (v, Some(e.trim())));
                    let Some(w) = ctx.when(v, p) else { continue };
                    let length = end.and_then(|e| {
                        if e.trim_start_matches(['+', '-']).starts_with(['P', 'p']) {
                            parse_duration_seconds(e)
                        } else {
                            ctx.when(e, p).map(|e| (e.approx_utc() - w.approx_utc()).num_seconds())
                        }
                    });
                    out.push((w, length.map(|l| l.clamp(0, 366 * 86_400))));
                }
            }
            out
        };
        let rdated = dates("RDATE");
        let rdate_lengths = rdated.iter().filter_map(|(w, l)| l.map(|l| (w.key(), l))).collect();
        let rdates = rdated.into_iter().map(|(w, _)| w).collect();
        let exdates = dates("EXDATE").into_iter().map(|(w, _)| w).collect();
        let recurrence_id = get("RECURRENCE-ID").and_then(|p| ctx.when(p.value.as_deref()?, p));
        let status = prop(props, "STATUS").unwrap_or("CONFIRMED").trim().to_ascii_lowercase();
        let rrule = prop(props, "RRULE")
            .map(str::trim)
            .filter(|r| !r.is_empty() && r.len() <= super::ics::MAX_RRULE_LEN)
            .map(str::to_string);
        Some(Raw {
            uid,
            real_uid,
            recurrence_id,
            start,
            duration,
            rrule,
            rdates,
            rdate_lengths,
            exdates,
            cancelled: status == "cancelled",
            summary: if summary.is_empty() { "(No title)".to_string() } else { summary },
            description: clip_bytes(&unescape(prop(props, "DESCRIPTION").unwrap_or_default()), MAX_DESCRIPTION_BYTES),
            location: clip_chars(unescape(prop(props, "LOCATION").unwrap_or_default()).trim(), MAX_TEXT_CHARS),
            status: match status.as_str() {
                "tentative" | "cancelled" => status,
                _ => "confirmed".to_string(),
            },
            organizer: prop(props, "ORGANIZER").map(mail_of).unwrap_or_default(),
            attendees: props
                .iter()
                .filter(|p| p.name.eq_ignore_ascii_case("ATTENDEE"))
                .filter_map(|p| p.value.as_deref().map(mail_of))
                .filter(|a| !a.is_empty())
                .take(MAX_ATTENDEES)
                .collect(),
            url: prop(props, "URL").and_then(|u| super::safe_link(u, false)),
        })
    }

    /// The instance starting at `start` (the occurrence `occurrence`).
    fn instance(&self, occurrence: When, start: When, duration: i64) -> FeedEvent {
        FeedEvent {
            key: hex(&format!("{}|{}", self.uid, occurrence.key()))[..32].to_string(),
            uid: self.real_uid.then(|| self.uid.clone()),
            summary: self.summary.clone(),
            description: self.description.clone(),
            location: self.location.clone(),
            start: start.stored(),
            end: start.end_after(duration).stored(),
            all_day: matches!(start, When::Date(_)),
            status: self.status.clone(),
            organizer: self.organizer.clone(),
            attendees: self.attendees.clone(),
            url: self.url.clone(),
            occurrence: (self.rrule.is_some() || !self.rdates.is_empty() || self.recurrence_id.is_some()).then(|| occurrence.key()),
            rule: self.rrule.clone(),
        }
    }

    fn in_window(start: When, duration: i64, lo: NaiveDateTime, hi: NaiveDateTime) -> bool {
        let s = start.approx_utc();
        // A day of slack for dates and floating times in any zone.
        s <= hi + Duration::days(1) && s + Duration::seconds(duration) >= lo - Duration::days(1)
    }

    /// An event on its own (no series, or an override without one).
    fn single(&self, lo: NaiveDateTime, hi: NaiveDateTime) -> Option<FeedEvent> {
        if self.cancelled || !Self::in_window(self.start, self.duration, lo, hi) {
            return None;
        }
        Some(self.instance(self.recurrence_id.unwrap_or(self.start), self.start, self.duration))
    }

    /// The series' instances in the window with `overrides` applied (the
    /// ones used are taken out). Returns whether instances were cut.
    fn instances(&self, lo: NaiveDateTime, hi: NaiveDateTime, deadline: Instant, overrides: &mut Vec<Raw>) -> (Vec<FeedEvent>, bool) {
        if self.cancelled {
            overrides.clear();
            return (Vec::new(), false);
        }
        let Some(rule) = &self.rrule else {
            if self.rdates.is_empty() {
                // A single event; an override of it replaces it.
                if let Some(i) = overrides.iter().position(|o| o.recurrence_id.is_some_and(|r| r.key() == self.start.key())) {
                    let ov = overrides.remove(i);
                    return (ov.single(lo, hi).map(|mut e| {
                        e.key = self.instance(self.start, self.start, 0).key;
                        e
                    }).into_iter().collect(), false);
                }
                return (self.single(lo, hi).into_iter().collect(), false);
            }
            return self.expand(Vec::new(), lo, hi, overrides, false);
        };
        // The window on the event's own clock, wide enough for any zone and
        // for long events that began before it.
        let span = Duration::seconds(self.duration) + Duration::days(1);
        let rule = until_on_wall_clock(rule, self.start);
        let (starts, err) = match crate::db::calendar::occurrence_starts_max(
            &self.uid,
            &rule,
            self.start.wall(),
            self.start.form(),
            (lo - span, hi + Duration::days(1)),
            deadline,
            MAX_SERIES_INSTANCES,
        ) {
            Ok(s) => (s, false),
            // An unreadable rule: the first occurrence only.
            Err(_) => (vec![self.start.wall()], true),
        };
        let cut = !err && starts.len() >= MAX_SERIES_INSTANCES;
        let starts: Vec<When> = starts.into_iter().map(|t| self.start.with_wall(t)).collect();
        let (events, more_cut) = self.expand(starts, lo, hi, overrides, true);
        (events, cut || more_cut)
    }

    fn expand(&self, mut starts: Vec<When>, lo: NaiveDateTime, hi: NaiveDateTime, overrides: &mut Vec<Raw>, has_rule: bool) -> (Vec<FeedEvent>, bool) {
        if !has_rule {
            starts.push(self.start);
        }
        // A PERIOD's length is its occurrence's unless the rule has that occurrence too.
        let ruled: HashSet<String> = starts.iter().map(|w| w.key()).collect();
        let length = |w: When| if ruled.contains(&w.key()) { None } else { self.rdate_lengths.get(&w.key()).copied() };
        starts.extend(self.rdates.iter().copied());
        let ex_keys: HashSet<String> = self.exdates.iter().map(|w| w.key()).collect();
        let ex_days: HashSet<NaiveDate> = self.exdates.iter().filter(|w| matches!(w, When::Date(_))).map(|w| w.day()).collect();
        let timed = !matches!(self.start, When::Date(_));
        let mut seen = HashSet::new();
        let mut occurrences: Vec<When> = starts
            .into_iter()
            .filter(|w| !(ex_keys.contains(&w.key()) || timed && ex_days.contains(&w.day())))
            .filter(|w| seen.insert(w.key()))
            .collect();
        occurrences.sort_by_key(|w| w.approx_utc());

        let mut out = Vec::new();
        let mut cut = false;
        let mut taken = vec![false; overrides.len()];
        let by_key: HashMap<String, usize> =
            overrides.iter().enumerate().filter_map(|(i, o)| o.recurrence_id.map(|r| (r.key(), i))).collect();
        for occ in occurrences {
            // The override for this occurrence: same instant, or the same day
            // when one of the two is written as a date.
            let ov = by_key.get(&occ.key()).copied().filter(|i| !taken[*i]).or_else(|| {
                overrides.iter().enumerate().position(|(i, o)| {
                    !taken[i]
                        && o.recurrence_id.is_some_and(|r| (matches!(r, When::Date(_)) != matches!(occ, When::Date(_))) && r.day() == occ.day())
                })
            });
            let instance = match ov {
                Some(i) => {
                    taken[i] = true;
                    let o = &overrides[i];
                    if o.cancelled || !Self::in_window(o.start, o.duration, lo, hi) {
                        continue;
                    }
                    let mut e = o.instance(occ, o.start, o.duration);
                    let own = self.instance(occ, occ, 0);
                    e.key = own.key;
                    e.occurrence = own.occurrence;
                    e.rule = own.rule;
                    e
                }
                None => {
                    let duration = length(occ).unwrap_or(self.duration);
                    if !Self::in_window(occ, duration, lo, hi) {
                        continue;
                    }
                    self.instance(occ, occ, duration)
                }
            };
            if out.len() >= MAX_SERIES_INSTANCES {
                cut = true;
                break;
            }
            out.push(instance);
        }
        let mut i = 0;
        overrides.retain(|_| {
            let keep = !taken[i];
            i += 1;
            keep
        });
        (out, cut)
    }
}

/// A UTC `UNTIL` of a zoned series on the series' own wall clock (expansion
/// runs on wall-clock time).
fn until_on_wall_clock(rule: &str, start: When) -> String {
    let When::Zoned(_, tz) = start else { return rule.to_string() };
    rule.split(';')
        .map(|part| match part.split_once('=') {
            Some((k, v)) if k.eq_ignore_ascii_case("UNTIL") && v.len() == 16 && v.ends_with(['Z', 'z']) => {
                match NaiveDateTime::parse_from_str(&v[..15], "%Y%m%dT%H%M%S") {
                    Ok(t) => format!("{k}={}", t.and_utc().with_timezone(&tz).naive_local().format("%Y%m%dT%H%M%S")),
                    Err(_) => part.to_string(),
                }
            }
            _ => part.to_string(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// A hash of a feed body, to skip parsing an unchanged copy.
pub fn body_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-06T12:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn feed(body: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\nX-WR-CALNAME:Team schedule\r\n{body}END:VCALENDAR\r\n")
    }

    fn starts(p: &ParsedFeed, title: &str) -> Vec<String> {
        let mut s: Vec<String> = p.events.iter().filter(|e| e.summary == title).map(|e| e.start.clone()).collect();
        s.sort();
        s
    }

    #[test]
    fn refuses_what_is_not_a_calendar() {
        assert_eq!(parse_feed("<html><body>Sign in</body></html>", now(), None).unwrap_err(), FeedError(codes::NOT_CALENDAR));
        assert!(looks_like_calendar("\u{feff}\r\n begin:vcalendar\r\n"));
    }

    #[test]
    fn one_bad_event_costs_one_event() {
        let text = feed(
            "BEGIN:VEVENT\r\nUID:good-1@example.com\r\nDTSTART:20261210T090000Z\r\nDTEND:20261210T100000Z\r\nSUMMARY:Good\\, really\\nyes\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:bad@example.com\r\nDTSTART;TZID=\"unterminated:20261211T090000\r\nSUMMARY:Bad\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:nostart@example.com\r\nSUMMARY:No start\r\nEND:VEVENT\r\n\
             BEGIN:VTODO\r\nUID:todo@example.com\r\nSUMMARY:A task\r\nEND:VTODO\r\n\
             BEGIN:VEVENT\r\nUID:good-2@example.com\r\nDTSTART;VALUE=DATE:20261224\r\nSUMMARY:Christmas Eve\r\nEND:VEVENT\r\n",
        );
        let p = parse_feed(&text, now(), None).unwrap();
        assert_eq!(p.name.as_deref(), Some("Team schedule"));
        assert_eq!(p.skipped, 2);
        let good = p.events.iter().find(|e| e.uid.as_deref() == Some("good-1@example.com")).unwrap();
        assert_eq!(good.summary, "Good, really\nyes");
        assert_eq!((good.start.as_str(), good.end.as_str()), ("2026-12-10T09:00:00Z", "2026-12-10T10:00:00Z"));
        let eve = p.events.iter().find(|e| e.summary == "Christmas Eve").unwrap();
        assert_eq!((eve.start.as_str(), eve.end.as_str(), eve.all_day), ("2026-12-24", "2026-12-25", true));
    }

    #[test]
    fn zoned_series_keep_their_wall_clock_across_daylight_saving() {
        let text = feed(
            "BEGIN:VEVENT\r\nUID:weekly@example.com\r\nDTSTART;TZID=Europe/Stockholm:20260305T090000\r\nDTEND;TZID=Europe/Stockholm:20260305T093000\r\n\
             RRULE:FREQ=WEEKLY;UNTIL=20260409T070000Z\r\nEXDATE;TZID=Europe/Stockholm:20260319T090000\r\nSUMMARY:Standup\r\nEND:VEVENT\r\n",
        );
        let p = parse_feed(&text, now(), None).unwrap();
        // 09:00 Stockholm: 08:00Z in winter, 07:00Z from 29 March; 19 March excluded;
        // UNTIL (07:00Z = 09:00 local on 9 April) includes 9 April.
        assert_eq!(
            starts(&p, "Standup"),
            ["2026-03-05T08:00:00Z", "2026-03-12T08:00:00Z", "2026-03-26T08:00:00Z", "2026-04-02T07:00:00Z", "2026-04-09T07:00:00Z"]
        );
        let first = p.events.iter().find(|e| e.start == "2026-03-05T08:00:00Z").unwrap();
        assert_eq!(first.end, "2026-03-05T08:30:00Z");
    }

    #[test]
    fn rdate_periods_keep_their_own_length() {
        let text = feed(
            "BEGIN:VEVENT\r\nUID:p@example.com\r\nDTSTART:20261210T090000Z\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY;COUNT=2\r\n\
             RDATE;VALUE=PERIOD:20261215T130000Z/20261215T153000Z,20261216T080000Z/PT30M\r\nRDATE;VALUE=PERIOD:20261211T090000Z/PT5H\r\n\
             RDATE:20261217T100000Z\r\nSUMMARY:Periods\r\nEND:VEVENT\r\n",
        );
        let p = parse_feed(&text, now(), None).unwrap();
        let mut spans: Vec<(&str, &str)> = p.events.iter().map(|e| (e.start.as_str(), e.end.as_str())).collect();
        spans.sort();
        assert_eq!(
            spans,
            [
                ("2026-12-10T09:00:00Z", "2026-12-10T10:00:00Z"),
                // The rule has this one too: the series' length.
                ("2026-12-11T09:00:00Z", "2026-12-11T10:00:00Z"),
                ("2026-12-15T13:00:00Z", "2026-12-15T15:30:00Z"),
                ("2026-12-16T08:00:00Z", "2026-12-16T08:30:00Z"),
                ("2026-12-17T10:00:00Z", "2026-12-17T11:00:00Z"),
            ]
        );
    }

    #[test]
    fn overrides_replace_or_cancel_their_occurrence_in_any_form() {
        let text = feed(
            "BEGIN:VEVENT\r\nUID:series@example.com\r\nDTSTART;TZID=Europe/Stockholm:20261201T100000\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY:Daily\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:series@example.com\r\nRECURRENCE-ID:20261202T090000Z\r\nDTSTART;TZID=Europe/Stockholm:20261202T140000\r\nDTEND;TZID=Europe/Stockholm:20261202T150000\r\nSUMMARY:Daily (moved)\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:series@example.com\r\nRECURRENCE-ID;VALUE=DATE:20261203\r\nDTSTART;TZID=Europe/Stockholm:20261203T100000\r\nSTATUS:CANCELLED\r\nSUMMARY:Daily\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:only-one@example.com\r\nRECURRENCE-ID:20261208T090000Z\r\nDTSTART:20261208T090000Z\r\nDTEND:20261208T100000Z\r\nSUMMARY:Invited once\r\nEND:VEVENT\r\n",
        );
        let p = parse_feed(&text, now(), None).unwrap();
        assert_eq!(starts(&p, "Daily"), ["2026-12-01T09:00:00Z", "2026-12-04T09:00:00Z", "2026-12-05T09:00:00Z"]);
        assert_eq!(starts(&p, "Daily (moved)"), ["2026-12-02T13:00:00Z"]);
        assert_eq!(starts(&p, "Invited once"), ["2026-12-08T09:00:00Z"]);
        // Keys are unique and stable across fetches.
        let keys: HashSet<&str> = p.events.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys.len(), p.events.len());
        let again = parse_feed(&text, now(), None).unwrap();
        assert_eq!(p.events.iter().map(|e| &e.key).collect::<Vec<_>>(), again.events.iter().map(|e| &e.key).collect::<Vec<_>>());
    }

    #[test]
    fn floating_times_stay_floating_unless_the_feed_names_a_zone() {
        let ev = "BEGIN:VEVENT\r\nUID:f@example.com\r\nDTSTART:20261210T090000\r\nDTEND:20261210T100000\r\nSUMMARY:Local\r\nEND:VEVENT\r\n";
        let p = parse_feed(&feed(ev), now(), None).unwrap();
        assert_eq!((p.events[0].start.as_str(), p.events[0].end.as_str()), ("2026-12-10T09:00:00", "2026-12-10T10:00:00"));
        let named = feed(&format!("X-WR-TIMEZONE:Europe/Stockholm\r\n{ev}"));
        let p = parse_feed(&named, now(), None).unwrap();
        assert_eq!(p.events[0].start, "2026-12-10T08:00:00Z");
    }

    #[test]
    fn unknown_zones_fall_back_to_the_vtimezone_or_utc() {
        let text = feed(
            "BEGIN:VTIMEZONE\r\nTZID:Customized Time Zone\r\nBEGIN:STANDARD\r\nDTSTART:16010101T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\nEND:STANDARD\r\n\
             BEGIN:DAYLIGHT\r\nDTSTART:16010101T020000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\n\
             BEGIN:VEVENT\r\nUID:a@example.com\r\nDTSTART;TZID=Customized Time Zone:20260710T090000\r\nSUMMARY:Summer\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:b@example.com\r\nDTSTART;TZID=Mars/Olympus:20260710T090000\r\nSUMMARY:Elsewhere\r\nEND:VEVENT\r\n",
        );
        let p = parse_feed(&text, now(), Some(chrono_tz::Europe::Stockholm)).unwrap();
        assert_eq!(starts(&p, "Summer"), ["2026-07-10T07:00:00Z"]);
        assert_eq!(starts(&p, "Elsewhere"), ["2026-07-10T09:00:00Z"]);
        assert_eq!(p.unknown_zones, ["Mars/Olympus"]);
    }

    #[test]
    fn expansion_is_bounded_and_windowed() {
        // Every second from 1970: bounded by work, not by what it yields.
        let text = feed(
            "BEGIN:VEVENT\r\nUID:spin@example.com\r\nDTSTART:19700101T000000Z\r\nRRULE:FREQ=SECONDLY\r\nSUMMARY:Spin\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:daily@example.com\r\nDTSTART:20200101T120000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Daily\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:old@example.com\r\nDTSTART:20101010T100000Z\r\nSUMMARY:Long ago\r\nEND:VEVENT\r\n",
        );
        let started = Instant::now();
        let p = parse_feed(&text, now(), None).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(starts(&p, "Long ago").is_empty(), "outside the window");
        let daily = starts(&p, "Daily");
        assert!(daily.len() >= 1000 && daily.len() <= MAX_SERIES_INSTANCES, "{}", daily.len());
        assert!(daily[0].as_str() >= "2025-12-05", "{}", daily[0]);
    }

    #[test]
    fn too_many_events_refuse_the_feed() {
        let mut body = String::new();
        for i in 0..=MAX_COMPONENTS {
            body.push_str(&format!("BEGIN:VEVENT\r\nUID:{i}@example.com\r\nDTSTART:20261210T090000Z\r\nSUMMARY:E\r\nEND:VEVENT\r\n"));
        }
        assert_eq!(parse_feed(&feed(&body), now(), None).unwrap_err(), FeedError(codes::TOO_MANY_EVENTS));
    }

    #[test]
    fn links_and_missing_uids() {
        let text = feed(
            "BEGIN:VEVENT\r\nDTSTART:20261210T090000Z\r\nSUMMARY:No uid\r\nURL:javascript:alert(1)\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:u@example.com\r\nDTSTART:20261211T090000Z\r\nSUMMARY:Linked\r\nURL:https://example.com/match\r\nORGANIZER;CN=Coach:mailto:coach@example.com\r\nEND:VEVENT\r\n",
        );
        let p = parse_feed(&text, now(), None).unwrap();
        let no_uid = p.events.iter().find(|e| e.summary == "No uid").unwrap();
        assert_eq!((no_uid.uid.as_ref(), no_uid.url.as_ref()), (None, None));
        let linked = p.events.iter().find(|e| e.summary == "Linked").unwrap();
        assert_eq!(linked.url.as_deref(), Some("https://example.com/match"));
        assert_eq!(linked.organizer, "coach@example.com");
    }
}
