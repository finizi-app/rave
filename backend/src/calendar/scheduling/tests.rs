//! Tests for the scheduling engine: the messages a change sends, the state
//! kept for own events, the outbox and its limits, and what incoming
//! messages may change.

use super::deliver::{self, Refusal, Sender};
use super::incoming::{self, Mail};
use super::own;
use super::*;
use crate::db;
use chrono::TimeZone;
use rusqlite::Connection;

const ME: &str = "alice@example.com";

fn me() -> Vec<String> {
    vec![ME.to_string()]
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 21, 10, 0, 0).unwrap()
}

/// A meeting `meet@example.com` with these extra VEVENT lines.
fn meeting(lines: &[&str]) -> String {
    let mut s = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:meet@example.com\r\nDTSTAMP:20261220T090000Z\r\n");
    for l in lines {
        s.push_str(l);
        s.push_str("\r\n");
    }
    s.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
    s
}

const ORG: &str = "ORGANIZER;CN=Alice:mailto:alice@example.com";
const BOB: &str = "ATTENDEE;CN=Bob;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@example.com";
const CAROL: &str = "ATTENDEE;PARTSTAT=ACCEPTED:mailto:carol@example.com";
const START: &str = "DTSTART:20270105T090000Z";
const END: &str = "DTEND:20270105T100000Z";

fn obj(lines: &[&str]) -> Object {
    Object::parse(&meeting(lines), None).expect("a meeting")
}

// ---------------------------------------------------------------------------
// What a change sends
// ---------------------------------------------------------------------------

#[test]
fn a_new_meeting_invites_every_guest_with_the_organizer_and_sequence() {
    let a = obj(&[START, END, "SUMMARY:Planning", "SEQUENCE:0", ORG, BOB, CAROL, "BEGIN:VALARM", "TRIGGER:-PT10M", "ACTION:DISPLAY", "END:VALARM"]);
    let out = plan(None, Some(&a), &me(), now());
    assert_eq!(out.len(), 1);
    let m = &out[0];
    assert_eq!(m.method, Method::Request);
    assert_eq!(m.to, ["bob@example.com", "carol@example.com"]);
    assert_eq!(m.sequence, 0);
    assert!(m.ics.contains("METHOD:REQUEST"), "{}", m.ics);
    assert!(m.ics.contains("ORGANIZER;CN=Alice:mailto:alice@example.com"));
    assert!(m.ics.contains("mailto:bob@example.com") && m.ics.contains("mailto:carol@example.com"));
    assert!(m.ics.contains("DTSTAMP:20261221T100000Z"), "stamped now");
    assert!(!m.ics.contains("VALARM"), "the organizer's alarms stay home");
    assert!(m.subject.starts_with("Invitation: Planning"), "{}", m.subject);
}

#[test]
fn the_organizer_among_the_attendees_is_not_mailed() {
    let a = obj(&[START, END, ORG, "ATTENDEE;PARTSTAT=ACCEPTED:mailto:alice@example.com", BOB]);
    let out = plan(None, Some(&a), &me(), now());
    assert_eq!(out[0].to, ["bob@example.com"]);
}

#[test]
fn deleting_a_meeting_cancels_it_with_a_higher_sequence() {
    let b = obj(&[START, END, "SUMMARY:Planning", "SEQUENCE:2", ORG, BOB, CAROL]);
    let out = plan(Some(&b), None, &me(), now());
    assert_eq!(out.len(), 1);
    let m = &out[0];
    assert_eq!(m.method, Method::Cancel);
    assert_eq!(m.sequence, 3);
    assert!(m.ics.contains("METHOD:CANCEL") && m.ics.contains("SEQUENCE:3") && m.ics.contains("STATUS:CANCELLED"), "{}", m.ics);
    assert_eq!(m.to, ["bob@example.com", "carol@example.com"]);
}

#[test]
fn a_moved_meeting_is_a_significant_change_and_an_update_to_all() {
    let b = obj(&[START, END, "SEQUENCE:0", ORG, BOB, CAROL]);
    let a = obj(&["DTSTART:20270105T110000Z", "DTEND:20270105T120000Z", "SEQUENCE:1", ORG, BOB, CAROL]);
    assert!(significant_change(&b, &a));
    let out = plan(Some(&b), Some(&a), &me(), now());
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].method, out[0].sequence), (Method::Request, 1));
    assert!(out[0].subject.starts_with("Updated invitation"), "{}", out[0].subject);
    assert_eq!(out[0].to.len(), 2);
}

#[test]
fn a_new_title_is_sent_but_is_not_significant() {
    let b = obj(&[START, END, "SUMMARY:Planning", ORG, BOB]);
    let a = obj(&[START, END, "SUMMARY:Planning 2027", ORG, BOB]);
    assert!(!significant_change(&b, &a));
    assert!(any_change(&b, &a));
    assert_eq!(plan(Some(&b), Some(&a), &me(), now()).len(), 1);
}

#[test]
fn nothing_changed_sends_nothing() {
    let b = obj(&[START, END, "SUMMARY:Planning", ORG, BOB]);
    assert!(plan(Some(&b), Some(&b), &me(), now()).is_empty());
}

