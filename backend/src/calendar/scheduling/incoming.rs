//! iTIP messages that arrive by mail (the sync calls [`apply`] for every new
//! mail with a calendar part), applied to events already in Rave's own
//! calendars, never creating one:
//!
//! - **Who sent it** is the mail's From: exactly one mailbox, parsed as a
//!   header (a display name never counts). `Sender:` does not count (anyone
//!   can add one). Without `TRUSTED_AUTHSERV_IDS` (or the user's trusted
//!   servers) a forged From is not caught by DMARC, so the From alone decides.
//! - **REPLY** to a meeting the user organizes: the guest's answer (PARTSTAT)
//!   is recorded when the mail is from that guest, the guest is invited,
//!   SEQUENCE is not older than the last invitation Rave sent the guest
//!   (else the event's) and DTSTAMP is newer than the guest's last applied
//!   answer. An answer for one occurrence (RECURRENCE-ID) is not recorded
//!   (answers are kept per meeting).
//! - **REQUEST** for a meeting the user is a guest of (an invitation they
//!   answered, kept in Rave's calendar): the update is applied when the
//!   mail is from the meeting's organizer, the organizer is the same, and
//!   SEQUENCE is newer (or equal with a newer DTSTAMP). The user's own
//!   answer stays. A REQUEST for an unknown UID is a new invitation: left
//!   to the invitation card's "Add to calendar".
//! - **CANCEL** from the organizer of such a meeting: the event (or the one
//!   occurrence) is marked cancelled, never deleted; the user removes it.
//! - Mail that failed DMARC at a trusted server applies nothing; links are
//!   never followed; a calendar part over 256 kB is not read. Every message
//!   is applied once (`itip_log`, keyed by Message-ID, UID and
//!   RECURRENCE-ID).

use rusqlite::{params, Connection};
use sha2::Digest;

use super::own::{load_by_uid, OwnEvent};
use super::{address_of, method_of, Object, MAX_INCOMING_BYTES};
use crate::db;
use crate::db::calendar::{parse_stored_time, TimeForm};

/// A mail with a calendar part.
#[derive(Debug, Clone, Copy)]
pub struct Mail<'a> {
    pub message_id: Option<&'a str>,
    pub raw_headers: &'a str,
    pub ics: &'a str,
    /// DMARC failed at a server the user or administrator trusts.
    pub dmarc_failed: bool,
}

/// A [`Mail`] kept for applying later (a shared calendar's owner's database).
#[derive(Debug, Clone)]
pub struct OwnedMail {
    pub message_id: Option<String>,
    pub raw_headers: String,
    pub ics: String,
    pub dmarc_failed: bool,
}

impl OwnedMail {
    pub fn of(m: &Mail<'_>) -> OwnedMail {
        OwnedMail { message_id: m.message_id.map(str::to_string), raw_headers: m.raw_headers.to_string(), ics: m.ics.to_string(), dmarc_failed: m.dmarc_failed }
    }

    pub fn mail(&self) -> Mail<'_> {
        Mail { message_id: self.message_id.as_deref(), raw_headers: &self.raw_headers, ics: &self.ics, dmarc_failed: self.dmarc_failed }
    }
}

/// What became of an incoming message.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    pub method: String,
    pub uid: String,
    /// applied | stale | refused_sender | no_event | ignored
    pub outcome: &'static str,
    /// The event's id ('' when none was found).
    pub target: String,
    pub summary: String,
    /// The own calendar it is in (to tell open apps).
    pub calendar: Option<i64>,
    /// REPLY: who answered and how.
    pub detail: Option<String>,
}

/// The mail's sender: the one mailbox of its one From header, parsed as a
/// header (quoted display names, comments, groups), lower case. `None`
/// when there is no From, more than one From header, or a From with
/// several mailboxes or none: such a mail answers nothing. `Sender:` is not
/// read (anyone can add one, and nothing checks it).
pub fn from_mailbox(raw_headers: &str) -> Option<String> {
    let froms = raw_headers
        .split('\n')
        .filter(|l| l.get(..5).is_some_and(|h| h.eq_ignore_ascii_case("from:")))
        .count();
    if froms != 1 {
        return None;
    }
    let mut raw = raw_headers.trim_end_matches(['\r', '\n']).to_string();
    raw.push_str("\r\n\r\n");
    let parsed = mail_parser::MessageParser::default().parse_headers(raw.as_bytes())?;
    let mut mailboxes = parsed.from()?.iter();
    let only = mailboxes.next()?;
    if mailboxes.next().is_some() {
        return None;
    }
    let address = only.address()?.trim().to_lowercase();
    super::plain_address(&address).then_some(address)
}

