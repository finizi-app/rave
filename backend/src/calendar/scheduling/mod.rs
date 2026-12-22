//! The scheduling engine (calendar suite P3, iTIP RFC 5546 by mail: iMIP
//! RFC 6047): Rave mails the invitations, updates and cancellations of
//! meetings in calendars whose server does not (Rave's own calendars,
//! CalDAV servers without `calendar-auto-schedule` such as Radicale and
//! Baïkal), and applies the answers, updates and cancellations that come
//! back by mail to events already in a calendar.
//!
//! - **Pure part** (this module): an event's iCalendar object as iTIP sees it
//!   ([`Object`]: UID, SEQUENCE, ORGANIZER, the guests and their PARTSTAT) and
//!   [`plan`], which compares the object before and after a change and says
//!   which messages go to whom: REQUEST to every guest for a new event or a
//!   changed one, to added guests only when nothing else changed; CANCEL to
//!   removed guests, to all for a deleted or cancelled event, and with a
//!   RECURRENCE-ID per removed occurrence; a REPLY to the organizer when the
//!   user changed their own answer in someone else's meeting (a CalDAV
//!   client's PUT, P2). DTSTAMP is now on every message; SEQUENCE is the
//!   object's (the caller raises it, [`significant_change`]).
//! - [`own`]: Rave's own events as iCalendar objects (rendered from the
//!   columns), their SEQUENCE and the guests' answers (V156).
//! - [`deliver`]: who sends ([`deliver::organizer_for`], the one check the
//!   sharing code calls too), the limits, and the outbox: every message is an
//!   outbox entry from the organizer's identity with a `text/calendar` part.
//! - [`incoming`]: REPLY, REQUEST (update) and CANCEL arriving by mail,
//!   applied only to events already in a calendar and only from the right
//!   sender; never creating an event.
//!
//! Entry points for other parts: [`schedule_own`] (the web, agents, later
//! CalDAV PUTs to Rave's own calendars, P2), [`schedule_object`] (an
//! iCalendar object written to a CalDAV server that does not schedule), and
//! [`incoming::apply`] (the mail sync).

pub mod deliver;
pub mod held;
pub mod incoming;
pub mod own;
pub mod shared;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use chrono::{DateTime, Utc};

use super::ical_edit::{self as ie, Component, Ical, Line};

/// Most guests of one event Rave sends invitations for.
pub const MAX_GUESTS: usize = 100;
/// Largest calendar part of an incoming mail that is read.
pub const MAX_INCOMING_BYTES: usize = 256 * 1024;
/// Parameters that are the server's business, never sent (RFC 6638 §7).
const SERVER_PARAMS: [&str; 3] = ["SCHEDULE-AGENT", "SCHEDULE-STATUS", "SCHEDULE-FORCE-SEND"];

/// The server's settings for scheduling (`ITIP_MAX_PER_HOUR`,
/// `ITIP_MAX_PER_DAY`, `TRUSTED_AUTHSERV_IDS`), set once at start.
#[derive(Debug, Clone)]
pub struct Settings {
    pub per_hour: i64,
    pub per_day: i64,
    /// Authentication-Results servers the administrator trusts (for DMARC).
    pub trusted_authserv_ids: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { per_hour: 200, per_day: 1000, trusted_authserv_ids: Vec::new() }
    }
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();

/// Set at start (`main`); unset (tests) is the defaults.
pub fn configure(s: Settings) {
    let _ = SETTINGS.set(s);
}

pub fn settings() -> Settings {
    SETTINGS.get().cloned().unwrap_or_default()
}

/// Whether a mail's calendar part is a message from an organizer (REQUEST,
/// CANCEL, ADD): those Rave sends for the user's meetings get no copy in Sent.
pub fn is_organizer_message(ics: Option<&str>) -> bool {
    let Some(ics) = ics else { return false };
    method_of(ics).is_some_and(|m| matches!(m.as_str(), "REQUEST" | "CANCEL" | "ADD"))
}