#[test]
fn a_removed_guest_gets_only_their_cancellation_and_an_added_one_an_invitation() {
    let b = obj(&[START, END, ORG, BOB, CAROL]);
    let a = obj(&[START, END, ORG, BOB]);
    let out = plan(Some(&b), Some(&a), &me(), now());
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!((out[0].method, out[0].to.clone()), (Method::Cancel, vec!["carol@example.com".to_string()]));
    assert!(out[0].ics.contains("carol@example.com") && !out[0].ics.contains("bob@example.com"), "only their line");

    let added = obj(&[START, END, ORG, BOB, "ATTENDEE:mailto:dave@example.com"]);
    let out = plan(Some(&a), Some(&added), &me(), now());
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].method, out[0].to.clone()), (Method::Request, vec!["dave@example.com".to_string()]), "only the new guest");
}

#[test]
fn a_removed_occurrence_is_cancelled_alone() {
    let rule = "RRULE:FREQ=WEEKLY;COUNT=5";
    let b = obj(&[START, END, rule, ORG, BOB]);
    let a = obj(&[START, END, rule, "EXDATE:20270112T090000Z", ORG, BOB]);
    let out = plan(Some(&b), Some(&a), &me(), now());
    assert_eq!(out.len(), 1, "{out:?}");
    let m = &out[0];
    assert_eq!((m.method, m.recurrence_id.as_str()), (Method::Cancel, "20270112T090000Z"));
    assert!(m.ics.contains("RECURRENCE-ID:20270112T090000Z") && m.ics.contains("STATUS:CANCELLED"), "{}", m.ics);
    assert!(!m.ics.contains("RRULE"), "one occurrence, not the series");
}

#[test]
fn guests_the_server_tells_itself_are_left_out() {
    let a = obj(&[START, END, ORG, BOB, "ATTENDEE;SCHEDULE-AGENT=CLIENT:mailto:erin@example.com"]);
    assert_eq!(plan(None, Some(&a), &me(), now())[0].to, ["bob@example.com"]);
    let b = obj(&[START, END, ORG, "ATTENDEE;SCHEDULE-AGENT=SERVER;SCHEDULE-STATUS=1.2:mailto:bob@example.com"]);
    let m = &plan(None, Some(&b), &me(), now())[0];
    assert!(!m.ics.contains("SCHEDULE-"), "server parameters stripped: {}", m.ics);
}

#[test]
fn someone_elses_meeting_sends_a_reply_when_the_users_answer_changes_and_nothing_else() {
    let org = "ORGANIZER:mailto:dave@example.org";
    let mine = |p: &str| format!("ATTENDEE;PARTSTAT={p}:mailto:alice@example.com");
    let (pending, accepted) = (mine("NEEDS-ACTION"), mine("ACCEPTED"));
    let b = obj(&[START, END, org, &pending, BOB]);
    let a = obj(&[START, END, org, &accepted, BOB]);
    let out = plan(Some(&b), Some(&a), &me(), now());
    assert_eq!(out.len(), 1);
    assert_eq!((out[0].method, out[0].to.clone()), (Method::Reply, vec!["dave@example.org".to_string()]));
    assert!(out[0].ics.contains("METHOD:REPLY") && out[0].ics.contains("PARTSTAT=ACCEPTED"));
    assert!(!out[0].ics.contains("bob@example.com"), "only the user's own line");

    // A change of the time by the user: not theirs to send.
    let moved = obj(&["DTSTART:20270106T090000Z", "DTEND:20270106T100000Z", org, &accepted, BOB]);
    assert!(plan(Some(&a), Some(&moved), &me(), now()).is_empty());
    // A meeting the user is not even in.
    let other = obj(&[START, END, org, BOB]);
    assert!(plan(None, Some(&other), &me(), now()).is_empty());
}

#[test]
fn role_of_decides_who_sends() {
    let guests = obj(&[START, END, "ORGANIZER:mailto:dave@example.org", BOB, "ATTENDEE:mailto:alice@example.com"]).guests();
    assert_eq!(role_of(None, &guests, &me()), Role::Organizer, "nobody organizes yet: the user does");
    assert_eq!(role_of(Some("Alice@Example.com"), &guests, &me()), Role::Organizer, "any case");
    assert_eq!(role_of(Some("dave@example.org"), &guests, &me()), Role::Attendee(ME.into()));
    assert_eq!(role_of(Some("dave@example.org"), &guests, &["frank@example.com".into()]), Role::Other);
}

#[test]
fn organizer_messages_skip_the_sent_folder_and_replies_do_not() {
    assert!(is_organizer_message(Some("BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n")));
    assert!(is_organizer_message(Some("BEGIN:VCALENDAR\r\nMETHOD:CANCEL\r\nEND:VCALENDAR\r\n")));
    assert!(!is_organizer_message(Some("BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nEND:VCALENDAR\r\n")));
    assert!(!is_organizer_message(None));
}

// ---------------------------------------------------------------------------
// Own events, the outbox and its limits
// ---------------------------------------------------------------------------

fn db() -> Connection {
    db::pool::open_test_db()
}