/// An iCalendar date or date-time (`RECURRENCE-ID` value, with its TZID) in
/// the stored form of a master starting `master_start`.
fn stored_rid(value: &str, tzid: Option<&str>, master_start: &str) -> Option<String> {
    let v = value.trim();
    let (_, form) = parse_stored_time(master_start)?;
    if v.len() == 8 {
        let d = chrono::NaiveDate::parse_from_str(v, "%Y%m%d").ok()?;
        return Some(match form {
            TimeForm::Date => d.format("%Y-%m-%d").to_string(),
            _ => format!("{}T00:00:00", d.format("%Y-%m-%d")),
        });
    }
    let utc = v.ends_with('Z');
    let t = chrono::NaiveDateTime::parse_from_str(v.trim_end_matches('Z'), "%Y%m%dT%H%M%S").ok()?;
    let fmt = |t: chrono::NaiveDateTime, z: bool| format!("{}{}", t.format("%Y-%m-%dT%H:%M:%S"), if z { "Z" } else { "" });
    Some(match (form, utc) {
        (TimeForm::Utc, true) | (TimeForm::Floating, false) => fmt(t, utc),
        (TimeForm::Date, _) => t.format("%Y-%m-%d").to_string(),
        // A zoned occurrence of a UTC master: the instant.
        (TimeForm::Utc, false) => {
            let zone = tzid.and_then(crate::calendar::tz::resolve_tzid)?;
            fmt(crate::calendar::tz::to_utc(zone, t)?.naive_utc(), true)
        }
        // A UTC occurrence of a floating master (the event's zone, else UTC).
        (TimeForm::Floating, true) => fmt(t, false),
    })
}

fn log(conn: &Connection, a: &Applied, key: &str, rid: &str, sequence: i64, peer: &str, now: i64) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO itip_log (at, direction, method, ical_uid, recurrence_id, sequence, message_id, peer, recipients, target, outcome)
         VALUES (?1, 'in', ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9)",
        params![now, a.method, a.uid, rid, sequence, key, peer, a.target, a.outcome],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Apply an incoming iTIP message (see the module). `me`: the user's
/// addresses. `None`: not an iTIP message Rave applies, or already done.
pub fn apply(conn: &Connection, mail: &Mail<'_>, me: &[String], now: i64) -> Result<Option<Applied>, String> {
    apply_with(conn, mail, me, now, load_by_uid)
}

/// [`apply`] to the event with the master id `master` (a meeting the user
/// organizes in a calendar shared with them: the owner's database).
pub fn apply_to(conn: &Connection, mail: &Mail<'_>, me: &[String], master: &str, now: i64) -> Result<Option<Applied>, String> {
    apply_with(conn, mail, me, now, |c, _| super::own::load_master(c, master))
}