/// The METHOD of an iCalendar text, upper-cased.
pub fn method_of(ics: &str) -> Option<String> {
    ics.lines().find_map(|l| {
        let l = l.trim_end_matches('\r');
        l.get(..7).filter(|h| h.eq_ignore_ascii_case("METHOD:")).map(|_| l[7..].trim().to_ascii_uppercase())
    })
}

/// A mail address from a CAL-ADDRESS value (`mailto:A@B` → `a@b`).
pub fn address_of(value: &str) -> String {
    let v = value.trim();
    let v = if v.len() >= 7 && v[..7].eq_ignore_ascii_case("mailto:") { &v[7..] } else { v };
    v.trim().to_lowercase()
}

/// A plain mail address as compose accepts one (no display name, no
/// spaces or brackets).
pub fn plain_address(a: &str) -> bool {
    a.len() <= 254
        && a.split_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.'))
        && a.chars().all(|c| !c.is_whitespace() && !c.is_control() && !"<>,;:\"()[]\\".contains(c))
}

/// One guest of a meeting.
#[derive(Debug, Clone, PartialEq)]
pub struct Guest {
    /// Lower case.
    pub email: String,
    pub name: Option<String>,
    /// NEEDS-ACTION, ACCEPTED, TENTATIVE, DECLINED, DELEGATED.
    pub partstat: String,
    /// The client asked to send to this one itself (SCHEDULE-AGENT=CLIENT
    /// or NONE, RFC 6638 §7.1): Rave sends nothing to them.
    pub not_by_server: bool,
}

/// The iTIP methods Rave sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Request,
    Cancel,
    Reply,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Request => "REQUEST",
            Method::Cancel => "CANCEL",
            Method::Reply => "REPLY",
        }
    }
}

/// An event's iCalendar object (one UID: the master and its changed
/// occurrences, with the VTIMEZONEs they use).
#[derive(Debug, Clone)]
pub struct Object {
    ical: Ical,
    pub uid: String,
}

impl Object {
    /// Read an object; `uid`: the event's (else the first VEVENT's).
    pub fn parse(text: &str, uid: Option<&str>) -> Option<Object> {
        let ical = Ical::parse(text)?;
        let uid = match uid {
            Some(u) => u.to_string(),
            None => ical.components().find(|c| c.kind() == "VEVENT")?.uid()?.to_string(),
        };
        ical.events_of(&uid).next()?;
        Some(Object { ical, uid })
    }

    fn events(&self) -> impl Iterator<Item = &Component> {
        self.ical.events_of(&self.uid)
    }

    /// The master (no RECURRENCE-ID), else the first occurrence.
    fn master(&self) -> Option<&Component> {
        self.events().find(|c| c.get("RECURRENCE-ID").is_none()).or_else(|| self.events().next())
    }

    /// The highest SEQUENCE among the components.
    pub fn sequence(&self) -> i64 {
        self.events().filter_map(|c| c.value("SEQUENCE")).filter_map(|v| v.trim().parse::<i64>().ok()).max().unwrap_or(0).max(0)
    }

    /// DTSTAMP of the master (else the first instance), trimmed.
    pub fn dtstamp(&self) -> Option<String> {
        self.master().or_else(|| self.events().next())?.value("DTSTAMP").map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    }

    pub fn organizer(&self) -> Option<String> {
        self.master()?.get("ORGANIZER").map(|l| address_of(l.value())).filter(|a| a.contains('@'))
    }