/// An event: (title, start, end), attendees JSON, organizer, source, source UID.
fn create(conn: &Connection, (title, start, end): (&str, &str, &str), attendees: String, organizer: &str, source: &str, uid: Option<&str>) -> String {
    let ev = db::calendar::CreateEvent {
        title: title.into(),
        description: String::new(),
        location: "Room 1".into(),
        start_time: start.into(),
        end_time: end.into(),
        all_day: false,
        recurrence_rule: None,
        attendees,
        organizer: organizer.into(),
        status: "confirmed".into(),
        source: source.into(),
        source_uid: uid.map(str::to_string),
        source_message_uid: None,
        source_message_folder: None,
        meeting_url: None,
        color: None,
        reminder_minutes: None,
        time_zone: None,
    };
    db::calendar::create_event_in(conn, &ev, None).unwrap().id
}

fn new_event(conn: &Connection, attendees: &[&str]) -> String {
    create(conn, ("Planning", "2027-01-05T09:00:00Z", "2027-01-05T10:00:00Z"), serde_json::to_string(attendees).unwrap(), "", "manual", None)
}

fn identity(conn: &Connection, email: &str, default: bool) -> i64 {
    db::identities::create_identity(
        conn,
        &db::identities::CreateIdentity { display_name: "Alice".into(), email: email.into(), signature_html: String::new(), is_default: default },
    )
    .unwrap()
    .id
}

fn settings(per_hour: i64, per_day: i64) -> Settings {
    Settings { per_hour, per_day, trusted_authserv_ids: Vec::new() }
}

#[test]
fn the_calendars_organizer_identity_sends_else_the_default_else_the_login() {
    let conn = db();
    assert_eq!(deliver::organizer_for(&conn, 1, "Alice@example.com").unwrap(), Sender { identity_id: None, email: ME.into(), name: String::new() });
    let default = identity(&conn, "alice@example.com", true);
    let work = identity(&conn, "Alice@Work.example", false);
    assert_eq!(deliver::organizer_for(&conn, 1, ME).unwrap().identity_id, Some(default));
    conn.execute("UPDATE calendars SET organizer_identity_id = ?1 WHERE id = 1", [work]).unwrap();
    let s = deliver::organizer_for(&conn, 1, ME).unwrap();
    assert_eq!((s.identity_id, s.email.as_str()), (Some(work), "alice@work.example"));
    // An address the user has no identity for is refused.
    assert_eq!(deliver::sender_for_address(&conn, "mallory@example.net", ME), Err(Refusal::NoSender));
    assert_eq!(deliver::sender_for_address(&conn, "ALICE@work.example", ME).unwrap().identity_id, Some(work));
}

