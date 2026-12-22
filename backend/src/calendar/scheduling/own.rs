//! Rave's own events as iTIP objects: an event of Rave's calendars (the
//! master row and its changed occurrences) rendered as the iCalendar object
//! its guests get, its SEQUENCE and the guests' answers (V156); and
//! [`schedule_own`], which the event routes call after every write.

use std::collections::{BTreeMap, HashMap};

use chrono::{Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::deliver::{self, Outcome, Sender};
use super::{address_of, ie, plain_address, plan, significant_change, Object};
use crate::db;
use crate::db::calendar::{parse_exdates, parse_stored_time, CalendarEvent, TimeForm};

/// A guest of a meeting the user organizes, as the event shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct GuestView {
    pub email: String,
    /// NEEDS-ACTION, ACCEPTED, TENTATIVE, DECLINED, DELEGATED.
    pub partstat: String,
}

/// A guest's answer as stored (`calendar_events.guest_status`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GuestStatus {
    pub partstat: String,
    /// DTSTAMP of the REPLY that set it: an older one is not applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dtstamp: Option<String>,
    /// The SEQUENCE of the last invitation (REQUEST) Rave queued for this
    /// guest: their answer to it, or to a later one, is current. `None`
    /// (answers kept before this was recorded): the event's SEQUENCE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<i64>,
}

impl GuestStatus {
    fn needs_action() -> GuestStatus {
        GuestStatus { partstat: "NEEDS-ACTION".into(), ..Default::default() }
    }
}

pub type Statuses = BTreeMap<String, GuestStatus>;

pub fn read_statuses(json: Option<&str>) -> Statuses {
    json.and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default()
}