    pub fn summary(&self) -> String {
        self.master().and_then(|c| c.value("SUMMARY")).map(unescape).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "(No title)".into())
    }

    /// STATUS:CANCELLED on the master.
    pub fn cancelled(&self) -> bool {
        self.master().and_then(|c| c.value("STATUS")).is_some_and(|s| s.trim().eq_ignore_ascii_case("CANCELLED"))
    }

    /// The guests (attendees of every component, the organizer left out),
    /// each once, in order of appearance.
    pub fn guests(&self) -> Vec<Guest> {
        let organizer = self.organizer();
        let mut out: Vec<Guest> = Vec::new();
        for c in self.events() {
            for l in c.get_all("ATTENDEE") {
                let email = address_of(l.value());
                if !email.contains('@') || organizer.as_deref() == Some(email.as_str()) || out.iter().any(|g| g.email == email) {
                    continue;
                }
                let agent = l.param("SCHEDULE-AGENT").unwrap_or_default();
                out.push(Guest {
                    email,
                    name: l.param("CN").filter(|n| !n.trim().is_empty()),
                    partstat: l.param("PARTSTAT").map(|p| p.to_ascii_uppercase()).unwrap_or_else(|| "NEEDS-ACTION".into()),
                    not_by_server: !agent.is_empty() && !agent.eq_ignore_ascii_case("SERVER"),
                });
            }
        }
        out
    }

    /// Per component (keyed by RECURRENCE-ID), the lines that make it what it
    /// is: everything but the stamps, the guests' lines and alarms.
    fn shape(&self, significant_only: bool) -> BTreeMap<String, Vec<String>> {
        const IGNORED: [&str; 7] = ["DTSTAMP", "LAST-MODIFIED", "SEQUENCE", "CREATED", "ATTENDEE", "UID", "ORGANIZER"];
        const SIGNIFICANT: [&str; 7] = ["DTSTART", "DTEND", "DURATION", "RRULE", "RDATE", "EXDATE", "LOCATION"];
        let mut out = BTreeMap::new();
        for c in self.events() {
            let key = c.get("RECURRENCE-ID").map(|l| l.value().trim().to_string()).unwrap_or_default();
            let mut lines: Vec<String> = c
                .texts()
                .iter()
                .skip(1)
                .take_while(|t| !t.to_ascii_uppercase().starts_with("BEGIN:"))
                .map(|t| Line::new(t, "\r\n"))
                .filter(|l| l.name() != "END")
                .filter(|l| !IGNORED.contains(&l.name().as_str()) && !l.name().starts_with("X-"))
                .filter(|l| !significant_only || SIGNIFICANT.contains(&l.name().as_str()))
                .map(|l| l.text().to_string())
                .collect();
            lines.sort();
            out.insert(key, lines);
        }
        out
    }
}

/// Undo iCalendar TEXT escaping.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether the guests must answer again (RFC 5546 §2.1.4): the time,
/// repetition or place changed, or an occurrence came back. Occurrences
/// only removed (EXDATEs added, their changed occurrences gone) are not:
/// they are cancelled alone and the answers to the rest still hold. The
/// caller then raises SEQUENCE; the guests are asked again once the update
/// goes out.
pub fn significant_change(before: &Object, after: &Object) -> bool {
    let (old, new) = (exdate_set(before), exdate_set(after));
    if !old.is_subset(&new) {
        return true;
    }
    let gone: BTreeSet<&str> = new.difference(&old).map(|(_, v)| v.as_str()).collect();
    let rest = |o: &Object| -> BTreeMap<String, Vec<String>> {
        o.shape(true)
            .into_iter()
            .filter(|(k, _)| !gone.contains(k.as_str()))
            .map(|(k, v)| (k, v.into_iter().filter(|l| !l.to_ascii_uppercase().starts_with("EXDATE")).collect()))
            .collect()
    };
    rest(before) != rest(after)
}