#[test]
fn a_new_own_event_with_guests_is_organized_by_the_user_and_invites_them() {
    let conn = db();
    let id = new_event(&conn, &["bob@example.com", "carol@example.com"]);
    let p = own::prepare(&conn, None, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().expect("guests to tell");
    assert_eq!(p.messages.len(), 1);
    let m = &p.messages[0];
    assert_eq!((m.method, m.sequence), (Method::Request, 0));
    assert!(m.ics.contains("ORGANIZER") && m.ics.contains("mailto:alice@example.com"), "{}", m.ics);
    assert!(m.ics.contains("LOCATION:Room 1"));
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert!(!ev.i_organize, "not until something went out");
    own::record_sent(&conn, &p, true).unwrap();
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert!(ev.i_organize);
    assert_eq!(ev.master.organizer, ME);
    assert_eq!(ev.statuses["bob@example.com"].sent, Some(0));

    // Moved: SEQUENCE raised, every guest asked again.
    conn.execute(
        "UPDATE calendar_events SET guest_status = ?2 WHERE id = ?1",
        [&id, r#"{"bob@example.com":{"partstat":"ACCEPTED","dtstamp":"20261221T090000Z","sent":0}}"#],
    )
    .unwrap();
    let before = own::load_by_id(&conn, &id).unwrap();
    let change = db::calendar::UpdateEvent { start_time: Some("2027-01-05T11:00:00Z".into()), end_time: Some("2027-01-05T12:00:00Z".into()), ..Default::default() };
    db::calendar::update_event(&conn, &id, &change).unwrap();
    let p = own::prepare(&conn, before, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    assert_eq!((p.messages[0].method, p.messages[0].sequence), (Method::Request, 1));
    assert!(p.messages[0].ics.contains("SEQUENCE:1"));
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert_eq!(ev.sequence, 1);
    assert_eq!(ev.statuses["bob@example.com"].partstat, "ACCEPTED", "kept until the update goes out");
    own::record_sent(&conn, &p, true).unwrap();
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert_eq!(ev.statuses["bob@example.com"], own::GuestStatus { partstat: "NEEDS-ACTION".into(), dtstamp: None, sent: Some(1) }, "asked again");

    // Deleted: a cancellation.
    let before = own::load_by_id(&conn, &id).unwrap();
    db::calendar::delete_event(&conn, &id).unwrap();
    let p = own::prepare(&conn, before, None, &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    assert_eq!((p.messages[0].method, p.messages[0].sequence), (Method::Cancel, 2));
}

#[test]
fn an_event_without_guests_or_someone_elses_is_left_alone() {
    let conn = db();
    let id = new_event(&conn, &[]);
    assert!(own::prepare(&conn, None, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().is_none());
    let invited = accepted_invitation(&conn);
    let before = own::load_by_id(&conn, &invited).unwrap();
    db::calendar::update_event(&conn, &invited, &db::calendar::UpdateEvent { title: Some("Mine now?".into()), ..Default::default() }).unwrap();
    assert!(own::prepare(&conn, before, Some(&invited), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().is_none(), "an accepted invitation is the organizer's");
}

fn request(to: &[&str]) -> Message {
    let o = obj(&[START, END, "SUMMARY:Planning", ORG, BOB]);
    let mut m = plan(None, Some(&o), &me(), now()).remove(0);
    m.to = to.iter().map(|s| s.to_string()).collect();
    m
}

#[test]
fn queued_invitations_are_outbox_mail_with_a_calendar_part_from_the_organizer() {
    let conn = db();
    let work = identity(&conn, "alice@work.example", false);
    let sender = Sender { identity_id: Some(work), email: "alice@work.example".into(), name: "Alice".into() };
    let ids = deliver::queue(&conn, &sender, &[request(&["bob@example.com", "carol@example.com"])], "ev1", now().timestamp(), &settings(200, 1000)).unwrap();
    assert_eq!(ids.len(), 1);
    let entry = db::outbox::get(&conn, &ids[0]).unwrap().unwrap();
    assert_eq!(entry.to_addrs, ["bob@example.com", "carol@example.com"]);
    assert_eq!(entry.from_identity_id, Some(work));
    assert!(entry.calendar.as_deref().is_some_and(|c| c.contains("METHOD:REQUEST")));
    assert_eq!(deliver::sent_since(&conn, now().timestamp() - 60).unwrap(), 2, "two recipients counted");
}

#[test]
fn the_hourly_and_daily_limits_are_never_passed() {
    let conn = db();
    let sender = Sender { identity_id: None, email: ME.into(), name: String::new() };
    let t = now().timestamp();
    let s = settings(3, 3);
    deliver::queue(&conn, &sender, &[request(&["bob@example.com", "carol@example.com"])], "a", t, &s).unwrap();
    assert_eq!(deliver::queue(&conn, &sender, &[request(&["dave@example.com", "erin@example.com"])], "b", t, &s), Err(Refusal::Limit), "3 per hour");
    let waiting: i64 = conn.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0)).unwrap();
    assert_eq!(waiting, 1, "all or nothing");
    // An hour later the hour is free again, the day is not.
    deliver::queue(&conn, &sender, &[request(&["dave@example.com"])], "c", t + 3601, &s).unwrap();
    assert_eq!(deliver::queue(&conn, &sender, &[request(&["erin@example.com"])], "d", t + 3602, &s), Err(Refusal::Limit), "3 per day");
    assert_eq!(Refusal::Limit.code(), Some(crate::error::codes::CALENDAR_INVITES_LIMIT));
}

#[test]
fn queue_takes_only_plain_addresses_and_never_mails_the_sender() {
    let conn = db();
    let sender = Sender { identity_id: None, email: ME.into(), name: String::new() };
    let t = now().timestamp();
    assert!(matches!(deliver::queue(&conn, &sender, &[request(&["bob@example.com\r\nBcc: x@example.net"])], "a", t, &settings(9, 9)), Err(Refusal::Db(_))));
    let ids = deliver::queue(&conn, &sender, &[request(&[ME])], "a", t, &settings(9, 9)).unwrap();
    assert!(ids.is_empty());
}

// ---------------------------------------------------------------------------
// Incoming
// ---------------------------------------------------------------------------

/// An own event Alice organizes with Bob and Carol invited; returns (id, uid).
fn organized(conn: &Connection) -> (String, String) {
    let id = new_event(conn, &["bob@example.com", "carol@example.com"]);
    let p = own::prepare(conn, None, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    own::record_sent(conn, &p, true).unwrap();
    let uid = own::load_master(conn, &id).unwrap().unwrap().uid();
    (id, uid)
}

fn reply_from(uid: &str, who: &str, partstat: &str, stamp: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:{stamp}\r\nSEQUENCE:0\r\nDTSTART:20270105T090000Z\r\n\
         ORGANIZER:mailto:alice@example.com\r\nATTENDEE;PARTSTAT={partstat}:mailto:{who}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn mail<'a>(from: &'a str, ics: &'a str, id: &'a str) -> Mail<'a> {
    Mail { message_id: Some(id), raw_headers: from, ics, dmarc_failed: false }
}

#[test]
fn a_guests_reply_from_that_guest_is_applied() {
    let conn = db();
    let (id, uid) = organized(&conn);
    let ics = reply_from(&uid, "bob@example.com", "ACCEPTED", "20261221T110000Z");
    let a = incoming::apply(&conn, &mail("From: Bob <Bob@Example.com>\r\n", &ics, "<r1@example.com>"), &me(), 1).unwrap().unwrap();
    assert_eq!((a.outcome, a.target.as_str()), ("applied", id.as_str()));
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert_eq!(ev.statuses["bob@example.com"].partstat, "ACCEPTED");
    let shown = own::guest_views(&conn, &ev.master, &me()).unwrap();
    let shown: Vec<(&str, &str)> = shown.iter().map(|g| (g.email.as_str(), g.partstat.as_str())).collect();
    assert_eq!(shown, [("bob@example.com", "ACCEPTED"), ("carol@example.com", "NEEDS-ACTION")]);

    // The same mail again: done once.
    assert!(incoming::apply(&conn, &mail("From: bob@example.com\r\n", &ics, "<r1@example.com>"), &me(), 2).unwrap().is_none());
    // An older answer does not win.
    let older = reply_from(&uid, "bob@example.com", "DECLINED", "20261221T100000Z");
    let a = incoming::apply(&conn, &mail("From: bob@example.com\r\n", &older, "<r0@example.com>"), &me(), 3).unwrap().unwrap();
    assert_eq!(a.outcome, "stale");
}

#[test]
fn a_reply_from_someone_else_or_failing_dmarc_is_refused() {
    let conn = db();
    let (id, uid) = organized(&conn);
    let ics = reply_from(&uid, "bob@example.com", "DECLINED", "20261221T110000Z");
    let a = incoming::apply(&conn, &mail("From: mallory@example.net\r\n", &ics, "<m1@example.net>"), &me(), 1).unwrap().unwrap();
    assert_eq!(a.outcome, "refused_sender");
    let mut spoofed = mail("From: bob@example.com\r\n", &ics, "<m2@example.net>");
    spoofed.dmarc_failed = true;
    assert_eq!(incoming::apply(&conn, &spoofed, &me(), 2).unwrap().unwrap().outcome, "refused_sender");
    // Someone not invited answering for themselves.
    let stranger = reply_from(&uid, "frank@example.com", "ACCEPTED", "20261221T110000Z");
    let a = incoming::apply(&conn, &mail("From: frank@example.com\r\n", &stranger, "<m3@example.com>"), &me(), 3).unwrap().unwrap();
    assert_eq!(a.outcome, "refused_sender");
    assert!(own::load_master(&conn, &id).unwrap().unwrap().statuses.values().all(|s| s.partstat == "NEEDS-ACTION"));
}

#[test]
fn an_unknown_uid_or_a_new_invitation_changes_nothing() {
    let conn = db();
    let ics = reply_from("unknown@example.com", "bob@example.com", "ACCEPTED", "20261221T110000Z");
    let a = incoming::apply(&conn, &mail("From: bob@example.com\r\n", &ics, "<u1@example.com>"), &me(), 1).unwrap().unwrap();
    assert_eq!(a.outcome, "no_event");
    let invite = meeting(&[START, END, "SUMMARY:Lunch", "ORGANIZER:mailto:dave@example.org", "ATTENDEE:mailto:alice@example.com"])
        .replace("VERSION:2.0", "VERSION:2.0\r\nMETHOD:REQUEST");
    let a = incoming::apply(&conn, &mail("From: dave@example.org\r\n", &invite, "<u2@example.org>"), &me(), 2).unwrap().unwrap();
    assert_eq!(a.outcome, "no_event");
    let events: i64 = conn.query_row("SELECT COUNT(*) FROM calendar_events", [], |r| r.get(0)).unwrap();
    assert_eq!(events, 0, "never added by itself");
    // Too big: not looked at.
    let big = format!("{invite}{}", "X".repeat(MAX_INCOMING_BYTES));
    assert!(incoming::apply(&conn, &mail("From: dave@example.org\r\n", &big, "<u3@example.org>"), &me(), 3).unwrap().is_none());
}

/// An invitation from Dave the user accepted (kept as the invitation card keeps it).
fn accepted_invitation(conn: &Connection) -> String {
    let id = create(
        conn,
        ("Board meeting", "2027-02-01T09:00:00Z", "2027-02-01T10:00:00Z"),
        r#"["alice@example.com","bob@example.com"]"#.into(),
        "dave@example.org",
        "invite",
        Some("board@example.org"),
    );
    conn.execute("UPDATE calendar_events SET sequence = 1, dtstamp = '20261220T090000Z' WHERE id = ?1", [&id]).unwrap();
    id
}

fn from_dave(method: &str, seq: i64, stamp: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:board@example.org\r\nDTSTAMP:{stamp}\r\nSEQUENCE:{seq}\r\n\
         DTSTART:20270201T090000Z\r\nDTEND:20270201T100000Z\r\nSUMMARY:Board meeting\r\n{extra}ORGANIZER:mailto:dave@example.org\r\n\
         ATTENDEE:mailto:alice@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn status(conn: &Connection, id: &str) -> String {
    conn.query_row("SELECT status FROM calendar_events WHERE id = ?1", [id], |r| r.get(0)).unwrap()
}

#[test]
fn the_organizers_cancellation_of_a_meeting_the_user_attends_is_applied() {
    let conn = db();
    let id = accepted_invitation(&conn);
    let cancel = from_dave("CANCEL", 2, "20261221T090000Z", "STATUS:CANCELLED\r\n");
    // From someone else: refused.
    let a = incoming::apply(&conn, &mail("From: mallory@example.net\r\n", &cancel, "<c0@example.net>"), &me(), 1).unwrap().unwrap();
    assert_eq!(a.outcome, "refused_sender");
    assert_eq!(status(&conn, &id), "confirmed");
    // An older one: stale.
    let old = from_dave("CANCEL", 0, "20261219T090000Z", "");
    assert_eq!(incoming::apply(&conn, &mail("From: dave@example.org\r\n", &old, "<c1@example.org>"), &me(), 2).unwrap().unwrap().outcome, "stale");
    // From the organizer.
    let a = incoming::apply(&conn, &mail("From: Dave <dave@example.org>\r\n", &cancel, "<c2@example.org>"), &me(), 3).unwrap().unwrap();
    assert_eq!(a.outcome, "applied");
    assert_eq!(status(&conn, &id), "cancelled");
}

#[test]
fn the_organizers_update_moves_a_meeting_the_user_attends() {
    let conn = db();
    let id = accepted_invitation(&conn);
    let moved = from_dave("REQUEST", 2, "20261221T090000Z", "LOCATION:Room 7\r\n")
        .replace("DTSTART:20270201T090000Z", "DTSTART:20270201T130000Z")
        .replace("DTEND:20270201T100000Z", "DTEND:20270201T140000Z");
    let a = incoming::apply(&conn, &mail("From: dave@example.org\r\n", &moved, "<q1@example.org>"), &me(), 1).unwrap().unwrap();
    assert_eq!(a.outcome, "applied");
    let ev = db::calendar::get_event(&conn, &id).unwrap().unwrap();
    assert_eq!(ev.location, "Room 7");
    assert!(ev.start_time.starts_with("2027-02-01T13:00:00"), "{}", ev.start_time);
    // Another ORGANIZER in the object than the sender: refused.
    let hijack = from_dave("REQUEST", 3, "20261221T100000Z", "").replace("ORGANIZER:mailto:dave@example.org", "ORGANIZER:mailto:mallory@example.net");
    let a = incoming::apply(&conn, &mail("From: dave@example.org\r\n", &hijack, "<q2@example.org>"), &me(), 2).unwrap().unwrap();
    assert_eq!(a.outcome, "refused_sender");
}

#[test]
fn incoming_messages_for_the_users_own_meetings_are_only_replies() {
    let conn = db();
    let (id, uid) = organized(&conn);
    // A CANCEL "from a guest" of the user's own meeting changes nothing.
    let cancel = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:CANCEL\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261222T000000Z\r\nSEQUENCE:9\r\nORGANIZER:mailto:bob@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let a = incoming::apply(&conn, &mail("From: bob@example.com\r\n", &cancel, "<x1@example.com>"), &me(), 1).unwrap().unwrap();
    assert_eq!(a.outcome, "ignored");
    assert_eq!(status(&conn, &id), "confirmed");
}

// ---------------------------------------------------------------------------
// Review fixes
// ---------------------------------------------------------------------------

#[test]
fn the_sender_is_the_one_parsed_from_mailbox() {
    use incoming::from_mailbox;
    assert_eq!(from_mailbox("From: Bob <Bob@Example.com>\r\nTo: alice@example.com\r\n").as_deref(), Some("bob@example.com"));
    assert_eq!(from_mailbox("from: bob@example.com\r\n").as_deref(), Some("bob@example.com"));
    // A display name that looks like an address names nobody.
    assert_eq!(from_mailbox("From: \"bob@example.com, x\" <mallory@example.net>\r\n").as_deref(), Some("mallory@example.net"));
    assert_eq!(from_mailbox("From: \"dave@example.org,\" <mallory@example.net>\r\n").as_deref(), Some("mallory@example.net"));
    // Several mailboxes, several From headers, none: no sender.
    assert_eq!(from_mailbox("From: bob@example.com, mallory@example.net\r\n"), None);
    assert_eq!(from_mailbox("From: bob@example.com\r\nFrom: mallory@example.net\r\n"), None);
    assert_eq!(from_mailbox("Sender: bob@example.com\r\n"), None);
    assert_eq!(from_mailbox("From: undisclosed-recipients:;\r\n"), None);
}

#[test]
fn a_display_name_or_a_sender_header_never_passes_for_the_sender() {
    let conn = db();
    let (id, uid) = organized(&conn);
    let ics = reply_from(&uid, "bob@example.com", "DECLINED", "20261221T110000Z");
    let a = incoming::apply(&conn, &mail("From: \"bob@example.com, x\" <mallory@example.net>\r\n", &ics, "<f1@example.net>"), &me(), 1).unwrap().unwrap();
    assert_eq!(a.outcome, "refused_sender");
    let b = incoming::apply(&conn, &mail("From: mallory@example.net\r\nSender: bob@example.com\r\n", &ics, "<f2@example.net>"), &me(), 2).unwrap().unwrap();
    assert_eq!(b.outcome, "refused_sender", "Sender: does not count");
    let c = incoming::apply(&conn, &mail("From: bob@example.com, mallory@example.net\r\n", &ics, "<f3@example.net>"), &me(), 3).unwrap().unwrap();
    assert_eq!(c.outcome, "refused_sender");
    assert!(own::load_master(&conn, &id).unwrap().unwrap().statuses.values().all(|s| s.partstat == "NEEDS-ACTION"));
    // The organizer's cancellation of a meeting the user attends: the same.
    let inv = accepted_invitation(&conn);
    let cancel = from_dave("CANCEL", 2, "20261221T090000Z", "STATUS:CANCELLED\r\n");
    let d = incoming::apply(&conn, &mail("From: \"dave@example.org,\" <mallory@example.net>\r\n", &cancel, "<f4@example.net>"), &me(), 4).unwrap().unwrap();
    assert_eq!(d.outcome, "refused_sender");
    let e = incoming::apply(&conn, &mail("From: mallory@example.net\r\nSender: dave@example.org\r\n", &cancel, "<f5@example.net>"), &me(), 5).unwrap().unwrap();
    assert_eq!(e.outcome, "refused_sender");
    assert_eq!(status(&conn, &inv), "confirmed");
}

#[test]
fn removed_occurrences_are_not_a_significant_change() {
    let base = [START, END, "RRULE:FREQ=WEEKLY;COUNT=5", ORG, BOB];
    let a = obj(&base);
    let one_less = obj(&[START, END, "RRULE:FREQ=WEEKLY;COUNT=5", "EXDATE:20270112T090000Z", ORG, BOB]);
    assert!(!significant_change(&a, &one_less), "an occurrence removed");
    assert!(significant_change(&one_less, &a), "an occurrence back");
    let moved = obj(&["DTSTART:20270105T100000Z", "DTEND:20270105T110000Z", "RRULE:FREQ=WEEKLY;COUNT=5", "EXDATE:20270112T090000Z", ORG, BOB]);
    assert!(significant_change(&a, &moved), "removed and moved");
}

/// A weekly meeting Alice organizes with Bob and Carol, invited (SEQUENCE 0).
fn weekly(conn: &Connection) -> (String, String) {
    let ev: db::calendar::CreateEvent = serde_json::from_value(serde_json::json!({
        "title": "Weekly", "start_time": "2027-01-05T09:00:00Z", "end_time": "2027-01-05T10:00:00Z",
        "recurrence_rule": "FREQ=WEEKLY;COUNT=5", "attendees": "[\"bob@example.com\",\"carol@example.com\"]"
    }))
    .unwrap();
    let id = db::calendar::create_event_in(conn, &ev, None).unwrap().id;
    let p = own::prepare(conn, None, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    own::record_sent(conn, &p, true).unwrap();
    let uid = own::load_master(conn, &id).unwrap().unwrap().uid();
    (id, uid)
}

#[test]
fn removing_an_occurrence_keeps_the_answers_and_later_replies_current() {
    let conn = db();
    let (id, uid) = weekly(&conn);
    let ics = reply_from(&uid, "bob@example.com", "ACCEPTED", "20261221T110000Z");
    assert_eq!(incoming::apply(&conn, &mail("From: bob@example.com\r\n", &ics, "<s1@example.com>"), &me(), 1).unwrap().unwrap().outcome, "applied");
    let before = own::load_by_id(&conn, &id).unwrap();
    let occ = db::calendar::occurrence_id(&id, "2027-01-12T09:00:00Z");
    assert!(db::calendar_series::delete_scoped(&conn, &occ, db::calendar_series::Scope::This).unwrap());
    let p = own::prepare(&conn, before, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    let sent: Vec<(Method, i64)> = p.messages.iter().map(|m| (m.method, m.sequence)).collect();
    assert_eq!(sent, [(Method::Cancel, 0)], "that occurrence's cancellation alone, at the SEQUENCE the guests have");
    own::record_sent(&conn, &p, true).unwrap();
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert_eq!(ev.sequence, 0);
    assert_eq!(ev.statuses["bob@example.com"].partstat, "ACCEPTED");
    // Carol answers the invitation she has (SEQUENCE 0).
    let ics = reply_from(&uid, "carol@example.com", "ACCEPTED", "20261222T110000Z");
    let a = incoming::apply(&conn, &mail("From: carol@example.com\r\n", &ics, "<s2@example.com>"), &me(), 2).unwrap().unwrap();
    assert_eq!(a.outcome, "applied");
}

#[test]
fn a_change_not_sent_keeps_the_answers_until_the_update_goes_out() {
    let conn = db();
    let (id, uid) = weekly(&conn);
    let ics = reply_from(&uid, "bob@example.com", "ACCEPTED", "20261221T110000Z");
    assert_eq!(incoming::apply(&conn, &mail("From: bob@example.com\r\n", &ics, "<t1@example.com>"), &me(), 1).unwrap().unwrap().outcome, "applied");
    // Moved without telling the guests (quiet: prepared, nothing recorded as sent).
    let before = own::load_by_id(&conn, &id).unwrap();
    let change = db::calendar::UpdateEvent { start_time: Some("2027-01-05T11:00:00Z".into()), end_time: Some("2027-01-05T12:00:00Z".into()), ..Default::default() };
    db::calendar_series::update_scoped(&conn, &id, &change, db::calendar_series::Scope::All).unwrap();
    own::prepare(&conn, before, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert_eq!((ev.sequence, ev.statuses["bob@example.com"].partstat.as_str()), (1, "ACCEPTED"));
    // Carol answers what she has: still current.
    let ics = reply_from(&uid, "carol@example.com", "TENTATIVE", "20261222T110000Z");
    assert_eq!(incoming::apply(&conn, &mail("From: carol@example.com\r\n", &ics, "<t2@example.com>"), &me(), 2).unwrap().unwrap().outcome, "applied");
    // A later change goes out: SEQUENCE 1, both asked again.
    let before = own::load_by_id(&conn, &id).unwrap();
    db::calendar_series::update_scoped(&conn, &id, &db::calendar::UpdateEvent { title: Some("Weekly sync".into()), ..Default::default() }, db::calendar_series::Scope::All).unwrap();
    let p = own::prepare(&conn, before, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    assert_eq!((p.messages[0].method, p.messages[0].sequence), (Method::Request, 1));
    own::record_sent(&conn, &p, true).unwrap();
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert!(ev.statuses.values().all(|s| s.partstat == "NEEDS-ACTION" && s.sent == Some(1)), "{:?}", ev.statuses);
    // Now an answer to SEQUENCE 0 is old.
    let old = reply_from(&uid, "carol@example.com", "DECLINED", "20261223T110000Z");
    assert_eq!(incoming::apply(&conn, &mail("From: carol@example.com\r\n", &old, "<t3@example.com>"), &me(), 3).unwrap().unwrap().outcome, "stale");
    let new = old.replace("SEQUENCE:0", "SEQUENCE:1").replace("20261223T110000Z", "20261223T120000Z");
    assert_eq!(incoming::apply(&conn, &mail("From: carol@example.com\r\n", &new, "<t4@example.com>"), &me(), 4).unwrap().unwrap().outcome, "applied");
}

#[test]
fn nothing_marks_the_user_organizer_before_something_went_out() {
    let conn = db();
    let id = new_event(&conn, &["bob@example.com"]);
    let p = own::prepare(&conn, None, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    // Quiet (or refused): record_sent is never called.
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert!(!ev.i_organize && ev.master.organizer.is_empty());
    // Held (waiting for a sign-in): organized, no SEQUENCE noted yet.
    own::record_sent(&conn, &p, false).unwrap();
    let ev = own::load_master(&conn, &id).unwrap().unwrap();
    assert!(ev.i_organize && ev.statuses.is_empty());
}

#[test]
fn a_deleted_meetings_guests_count_against_the_limit() {
    let conn = db();
    let id = new_event(&conn, &["bob@example.com", "carol@example.com"]);
    let before = own::load_by_id(&conn, &id).unwrap();
    db::calendar::delete_event(&conn, &id).unwrap();
    let p = own::prepare(&conn, before, None, &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    assert_eq!(p.guests, 2);
}

#[test]
fn a_cancellation_goes_only_where_something_was_sent() {
    let conn = db();
    let sender = Sender { identity_id: None, email: ME.into(), name: String::new() };
    let b = obj(&[START, END, "SUMMARY:Planning", ORG, BOB]);
    let cancel = plan(Some(&b), None, &me(), now());
    assert_eq!(cancel[0].method, Method::Cancel);
    assert!(deliver::without_unsent_cancels(&conn, cancel.clone()).unwrap().is_empty(), "never invited");
    deliver::queue(&conn, &sender, &plan(None, Some(&b), &me(), now()), "ev", 1, &settings(10, 10)).unwrap();
    assert_eq!(deliver::without_unsent_cancels(&conn, cancel).unwrap().len(), 1);
}

#[test]
fn an_until_in_an_invitation_is_utc_for_a_zoned_start_and_a_date_for_a_day() {
    let conn = db();
    let ev: db::calendar::CreateEvent = serde_json::from_value(serde_json::json!({
        "title": "Daily", "start_time": "2027-01-05T09:00:00", "end_time": "2027-01-05T10:00:00",
        "recurrence_rule": "FREQ=DAILY;UNTIL=20270110T235959", "attendees": "[\"bob@example.com\"]"
    }))
    .unwrap();
    let ev = db::calendar::CreateEvent { time_zone: Some("Europe/Stockholm".into()), ..ev };
    let id = db::calendar::create_event_in(&conn, &ev, None).unwrap().id;
    let p = own::prepare(&conn, None, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    let ics = &p.messages[0].ics;
    assert!(ics.contains("DTSTART;TZID=Europe/Stockholm:20270105T090000"), "{ics}");
    assert!(ics.contains("RRULE:FREQ=DAILY;UNTIL=20270110T225959Z"), "{ics}");
    let day: db::calendar::CreateEvent = serde_json::from_value(serde_json::json!({
        "title": "Holiday", "start_time": "2027-01-05", "end_time": "2027-01-05", "all_day": true,
        "recurrence_rule": "FREQ=DAILY;UNTIL=20270110T235959", "attendees": "[\"bob@example.com\"]"
    }))
    .unwrap();
    let id = db::calendar::create_event_in(&conn, &day, None).unwrap().id;
    let p = own::prepare(&conn, None, Some(&id), &me(), (ME, &own::Authors::owner_only(ME)), now(), None).unwrap().unwrap();
    assert!(p.messages[0].ics.contains("RRULE:FREQ=DAILY;UNTIL=20270110\r\n"), "{}", p.messages[0].ics);
}

#[test]
fn a_time_that_is_not_ascii_is_shown_as_it_is() {
    assert_eq!(when_of("20261208T0é000"), "20261208T0é000");
    assert_eq!(when_of("2026120é"), "2026120é");
    assert_eq!(when_of("20261208T180000Z"), "2026-12-08 18:00 UTC");
}