/// The addresses in an event's `attendees` (a JSON list of addresses,
/// `Name <address>` or objects with `email`), lower case, each once.
pub fn attendee_addresses(json: &str) -> Vec<String> {
    let list: Vec<serde_json::Value> = serde_json::from_str(json).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for v in list {
        let raw = v.as_str().map(str::to_string).or_else(|| v["email"].as_str().map(str::to_string)).unwrap_or_default();
        let inner = match (raw.rfind('<'), raw.rfind('>')) {
            (Some(a), Some(b)) if a < b => raw[a + 1..b].to_string(),
            _ => raw,
        };
        let a = address_of(&inner);
        if plain_address(&a) && !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// An event of Rave's own calendars with what scheduling keeps of it.
#[derive(Debug, Clone)]
pub struct OwnEvent {
    pub master: CalendarEvent,
    pub overrides: Vec<CalendarEvent>,
    pub sequence: i64,
    pub i_organize: bool,
    pub statuses: Statuses,
}

impl OwnEvent {
    pub fn uid(&self) -> String {
        self.master.uid.clone().unwrap_or_else(|| format!("{}@rave", self.master.id))
    }

    pub fn calendar_id(&self) -> i64 {
        self.master.calendar_id.unwrap_or(1)
    }

    /// The guests (attendees that are not the user).
    pub fn guests(&self, me: &[String]) -> Vec<String> {
        let mine = |a: &str| me.iter().any(|m| m.eq_ignore_ascii_case(a));
        attendee_addresses(&self.master.attendees).into_iter().filter(|a| !mine(a)).collect()
    }

    /// Someone else's meeting (an accepted invitation): the user is a guest.
    pub fn someone_elses(&self, me: &[String]) -> bool {
        let organizer = self.master.organizer.trim();
        self.master.source == "invite" || (!organizer.is_empty() && !me.iter().any(|m| m.eq_ignore_ascii_case(organizer)) && !self.i_organize)
    }
}

/// The event (master and changed occurrences) of the event or occurrence `id`.
pub fn load_by_id(conn: &Connection, id: &str) -> Result<Option<OwnEvent>, String> {
    let master_id = match db::calendar::get_row(conn, id)? {
        Some(r) => r.series_id.unwrap_or(r.id),
        None => match db::calendar::split_occurrence_id(id) {
            Some((m, _)) => m.to_string(),
            None => return Ok(None),
        },
    };
    load_master(conn, &master_id)
}

/// The event whose master row has this id.
pub fn load_master(conn: &Connection, master_id: &str) -> Result<Option<OwnEvent>, String> {
    let Some(master) = db::calendar::get_row(conn, master_id)?.filter(|m| m.series_id.is_none()) else { return Ok(None) };
    let (sequence, i_organize, statuses): (i64, i64, Option<String>) = conn
        .query_row("SELECT sequence, i_organize, guest_status FROM calendar_events WHERE id = ?1", [master_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|e| e.to_string())?;
    let ids: Vec<String> = conn
        .prepare("SELECT id FROM calendar_events WHERE series_id = ?1 ORDER BY recurrence_id")
        .and_then(|mut st| st.query_map([master_id], |r| r.get(0))?.collect())
        .map_err(|e| e.to_string())?;
    let mut overrides = Vec::new();
    for id in ids {
        if let Some(r) = db::calendar::get_row(conn, &id)? {
            overrides.push(r);
        }
    }
    Ok(Some(OwnEvent { master, overrides, sequence, i_organize: i_organize != 0, statuses: read_statuses(statuses.as_deref()) }))
}

/// The master of the event with this iCalendar UID in one of Rave's calendars.
pub fn load_by_uid(conn: &Connection, uid: &str) -> Result<Option<OwnEvent>, String> {
    let id: Option<String> = conn
        .query_row("SELECT id FROM calendar_events WHERE uid = ?1 AND series_id IS NULL ORDER BY created_at LIMIT 1", [uid], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    match id {
        Some(id) => load_master(conn, &id),
        None => Ok(None),
    }
}

/// The guests of an event the user organizes with their answers, for the API.
pub fn guest_views(conn: &Connection, event: &CalendarEvent, me: &[String]) -> Result<Vec<GuestView>, String> {
    let master = event.series_id.clone().unwrap_or_else(|| event.id.clone());
    let Some(own) = load_master(conn, &master)? else { return Ok(Vec::new()) };
    if !own.i_organize {
        return Ok(Vec::new());
    }
    Ok(own
        .guests(me)
        .into_iter()
        .map(|email| {
            let partstat = own.statuses.get(&email).map(|s| s.partstat.clone()).unwrap_or_else(|| "NEEDS-ACTION".into());
            GuestView { email, partstat }
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn zone_of(e: &CalendarEvent) -> Option<Tz> {
    e.time_zone.as_deref().and_then(|z| z.parse().ok())
}

fn day(stored: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(stored.get(..10)?, "%Y-%m-%d").ok()
}

/// A stored time as a property line (`DTSTART;TZID=Europe/Stockholm:20261221T090000`).
fn dt_line(name: &str, stored: &str, all_day: bool, zone: Option<Tz>) -> Option<String> {
    if all_day {
        return Some(format!("{name};VALUE=DATE:{}", day(stored)?.format("%Y%m%d")));
    }
    let (t, form) = parse_stored_time(stored)?;
    Some(match (form, zone) {
        (TimeForm::Utc, _) => format!("{name}:{}", t.format("%Y%m%dT%H%M%SZ")),
        (TimeForm::Date, _) => format!("{name};VALUE=DATE:{}", t.format("%Y%m%d")),
        (TimeForm::Floating, Some(z)) => format!("{name};TZID={}:{}", z.name(), t.format("%Y%m%dT%H%M%S")),
        (TimeForm::Floating, None) => format!("{name}:{}", t.format("%Y%m%dT%H%M%S")),
    })
}

/// DTSTART and DTEND of a row (an all-day event's end is the day after its last).
fn times(e: &CalendarEvent, zone: Option<Tz>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(s) = dt_line("DTSTART", &e.start_time, e.all_day, zone) {
        out.push(s);
    }
    if e.all_day {
        let start = day(&e.start_time);
        let last = day(&e.end_time).unwrap_or_else(|| start.unwrap_or_default());
        // Rave's own all-day events end at 23:59:59 on their last day; a date is already exclusive.
        let end = if e.end_time.len() > 10 { last.succ_opt() } else { Some(last) };
        if let (Some(s), Some(end)) = (start, end) {
            out.push(format!("DTEND;VALUE=DATE:{}", end.max(s.succ_opt().unwrap_or(s)).format("%Y%m%d")));
        }
    } else if let Some(end) = dt_line("DTEND", &e.end_time, false, zone) {
        out.push(end);
    }
    out
}

fn status_line(status: &str) -> Option<&'static str> {
    match status {
        "tentative" => Some("STATUS:TENTATIVE"),
        "cancelled" => Some("STATUS:CANCELLED"),
        "confirmed" => Some("STATUS:CONFIRMED"),
        _ => None,
    }
}

fn text_lines(e: &CalendarEvent) -> Vec<String> {
    let mut out = vec![format!("SUMMARY:{}", ie::escape_text(e.title.trim()))];
    if !e.location.trim().is_empty() {
        out.push(format!("LOCATION:{}", ie::escape_text(e.location.trim())));
    }
    if !e.description.trim().is_empty() {
        out.push(format!("DESCRIPTION:{}", ie::escape_text(e.description.trim())));
    }
    if let Some(u) = e.meeting_url.as_deref().filter(|u| !u.is_empty()) {
        out.push(format!("URL:{}", u.replace(['\r', '\n'], "")));
    }
    if let Some(s) = status_line(&e.status) {
        out.push(s.to_string());
    }
    out
}

fn people(organizer: &Sender, guests: &[String], statuses: &Statuses) -> Vec<String> {
    let mut out = Vec::new();
    let mut org = "ORGANIZER".to_string();
    if !organizer.name.trim().is_empty() {
        org.push_str(";CN=");
        org.push_str(&ie::param_value(organizer.name.trim()));
    }
    out.push(format!("{org}:mailto:{}", organizer.email));
    for g in guests {
        let partstat = statuses.get(g).map(|s| s.partstat.as_str()).unwrap_or("NEEDS-ACTION");
        let rsvp = if partstat == "NEEDS-ACTION" { ";RSVP=TRUE" } else { "" };
        out.push(format!("ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT={partstat}{rsvp}:mailto:{g}"));
    }
    out
}

/// A stored repeat rule as the guests get it: UNTIL in the form RFC 5545
/// §3.3.10 asks for with the event's DTSTART — a date for an all-day event,
/// UTC for a zoned or UTC start (a floating UNTIL is the event's wall-clock
/// time, so read in its zone), floating only with a floating start.
fn itip_rule(rule: &str, e: &CalendarEvent, zone: Option<Tz>) -> String {
    let start_form = parse_stored_time(&e.start_time).map(|(_, f)| f);
    rule.split(';')
        .map(|part| {
            let Some((k, v)) = part.split_once('=').filter(|(k, _)| k.eq_ignore_ascii_case("UNTIL")) else { return part.to_string() };
            let v = v.trim();
            if e.all_day {
                return format!("{k}={}", v.get(..8).unwrap_or(v));
            }
            let floating = v.len() == 15 && v.is_ascii() && v.as_bytes()[8] == b'T';
            let local = floating.then(|| chrono::NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()).flatten();
            match (local, start_form, zone) {
                (Some(t), Some(TimeForm::Floating), Some(z)) => {
                    let at = crate::calendar::tz::to_utc(z, t).map_or(t, |u| u.naive_utc());
                    format!("{k}={}", at.format("%Y%m%dT%H%M%SZ"))
                }
                (Some(_), Some(TimeForm::Utc), _) => crate::db::calendar::utc_until(part),
                _ => part.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// The event's iCalendar object as its guests get it (no METHOD: `plan`
/// adds it), with `sequence` and the guests' answers.
pub fn render(ev: &OwnEvent, organizer: &Sender, guests: &[String], sequence: i64, now: chrono::DateTime<Utc>) -> String {
    let m = &ev.master;
    let zone = zone_of(m);
    let uid = ev.uid();
    let stamp = ie::stamp(now);
    let head = |lines: &mut Vec<String>| {
        lines.push("BEGIN:VEVENT".into());
        lines.push(format!("UID:{uid}"));
        lines.push(format!("DTSTAMP:{stamp}"));
        lines.push(format!("SEQUENCE:{sequence}"));
    };
    let mut cal = ie::Ical::empty();
    if let (Some(z), false) = (zone, m.all_day)
        && let Some((start, TimeForm::Floating)) = parse_stored_time(&m.start_time)
    {
        let to = if m.recurrence_rule.is_some() { start + Duration::days(366 * 2) } else { start + Duration::days(2) };
        let lines = ie::vtimezone(z, z.name(), start - Duration::days(1), to);
        cal.add_component(ie::Component::from_lines(&lines, "\r\n"));
    }
    let mut lines = Vec::new();
    head(&mut lines);
    lines.extend(times(m, zone));
    if let Some(rule) = m.recurrence_rule.as_deref().filter(|r| !r.trim().is_empty()) {
        lines.push(format!("RRULE:{}", itip_rule(rule.trim().trim_start_matches("RRULE:"), m, zone)));
        for x in m.exdates.as_deref().map(parse_exdates).unwrap_or_default() {
            if let Some(l) = dt_line("EXDATE", &x, m.all_day, zone) {
                lines.push(l);
            }
        }
    }
    lines.extend(text_lines(m));
    lines.extend(people(organizer, guests, &ev.statuses));
    lines.push("END:VEVENT".into());
    cal.add_component(ie::Component::from_lines(&lines, "\r\n"));
    for o in &ev.overrides {
        let Some(rid) = o.recurrence_id.as_deref() else { continue };
        let mut lines = Vec::new();
        head(&mut lines);
        if let Some(l) = dt_line("RECURRENCE-ID", rid, m.all_day, zone) {
            lines.push(l);
        }
        lines.extend(times(o, zone_of(o).or(zone)));
        lines.extend(text_lines(o));
        lines.extend(people(organizer, guests, &ev.statuses));
        lines.push("END:VEVENT".into());
        cal.add_component(ie::Component::from_lines(&lines, "\r\n"));
    }
    cal.text()
}

// ---------------------------------------------------------------------------
// After a write
// ---------------------------------------------------------------------------

/// Who may organize the events of the database [`prepare`] reads: its
/// owner's login and the current `write` members of each shared calendar
/// (`calendar::sharing::writers_of`).
#[derive(Debug, Clone, Default)]
pub struct Authors {
    pub owner: String,
    pub writers: HashMap<String, Vec<String>>,
}

impl Authors {
    /// The owner alone (calendars shared with nobody who may write).
    #[cfg(test)]
    pub fn owner_only(owner: &str) -> Authors {
        Authors { owner: owner.to_string(), writers: HashMap::new() }
    }
}

/// Whether `login` organizes the event in the calendar it is in: who made it
/// through Rave while they may still change that calendar, else the
/// calendar's owner (`calendar::sharing::Organizers`).
fn organizes(conn: &Connection, ev: &OwnEvent, login: &str, authors: &Authors) -> bool {
    let who = crate::calendar::sharing::organizers_of_calendar(conn, ev.master.calendar_id, &authors.owner, &authors.writers);
    who.organizer(ev.master.created_by.as_deref()).eq_ignore_ascii_case(login)
}

/// What [`prepare`] decided: the messages and who sends them.
pub(super) struct Prepared {
    pub(super) messages: Vec<super::Message>,
    pub(super) calendar: i64,
    /// The guests the event has or had (the most of before and after): over
    /// [`super::MAX_GUESTS`] nothing is sent, a cancellation neither.
    pub(super) guests: usize,
    pub(super) target: String,
    /// The master the event has now (`None`: deleted), the address it is
    /// organized from and its SEQUENCE before the change: what
    /// [`record_sent`] needs once the messages went out.
    pub(super) master: Option<String>,
    pub(super) organizer: String,
    pub(super) old_sequence: i64,
    /// The whole event as an invitation to every guest now (not sent
    /// itself): what invitations still held for it are brought up to
    /// ([`super::held::hold`]).
    pub(super) current: Option<super::Message>,
}

/// Plan a change of an own event and keep its scheduling state: SEQUENCE
/// raised for a significant change (not for occurrences only removed), the
/// answers of guests no longer invited dropped, the DTSTAMP. The guests'
/// answers are set back to NEEDS-ACTION, and the user marked as organizer,
/// only once an invitation actually goes out ([`record_sent`]). `before`:
/// the event as it was (None: new); `after`: the master id it has now
/// (None: deleted). Nothing for an event without guests or someone else's.
///
/// `sender`: who organizes when the event is in someone else's calendar
/// (a member of a shared calendar, [`super::shared`]); `None`: the
/// calendar's organizer ([`deliver::organizer_for`]). Only the event's
/// organizer mails its guests: who made it through Rave (`created_by`),
/// else the calendar's owner (`calendar::sharing::organizer_of`) — so the
/// owner never mails for a meeting a member organizes, nor a member for
/// one the owner or another member organizes. A meeting made by someone
/// who may no longer change the calendar is the owner's (`authors`, with
/// `login` the one changing it).
pub(super) fn prepare(
    conn: &Connection,
    before: Option<OwnEvent>,
    after: Option<&str>,
    me: &[String],
    (login, authors): (&str, &Authors),
    now: chrono::DateTime<Utc>,
    sender: Option<&Sender>,
) -> Result<Option<Prepared>, String> {
    let after = match after {
        Some(id) => load_master(conn, id)?,
        None => None,
    };
    let Some(base) = after.as_ref().or(before.as_ref()) else { return Ok(None) };
    if base.someone_elses(me) || !organizes(conn, base, login, authors) {
        return Ok(None);
    }
    let old_guests = before.as_ref().map(|b| b.guests(me)).unwrap_or_default();
    let new_guests = after.as_ref().map(|a| a.guests(me)).unwrap_or_default();
    if old_guests.is_empty() && new_guests.is_empty() {
        return Ok(None);
    }
    let calendar = base.calendar_id();
    let sender = match sender {
        Some(s) => s.clone(),
        None => deliver::organizer_for(conn, calendar, login).unwrap_or_else(|_| deliver::Sender { identity_id: None, email: login.to_lowercase(), name: String::new() }),
    };
    let mut me = me.to_vec();
    me.push(sender.email.clone());
    let old_seq = before.as_ref().map(|b| b.sequence).or(after.as_ref().map(|a| a.sequence)).unwrap_or(0);
    let before_obj = before.as_ref().and_then(|b| Object::parse(&render(b, &sender, &old_guests, old_seq, now), None));
    let mut sequence = old_seq;
    if let Some(a) = &after {
        let draft = Object::parse(&render(a, &sender, &new_guests, old_seq, now), None);
        let significant = match (&before_obj, &draft) {
            (Some(b), Some(d)) => significant_change(b, d),
            _ => false,
        };
        if significant {
            sequence += 1;
        }
        // The answers of guests still invited. After a significant change
        // they are asked again once the update goes out (`record_sent`):
        // until then their answers to what they have still count.
        let statuses: Statuses = a.statuses.iter().filter(|(k, _)| new_guests.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        let json = (!statuses.is_empty()).then(|| serde_json::to_string(&statuses).unwrap_or_default());
        conn.execute(
            "UPDATE calendar_events SET sequence = ?2, dtstamp = ?3, guest_status = ?4 WHERE id = ?1",
            params![a.master.id, sequence, ie::stamp(now), json],
        )
        .map_err(|e| e.to_string())?;
    }
    let after = match &after {
        Some(a) => load_master(conn, &a.master.id)?,
        None => None,
    };
    let after_obj = after.as_ref().and_then(|a| Object::parse(&render(a, &sender, &new_guests, sequence, now), None));
    let messages = plan(before_obj.as_ref(), after_obj.as_ref(), &me, now);
    let target = after.as_ref().or(before.as_ref()).map(|e| e.master.id.clone()).unwrap_or_default();
    Ok(Some(Prepared {
        messages,
        calendar,
        guests: old_guests.len().max(new_guests.len()),
        target,
        master: after.as_ref().map(|a| a.master.id.clone()),
        organizer: sender.email,
        old_sequence: old_seq,
        current: after_obj.as_ref().and_then(|a| super::current_request(a, &me, now)),
    }))
}

/// After a change's messages went out (`queued`; `held` with `queued`
/// false): the user organizes the meeting now (`i_organize`, `organizer`),
/// and every guest a whole-event invitation was queued for has its
/// SEQUENCE noted (`GuestStatus::sent`); a guest who gets a higher SEQUENCE
/// than they had (a significant change) is asked again (NEEDS-ACTION).
/// Nothing is written for an event that is gone.
pub(super) fn record_sent(conn: &Connection, p: &Prepared, queued: bool) -> Result<(), String> {
    let Some(id) = p.master.as_deref() else { return Ok(()) };
    let Some(ev) = load_master(conn, id)? else { return Ok(()) };
    let mut statuses = ev.statuses.clone();
    if queued {
        for m in p.messages.iter().filter(|m| m.method == super::Method::Request && m.recurrence_id.is_empty()) {
            for g in &m.to {
                let st = statuses.entry(g.clone()).or_insert_with(GuestStatus::needs_action);
                let had = st.sent.unwrap_or(p.old_sequence);
                if m.sequence > had {
                    *st = GuestStatus::needs_action();
                }
                st.sent = Some(m.sequence.max(st.sent.unwrap_or(0)));
            }
        }
    }
    let json = (!statuses.is_empty()).then(|| serde_json::to_string(&statuses).unwrap_or_default());
    conn.execute(
        "UPDATE calendar_events SET i_organize = 1, organizer = ?2, guest_status = ?3 WHERE id = ?1",
        params![id, p.organizer, json],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// One write's scheduling: the event as it was (`before`, `None` for a
/// new one), its master ids now (`after`: none when deleted, two when
/// "this and following" split it), the user's addresses and whether to
/// keep quiet.
pub(super) struct Change {
    pub(super) before: Option<OwnEvent>,
    pub(super) after: Vec<String>,
    pub(super) me: Vec<String>,
    pub(super) quiet: bool,
}

/// After an event of Rave's own calendars was written: send what its guests
/// must be told (REQUEST, CANCEL) through the outbox, as the calendar's
/// organizer. `before`: the event as it was before the write (load it with
/// [`load_by_id`] first; `None` for a new one); `after`: the master ids it
/// has now (none when deleted; two when "this and following" split it).
/// `quiet`: the user chose not to tell the guests this time (or an agent
/// may not send mail): the state is kept, nothing is sent.
///
/// The entry point for every writer of the user's own events: the web,
/// agents (through the routes), and later CalDAV clients (P2). Members of
/// shared calendars go through [`super::shared::schedule_member`].
pub async fn schedule_own(
    services: &crate::routes::AppServices,
    session: &crate::auth::session::SessionState,
    before: Option<OwnEvent>,
    after: &[String],
    me: &[String],
    quiet: bool,
) -> Option<Outcome> {
    let change = Change { before, after: after.to_vec(), me: me.to_vec(), quiet };
    run(services, session, (&session.user_hash, &session.email), change, None, &deliver::Mode::Now).await
}

/// [`schedule_own`] for an event in the database of `events_of` (the user's
/// own, or a shared calendar's owner's: `(hash, login)`): its state is kept
/// there, the mail goes out from the session's user, as `sender` when
/// given; with [`deliver::Mode::Hold`] it waits for the user's next sign-in.
pub(super) async fn run(
    services: &crate::routes::AppServices,
    session: &crate::auth::session::SessionState,
    (events_of, owner_login): (&str, &str),
    change: Change,
    sender: Option<Sender>,
    mode: &deliver::Mode,
) -> Option<Outcome> {
    let now = Utc::now();
    let login = session.email.clone();
    let Change { before, after, me, quiet } = change;
    // Who may organize there: a meeting made by a member who may no longer
    // change the calendar is the owner's.
    let authors = match crate::calendar::sharing::writers_of(&crate::calendar::sharing::Env::of(services), events_of).await {
        Ok(writers) => Authors { owner: owner_login.to_string(), writers },
        Err(e) => {
            tracing::warn!(error = ?e, "Scheduling: reading the calendar's members failed");
            return None;
        }
    };
    let (me_c, after_ids, sender_c) = (me, after, sender.clone());
    let prepared = db::pool::with_user_db(&services.db_pool_manager, events_of, move |conn| {
        let mut out = Vec::new();
        let mut before = before;
        let ids: Vec<Option<String>> = if after_ids.is_empty() { vec![None] } else { after_ids.into_iter().map(Some).collect() };
        for id in ids {
            // The event as it was goes with the change of its own master (the
            // rest of a split series is new).
            let b = match (&before, &id) {
                (Some(b), Some(i)) if b.master.id != *i => None,
                _ => before.take(),
            };
            if let Some(p) = prepare(conn, b, id.as_deref(), &me_c, (&login, &authors), now, sender_c.as_ref())? {
                out.push(p);
            }
        }
        Ok(out)
    })
    .await;
    let prepared = match prepared {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, "Scheduling: reading the event failed");
            return None;
        }
    };
    let mut total: Option<Outcome> = None;
    for p in prepared {
        if p.messages.is_empty() && p.guests <= super::MAX_GUESTS {
            continue;
        }
        let outcome = if quiet || *mode == deliver::Mode::Skip {
            Outcome { status: "skipped", guests: 0, method: None, from: None, code: None }
        } else {
            let from = match &sender {
                Some(s) => deliver::SendAs::Address(s.email.clone()),
                None => deliver::SendAs::Calendar(p.calendar),
            };
            let current = p.current.clone();
            deliver::send(services, session, from, (p.messages.clone(), current), p.guests, &p.target, mode).await
        };
        if matches!(outcome.status, "queued" | "held") && outcome.guests > 0 {
            let queued = outcome.status == "queued";
            let written = db::pool::with_user_db(&services.db_pool_manager, events_of, move |conn| record_sent(conn, &p, queued)).await;
            if let Err(e) = written {
                tracing::warn!(error = %e, "Scheduling: noting the invitations sent failed");
            }
        }
        total = Some(match total {
            None => outcome,
            Some(mut t) if t.status == outcome.status => {
                t.guests += outcome.guests;
                t
            }
            // A refusal is what the user must hear.
            Some(t) if t.status == "queued" => outcome,
            Some(t) => t,
        });
    }
    total
}