/// The master's EXDATE values, each with the parameters of its line.
fn exdate_set(o: &Object) -> BTreeSet<(String, String)> {
    o.master()
        .map(|m| {
            m.get_all("EXDATE")
                .into_iter()
                .flat_map(|l| {
                    let params = l.text()[..l.text().len() - l.value().len() - 1].trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '-').to_string();
                    l.value().split(',').map(move |v| (params.clone(), v.trim().to_string())).collect::<Vec<_>>()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether anything the guests see changed (title, notes, link... too).
pub fn any_change(before: &Object, after: &Object) -> bool {
    before.shape(false) != after.shape(false) || before.organizer() != after.organizer()
}

/// The occurrences removed by a change that did nothing else (EXDATE values
/// added, their changed occurrences gone): each as its RECURRENCE-ID line.
/// `None` when the change was more than that.
fn removed_occurrences(before: &Object, after: &Object) -> Option<Vec<String>> {
    let (old, new) = (exdate_set(before), exdate_set(after));
    if !old.is_subset(&new) || old == new {
        return None;
    }
    let added: Vec<&(String, String)> = new.difference(&old).collect();
    let gone: BTreeSet<&str> = added.iter().map(|(_, v)| v.as_str()).collect();
    // Everything else as it was: masters without EXDATE, the same other overrides.
    let rest = |o: &Object| -> BTreeMap<String, Vec<String>> {
        o.shape(false)
            .into_iter()
            .filter(|(k, _)| !gone.contains(k.as_str()))
            .map(|(k, v)| (k, v.into_iter().filter(|l| !l.to_ascii_uppercase().starts_with("EXDATE")).collect()))
            .collect()
    };
    if rest(before) != rest(after) || before.guests().iter().map(|g| &g.email).ne(after.guests().iter().map(|g| &g.email)) {
        return None;
    }
    Some(added.into_iter().map(|(params, v)| format!("RECURRENCE-ID{params}:{v}")).collect())
}

/// One iTIP message to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub method: Method,
    /// Recipients (lower case).
    pub to: Vec<String>,
    /// The `text/calendar` part.
    pub ics: String,
    pub uid: String,
    /// '' for the whole event.
    pub recurrence_id: String,
    pub sequence: i64,
    pub summary: String,
    /// What the guests' mail says (subject, text).
    pub subject: String,
    pub text: String,
}

/// What the user is in a meeting, given its organizer.
#[derive(Debug, Clone, PartialEq)]
pub enum Role {
    /// The user organizes it (or nobody does yet): Rave sends for them.
    Organizer,
    /// Someone else's meeting the user is a guest of (this address).
    Attendee(String),
    /// Someone else's meeting without the user among the guests.
    Other,
}

/// Who the user is in a meeting organized by `organizer` with these guests:
/// the check every writer (the web, agents, a member of a shared calendar,
/// a CalDAV client) passes before scheduling. `me`: the user's addresses
/// (identities, login, connected accounts), any case.
pub fn role_of(organizer: Option<&str>, guests: &[Guest], me: &[String]) -> Role {
    let mine = |a: &str| me.iter().any(|m| m.trim().eq_ignore_ascii_case(a.trim()));
    match organizer.map(str::trim).filter(|o| !o.is_empty()) {
        None => Role::Organizer,
        Some(o) if mine(o) => Role::Organizer,
        Some(_) => guests.iter().find(|g| mine(&g.email)).map_or(Role::Other, |g| Role::Attendee(g.email.clone())),
    }
}

/// The messages a change from `before` to `after` sends (`None`: the event
/// is new, or deleted). `me`: the user's addresses; `now`: the DTSTAMP.
pub fn plan(before: Option<&Object>, after: Option<&Object>, me: &[String], now: DateTime<Utc>) -> Vec<Message> {
    let Some(base) = after.or(before) else { return Vec::new() };
    let mine = |a: &str| me.iter().any(|m| m.trim().eq_ignore_ascii_case(a));
    let guests_of = |o: Option<&Object>| -> Vec<Guest> { o.map(Object::guests).unwrap_or_default().into_iter().filter(|g| !mine(&g.email)).collect() };
    match role_of(base.organizer().as_deref(), &base.guests(), me) {
        Role::Organizer => {}
        Role::Attendee(email) => return reply_plan(before, after, &email, now).into_iter().collect(),
        Role::Other => return Vec::new(),
    }
    let sendable = |gs: &[Guest]| -> Vec<String> { gs.iter().filter(|g| !g.not_by_server).map(|g| g.email.clone()).collect() };
    let (old, new) = (guests_of(before), guests_of(after));
    let mut out = Vec::new();
    match (before, after) {
        (None, None) => {}
        (None, Some(a)) => {
            if !a.cancelled() {
                out.extend(message(a, Method::Request, sendable(&new), None, now));
            }
        }
        // Deleted: the cancellation is a change of it (SEQUENCE raised).
        (Some(b), None) => out.extend(message(b, Method::Cancel, sendable(&old), None, now).map(|mut m| {
            m.sequence = b.sequence() + 1;
            m.ics = with_sequence(&m.ics, m.sequence);
            m
        })),
        (Some(b), Some(a)) => {
            if a.cancelled() {
                if !b.cancelled() {
                    let all: Vec<Guest> = old.iter().chain(new.iter()).cloned().collect();
                    let mut to = sendable(&all);
                    to.dedup();
                    out.extend(message(a, Method::Cancel, unique(to), None, now));
                }
                return out;
            }
            let removed: Vec<Guest> = old.iter().filter(|g| !new.iter().any(|n| n.email == g.email)).cloned().collect();
            let added: Vec<Guest> = new.iter().filter(|g| !old.iter().any(|o| o.email == g.email)).cloned().collect();
            if !removed.is_empty() {
                // The removed guests' copy: their line only, as cancelled.
                let to = sendable(&removed);
                out.extend(message(b, Method::Cancel, to.clone(), Some(&to), now).map(|mut m| {
                    m.sequence = a.sequence();
                    m.ics = with_sequence(&m.ics, a.sequence());
                    m
                }));
            }
            if let Some(rids) = removed_occurrences(b, a).filter(|_| added.is_empty()) {
                let to = sendable(&new);
                for rid in rids {
                    out.extend(occurrence_cancel(a, &rid, to.clone(), now));
                }
            } else if any_change(b, a) {
                out.extend(message(a, Method::Request, sendable(&new), None, now));
            } else if !added.is_empty() {
                out.extend(message(a, Method::Request, sendable(&added), None, now));
            }
        }
    }
    out
}

/// The whole event as a REQUEST to every guest it has (`after`, the object
/// as it is now): not sent itself, it is what invitations still held for
/// the event are brought up to ([`held::hold`]).
pub fn current_request(after: &Object, me: &[String], now: DateTime<Utc>) -> Option<Message> {
    if after.cancelled() || role_of(after.organizer().as_deref(), &after.guests(), me) != Role::Organizer {
        return None;
    }
    let mine = |a: &str| me.iter().any(|m| m.trim().eq_ignore_ascii_case(a));
    let to: Vec<String> = after.guests().into_iter().filter(|g| !g.not_by_server && !mine(&g.email)).map(|g| g.email).collect();
    message(after, Method::Request, to, None, now)
}

fn unique(mut v: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    v.retain(|a| seen.insert(a.clone()));
    v
}

/// The user's own answer changed in someone else's meeting: a REPLY to its
/// organizer (`invite::build_reply`, as the invitation card sends).
fn reply_plan(before: Option<&Object>, after: Option<&Object>, me: &str, now: DateTime<Utc>) -> Option<Message> {
    let after = after?;
    let mine = |o: &Object| o.guests().into_iter().find(|g| g.email == me).map(|g| g.partstat);
    let answer = mine(after)?;
    if before.and_then(mine).as_deref() == Some(answer.as_str()) {
        return None;
    }
    let ps = super::invite::PartStat::parse(&answer)?;
    let organizer = after.organizer()?;
    let text = after.ical.text();
    let ics = super::invite::build_reply(&text, me, None, ps, &ie::stamp(now)).ok()?;
    let summary = after.summary();
    Some(Message {
        method: Method::Reply,
        to: vec![organizer],
        ics,
        uid: after.uid.clone(),
        recurrence_id: String::new(),
        sequence: after.sequence(),
        subject: format!("{}: {summary}", ps.subject_prefix()),
        text: format!("{me} has {} the invitation: {summary}\r\n", ps.verb()),
        summary,
    })
}

/// The object as a message: METHOD set, its UID's VEVENTs and the zones
/// only, no alarms, DTSTAMP now, the server's parameters gone. `only`: keep
/// just these guests' lines (a CANCEL to removed guests).
fn itip_text(o: &Object, method: Method, only: Option<&[String]>, now: DateTime<Utc>) -> String {
    let mut ical = o.ical.clone();
    ical.set_property("METHOD", &format!("METHOD:{}", method.as_str()));
    let uid = o.uid.clone();
    ical.retain_components(|c| c.kind() == "VTIMEZONE" || (c.kind() == "VEVENT" && c.uid() == Some(uid.as_str())));
    let stamp = ie::stamp(now);
    for c in ical.events_of_mut(&uid) {
        c.remove_subs("VALARM");
        c.set("DTSTAMP", &format!("DTSTAMP:{stamp}"));
        c.retain("ATTENDEE", |l| only.is_none_or(|keep| keep.contains(&address_of(l.value()))));
        for l in c.get_all("ATTENDEE").into_iter().cloned().collect::<Vec<_>>() {
            let clean = l.without_params(&SERVER_PARAMS);
            if clean != l.text() {
                c.replace_line(&l, &clean);
            }
        }
        if let Some(l) = c.get("ORGANIZER").cloned() {
            let clean = l.without_params(&SERVER_PARAMS);
            if clean != l.text() {
                c.replace_line(&l, &clean);
            }
        }
        if method == Method::Cancel {
            c.set("STATUS", "STATUS:CANCELLED");
        }
        // Private notes of the organizer's own client stay home.
        c.retain("X-MOZ-LASTACK", |_| false);
    }
    ical.text()
}

fn with_sequence(ics: &str, seq: i64) -> String {
    let Some(mut ical) = Ical::parse(ics) else { return ics.to_string() };
    for c in ical.components_mut().filter(|c| c.kind() == "VEVENT") {
        c.set("SEQUENCE", &format!("SEQUENCE:{seq}"));
    }
    ical.text()
}

fn message(o: &Object, method: Method, to: Vec<String>, only: Option<&[String]>, now: DateTime<Utc>) -> Option<Message> {
    if to.is_empty() {
        return None;
    }
    let summary = o.summary();
    let (subject, text) = mail_text(o, method, &summary);
    Some(Message {
        method,
        to,
        ics: itip_text(o, method, only, now),
        uid: o.uid.clone(),
        recurrence_id: String::new(),
        sequence: o.sequence(),
        summary,
        subject,
        text,
    })
}

/// A CANCEL for one occurrence (RECURRENCE-ID), from the master's lines.
fn occurrence_cancel(o: &Object, rid_line: &str, to: Vec<String>, now: DateTime<Utc>) -> Option<Message> {
    if to.is_empty() {
        return None;
    }
    let master = o.master()?;
    let mut ical = o.ical.shell();
    ical.set_property("METHOD", "METHOD:CANCEL");
    for z in o.ical.components().filter(|c| c.kind() == "VTIMEZONE") {
        ical.add_component(z.clone());
    }
    let rid = Line::new(rid_line, "\r\n");
    let start = rid.without_params(&[]).replacen("RECURRENCE-ID", "DTSTART", 1);
    let mut lines = vec![
        "BEGIN:VEVENT".to_string(),
        format!("UID:{}", o.uid),
        rid_line.to_string(),
        start,
        format!("DTSTAMP:{}", ie::stamp(now)),
        format!("SEQUENCE:{}", o.sequence()),
        "STATUS:CANCELLED".to_string(),
    ];
    for name in ["SUMMARY", "ORGANIZER"] {
        if let Some(l) = master.get(name) {
            lines.push(l.without_params(&SERVER_PARAMS));
        }
    }
    for l in master.get_all("ATTENDEE") {
        lines.push(l.without_params(&SERVER_PARAMS));
    }
    lines.push("END:VEVENT".to_string());
    ical.add_component(Component::from_lines(&lines, "\r\n"));
    let summary = o.summary();
    Some(Message {
        method: Method::Cancel,
        to,
        ics: ical.text(),
        uid: o.uid.clone(),
        recurrence_id: rid.value().trim().to_string(),
        sequence: o.sequence(),
        subject: format!("Cancelled: {summary} ({})", when_of(rid.value())),
        text: format!("One occurrence of this meeting is cancelled: {summary}, {}.\r\n", when_of(rid.value())),
        summary,
    })
}

/// An iCalendar date or date-time value as people read it (`2026-12-08 18:00`).
fn when_of(v: &str) -> String {
    let v = v.trim();
    // Sliced by byte below: anything but ASCII is shown as it is.
    if !v.is_ascii() {
        return v.to_string();
    }
    let date = |d: &str| format!("{}-{}-{}", &d[0..4], &d[4..6], &d[6..8]);
    match v.len() {
        8 if v.bytes().all(|b| b.is_ascii_digit()) => date(v),
        15 | 16 if v.as_bytes()[8] == b'T' => format!("{} {}:{}{}", date(v), &v[9..11], &v[11..13], if v.ends_with('Z') { " UTC" } else { "" }),
        _ => v.to_string(),
    }
}

/// Subject and text of the mail carrying a message (in English: the guests'
/// programs show the event from the calendar part in their own language).
fn mail_text(o: &Object, method: Method, summary: &str) -> (String, String) {
    let m = o.master();
    let start = m.and_then(|c| c.get("DTSTART"));
    let when = start.map(|l| {
        let zone = l.param("TZID").map(|z| format!(" ({z})")).unwrap_or_default();
        format!("{}{zone}", when_of(l.value()))
    });
    let place = m.and_then(|c| c.value("LOCATION")).map(unescape).filter(|p| !p.trim().is_empty());
    let notes = m.and_then(|c| c.value("DESCRIPTION")).map(unescape).filter(|p| !p.trim().is_empty());
    let organizer = o.organizer().unwrap_or_default();
    let mut text = String::new();
    match method {
        Method::Cancel => text.push_str(&format!("This meeting is cancelled: {summary}\r\n")),
        _ => text.push_str(&format!("{summary}\r\n")),
    }
    if let Some(w) = &when {
        text.push_str(&format!("When: {w}\r\n"));
    }
    if let Some(p) = &place {
        text.push_str(&format!("Where: {p}\r\n"));
    }
    if !organizer.is_empty() {
        text.push_str(&format!("Organizer: {organizer}\r\n"));
    }
    if let Some(n) = &notes {
        text.push_str(&format!("\r\n{}\r\n", n.replace('\n', "\r\n")));
    }
    let subject = match (method, &when) {
        (Method::Cancel, _) => format!("Cancelled: {summary}"),
        (_, Some(w)) if o.sequence() > 0 => format!("Updated invitation: {summary} @ {w}"),
        (_, Some(w)) => format!("Invitation: {summary} @ {w}"),
        (_, None) => format!("Invitation: {summary}"),
    };
    (subject, text)
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

pub use deliver::organizer_for;
pub use own::schedule_own;

/// For an event written to a CalDAV server that does not schedule (Radicale,
/// Baïkal), or (P2) an object a CalDAV client put into one of Rave's own
/// calendars: the messages for the change from `before` to `after` (the
/// object as it was and as it is now; SEQUENCE as the writer set it), sent as
/// the organizer the object names, which must be one of the user's
/// identities or the login. Nothing for someone else's meeting.
/// `mode`: [`deliver::Mode::Hold`] for a phone's change without a mail login.
pub async fn schedule_object(
    services: &crate::routes::AppServices,
    session: &crate::auth::session::SessionState,
    before: Option<&str>,
    after: Option<&str>,
    target: &str,
    me: &[String],
    mode: &deliver::Mode,
) -> Option<deliver::Outcome> {
    let b = before.and_then(|t| Object::parse(t, None));
    let uid = b.as_ref().map(|o| o.uid.clone());
    let a = after.and_then(|t| Object::parse(t, uid.as_deref()));
    let base = a.as_ref().or(b.as_ref())?;
    // Someone else's meeting: the user's own answers go through `respond`.
    if role_of(base.organizer().as_deref(), &base.guests(), me) != Role::Organizer {
        return None;
    }
    let now = Utc::now();
    let messages = plan(b.as_ref(), a.as_ref(), me, now);
    // The guests it has or had: a cancellation to more than the limit is refused too.
    let count = |o: &Option<Object>| o.as_ref().map(|o| o.guests().len()).unwrap_or(0);
    let guests = count(&b).max(count(&a));
    if messages.is_empty() && guests <= MAX_GUESTS {
        return None;
    }
    let current = a.as_ref().and_then(|o| current_request(o, me, now));
    let from = deliver::SendAs::Address(base.organizer().unwrap_or_else(|| session.email.clone()));
    Some(deliver::send(services, session, from, (messages, current), guests, target, mode).await)
}