fn apply_with(
    conn: &Connection,
    mail: &Mail<'_>,
    me: &[String],
    now: i64,
    find: impl FnOnce(&Connection, &str) -> Result<Option<OwnEvent>, String>,
) -> Result<Option<Applied>, String> {
    if mail.ics.len() > MAX_INCOMING_BYTES {
        return Ok(None);
    }
    let Some(method) = method_of(mail.ics).filter(|m| matches!(m.as_str(), "REPLY" | "REQUEST" | "CANCEL")) else { return Ok(None) };
    let Some(obj) = Object::parse(mail.ics, None) else { return Ok(None) };
    let first = obj.ical.events_of(&obj.uid).next().cloned();
    let Some(first) = first else { return Ok(None) };
    let rid = first.get("RECURRENCE-ID").map(|l| (l.value().trim().to_string(), l.param("TZID")));
    let rid_key = rid.as_ref().map(|(v, _)| v.clone()).unwrap_or_default();
    let key = match mail.message_id.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => m.to_string(),
        None => format!("sha256:{}", sha2::Sha256::digest(mail.ics.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>()),
    };
    let seen: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM itip_log WHERE direction = 'in' AND message_id = ?1 AND ical_uid = ?2 AND recurrence_id = ?3)",
            params![key, obj.uid, rid_key],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if seen {
        return Ok(None);
    }
    let sender = from_mailbox(mail.raw_headers);
    let sequence = obj.sequence();
    let dtstamp = first.value("DTSTAMP").map(|s| s.trim().to_string()).unwrap_or_default();
    let ev = find(conn, &obj.uid)?;
    let mut a = Applied {
        method: method.clone(),
        uid: obj.uid.clone(),
        outcome: "no_event",
        target: ev.as_ref().map(|e| e.master.id.clone()).unwrap_or_default(),
        summary: ev.as_ref().map(|e| e.master.title.clone()).unwrap_or_else(|| obj.summary()),
        calendar: ev.as_ref().and_then(|e| e.master.calendar_id),
        detail: None,
    };
    let peer = sender.clone().unwrap_or_default();
    let Some(ev) = ev else {
        log(conn, &a, &key, &rid_key, sequence, &peer, now)?;
        return Ok(Some(a));
    };
    let msg = Msg { sender: sender.as_deref(), dmarc_failed: mail.dmarc_failed, sequence, dtstamp: &dtstamp, ics: mail.ics };
    a.outcome = match method.as_str() {
        "REPLY" => reply(conn, &ev, &first, &msg, rid.is_some(), me, &mut a.detail)?,
        _ => organizer_change(conn, &ev, &obj, &method, &msg, rid.as_ref())?,
    };
    log(conn, &a, &key, &rid_key, sequence, &peer, now)?;
    Ok(Some(a))
}

/// What an incoming message says about itself.
struct Msg<'a> {
    /// The From mailbox, lower case ([`from_mailbox`]).
    sender: Option<&'a str>,
    dmarc_failed: bool,
    sequence: i64,
    dtstamp: &'a str,
    ics: &'a str,
}

fn reply(
    conn: &Connection,
    ev: &OwnEvent,
    comp: &crate::calendar::ical_edit::Component,
    msg: &Msg<'_>,
    occurrence: bool,
    me: &[String],
    detail: &mut Option<String>,
) -> Result<&'static str, String> {
    let Msg { sender, dmarc_failed, sequence, dtstamp, .. } = *msg;
    if !ev.i_organize {
        return Ok("ignored");
    }
    let Some(line) = comp.get_all("ATTENDEE").into_iter().next().cloned() else { return Ok("ignored") };
    let who = address_of(line.value());
    let partstat = line.param("PARTSTAT").unwrap_or_default().to_ascii_uppercase();
    *detail = Some(format!("{who} {partstat}"));
    if dmarc_failed || sender != Some(who.as_str()) || !ev.guests(me).contains(&who) {
        return Ok("refused_sender");
    }
    if occurrence || !matches!(partstat.as_str(), "ACCEPTED" | "DECLINED" | "TENTATIVE" | "DELEGATED" | "NEEDS-ACTION") {
        return Ok("ignored");
    }
    // An answer to an older invitation than the last one the guest got (a
    // change not sent yet, or sent quietly, does not make it old).
    let mut statuses = ev.statuses.clone();
    let current = statuses.get(&who).and_then(|s| s.sent).unwrap_or(ev.sequence);
    if sequence < current {
        return Ok("stale");
    }
    if statuses.get(&who).and_then(|s| s.dtstamp.as_deref()).is_some_and(|old| !dtstamp.is_empty() && old >= dtstamp) {
        return Ok("stale");
    }
    let st = statuses.entry(who).or_default();
    st.partstat = partstat;
    st.dtstamp = Some(dtstamp.to_string()).filter(|d| !d.is_empty());
    conn.execute(
        "UPDATE calendar_events SET guest_status = ?2 WHERE id = ?1",
        params![ev.master.id, serde_json::to_string(&statuses).map_err(|e| e.to_string())?],
    )
    .map_err(|e| e.to_string())?;
    Ok("applied")
}

/// REQUEST (an update) or CANCEL from the organizer of a meeting the user
/// is a guest of.
fn organizer_change(
    conn: &Connection,
    ev: &OwnEvent,
    obj: &Object,
    method: &str,
    msg: &Msg<'_>,
    rid: Option<&(String, Option<String>)>,
) -> Result<&'static str, String> {
    let Msg { sender, dmarc_failed, sequence, dtstamp, ics } = *msg;
    if ev.i_organize {
        return Ok("ignored");
    }
    let organizer = ev.master.organizer.trim().to_lowercase();
    if organizer.is_empty() {
        return Ok("ignored");
    }
    let named = obj.organizer();
    if dmarc_failed || sender != Some(organizer.as_str()) || named.as_deref().is_some_and(|n| n != organizer) {
        return Ok("refused_sender");
    }
    let stored_stamp: Option<String> = conn
        .query_row("SELECT dtstamp FROM calendar_events WHERE id = ?1", [&ev.master.id], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let newer_stamp = stored_stamp.as_deref().is_none_or(|old| dtstamp > old);
    let stamp = |conn: &Connection, id: &str| {
        conn.execute("UPDATE calendar_events SET sequence = MAX(sequence, ?2), dtstamp = ?3 WHERE id = ?1", params![id, sequence, dtstamp])
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    match (method, rid) {
        ("CANCEL", None) => {
            if sequence < ev.sequence {
                return Ok("stale");
            }
            db::write_atomic(conn, |c| {
                c.execute("UPDATE calendar_events SET status = 'cancelled' WHERE id = ?1", [&ev.master.id]).map_err(|e| e.to_string())?;
                stamp(c, &ev.master.id)
            })?;
            Ok("applied")
        }
        ("CANCEL", Some((value, tzid))) => {
            if sequence < ev.sequence {
                return Ok("stale");
            }
            let Some(stored) = stored_rid(value, tzid.as_deref(), &ev.master.start_time) else { return Ok("ignored") };
            let id = db::calendar::occurrence_id(&ev.master.id, &stored);
            let change = db::calendar::UpdateEvent { status: Some("cancelled".into()), ..Default::default() };
            let done = db::write_atomic(conn, |c| {
                let done = db::calendar_series::update_scoped(c, &id, &change, db::calendar_series::Scope::This)?;
                if done.is_some() {
                    stamp(c, &ev.master.id)?;
                }
                Ok(done)
            })?;
            Ok(if done.is_some() { "applied" } else { "no_event" })
        }
        ("REQUEST", Some(_)) => Ok("ignored"),
        ("REQUEST", None) => {
            if sequence < ev.sequence || (sequence == ev.sequence && !newer_stamp) {
                return Ok("stale");
            }
            let parsed = crate::calendar::ics::parse_ics(ics).unwrap_or_default();
            let Some(new) = parsed.into_iter().next() else { return Ok("ignored") };
            let change = db::calendar::UpdateEvent {
                title: Some(new.title),
                description: Some(new.description),
                location: Some(new.location),
                start_time: Some(new.start_time),
                end_time: Some(new.end_time),
                all_day: Some(new.all_day),
                recurrence_rule: Some(new.recurrence_rule.unwrap_or_default()),
                attendees: Some(new.attendees),
                meeting_url: new.meeting_url,
                // Back from cancelled when the organizer sends it again; the
                // user's own answer (tentative) stays.
                status: (ev.master.status == "cancelled").then(|| "confirmed".to_string()),
                time_zone: new.time_zone,
                ..Default::default()
            };
            db::write_atomic(conn, |c| {
                db::calendar::update_event(c, &ev.master.id, &change)?;
                stamp(c, &ev.master.id)
            })?;
            Ok("applied")
        }
        _ => Ok("ignored"),
    }
}

/// The user's addresses as the mail sync knows them: identities, connected
/// accounts, Google accounts, and the login.
pub fn own_addresses(conn: &Connection, login: &str) -> Vec<String> {
    let mut out = vec![login.to_lowercase()];
    if let Ok(ids) = db::identities::list_identities(conn) {
        out.extend(ids.into_iter().map(|i| i.email.to_lowercase()));
    }
    if let Ok(mut st) = conn.prepare("SELECT username FROM fetch_accounts UNION SELECT email FROM google_accounts")
        && let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0))
    {
        out.extend(rows.flatten().filter(|a| a.contains('@')).map(|a| a.to_lowercase()));
    }
    out.sort();
    out.dedup();
    out
}
