//! Held invitations: coalescing, release within the limits, expiry, revoked
//! shares, and the notice.

use std::collections::HashMap;

use chrono::{TimeZone, Utc};
use rusqlite::Connection;

use super::*;
use crate::calendar::scheduling::{plan, Object, Settings};

const ME: &str = "alice@example.com";

fn db() -> Connection {
    db::pool::open_test_db()
}

fn t0() -> i64 {
    Utc.with_ymd_and_hms(2026, 12, 21, 10, 0, 0).unwrap().timestamp()
}

fn sender() -> Sender {
    Sender { identity_id: None, email: ME.into(), name: String::new() }
}

fn settings(per_hour: i64, per_day: i64) -> Settings {
    Settings { per_hour, per_day, trusted_authserv_ids: Vec::new() }
}

/// The meeting `m@example.com` with these guests and SUMMARY, at SEQUENCE `seq`.
fn object(uid: &str, summary: &str, seq: i64, guests: &[&str]) -> Object {
    let mut s = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261220T090000Z\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\nSEQUENCE:{seq}\r\nSUMMARY:{summary}\r\nORGANIZER:mailto:{ME}\r\n"
    );
    for g in guests {
        s.push_str(&format!("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:{g}\r\n"));
    }
    s.push_str("END:VEVENT\r\nEND:VCALENDAR\r\n");
    Object::parse(&s, None).unwrap()
}

fn change(before: Option<&Object>, after: Option<&Object>) -> Vec<Message> {
    plan(before, after, &[ME.to_string()], Utc::now())
}

/// The log's outgoing rows: (method, recipients, outcome).
fn log(conn: &Connection) -> Vec<(String, i64, String)> {
    conn.prepare("SELECT method, recipients, outcome FROM itip_log WHERE direction = 'out' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The outbox: (state, recipients, has a calendar part with this SEQUENCE).
fn outbox(conn: &Connection) -> Vec<(String, Vec<String>, String)> {
    conn.prepare("SELECT state, to_addrs, calendar FROM outbox ORDER BY created_at, rowid")
        .unwrap()
        .query_map([], |r| {
            let to: String = r.get(1)?;
            Ok((r.get(0)?, serde_json::from_str(&to).unwrap(), r.get::<_, String>(2)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn none() -> HashMap<i64, Access> {
    HashMap::new()
}

#[test]
fn held_messages_wait_unseen_with_their_whole_payload_and_count_against_no_limit() {
    let conn = db();
    let new = object("m@example.com", "Planning", 0, &["bob@example.com", "carol@example.com"]);
    assert_eq!(hold(&conn, &sender(), &change(None, Some(&new)), "ev1", t0(), None).unwrap(), 2);
    assert_eq!(log(&conn), [("REQUEST".to_string(), 2, "held".to_string())]);
    let o = outbox(&conn);
    assert_eq!((o[0].0.as_str(), o[0].1.clone()), ("held", vec!["bob@example.com".to_string(), "carol@example.com".to_string()]));
    assert!(o[0].2.contains("METHOD:REQUEST") && o[0].2.contains("SEQUENCE:0"), "{}", o[0].2);
    // Neither the worker nor the Outbox list sees it; the limits do not count it.
    assert!(db::outbox::list_due(&conn, "2099-01-01T00:00:00Z").unwrap().is_empty());
    assert!(db::outbox::list_visible(&conn).unwrap().is_empty());
    assert_eq!(deliver::sent_since(&conn, 0).unwrap(), 0);
    assert_eq!(waiting(&conn).unwrap(), 2);
}

#[test]
fn release_puts_them_in_the_outbox_due_now_and_counts_them_from_then() {
    let conn = db();
    let new = object("m@example.com", "Planning", 0, &["bob@example.com"]);
    hold(&conn, &sender(), &change(None, Some(&new)), "ev1", t0(), None).unwrap();
    // Without a login: nothing goes, it keeps waiting.
    let r = release(&conn, t0() + 60, &settings(200, 1000), false, &none()).unwrap();
    assert_eq!((r.released.len(), r.waiting), (0, 1));
    assert!(r.statuses.is_empty(), "still pending");
    let r = release(&conn, t0() + 120, &settings(200, 1000), true, &none()).unwrap();
    assert_eq!(r.released.len(), 1);
    assert_eq!(r.statuses.get("ev1"), Some(&SENT));
    assert_eq!(r.sent[0].title, "Planning");
    assert_eq!(log(&conn)[0].2, "released");
    let due = db::outbox::list_due(&conn, "2099-01-01T00:00:00Z").unwrap();
    assert_eq!(due.len(), 1);
    assert!(due[0].calendar.as_deref().unwrap().contains("METHOD:REQUEST"));
    assert_eq!(deliver::sent_since(&conn, t0() + 100).unwrap(), 1, "counted at the time of release");
    // A second round finds nothing.
    assert!(release(&conn, t0() + 180, &settings(200, 1000), true, &none()).unwrap().released.is_empty());
}

#[test]
fn several_changes_while_waiting_send_only_the_latest_state_per_guest() {
    let conn = db();
    let v0 = object("m@example.com", "Planning", 0, &["bob@example.com", "carol@example.com"]);
    let v1 = object("m@example.com", "Planning (agenda)", 0, &["bob@example.com", "carol@example.com"]);
    let v2 = object("m@example.com", "Planning (agenda)", 1, &["bob@example.com", "carol@example.com", "dave@example.com"]);
    let v2 = Object::parse(&v2.ical.text().replace("DTSTART:20270105T090000Z", "DTSTART:20270105T100000Z"), None).unwrap();
    hold(&conn, &sender(), &change(None, Some(&v0)), "ev1", t0(), None).unwrap();
    hold(&conn, &sender(), &change(Some(&v0), Some(&v1)), "ev1", t0() + 10, None).unwrap();
    hold(&conn, &sender(), &change(Some(&v1), Some(&v2)), "ev1", t0() + 20, None).unwrap();
    assert_eq!(
        log(&conn),
        [
            ("REQUEST".to_string(), 2, "superseded".to_string()),
            ("REQUEST".to_string(), 2, "superseded".to_string()),
            ("REQUEST".to_string(), 3, "held".to_string()),
        ]
    );
    let o = outbox(&conn);
    assert_eq!(o.len(), 1, "superseded entries are gone");
    assert!(o[0].2.contains("SEQUENCE:1") && o[0].2.contains("DTSTART:20270105T100000Z"), "{}", o[0].2);
    // A guest removed meanwhile: out of the older message, and (the event was
    // sent before) told it is off.
    let r = release(&conn, t0() + 30, &settings(200, 1000), true, &none()).unwrap();
    assert_eq!(r.sent.iter().map(|i| i.guests).sum::<usize>(), 3);
    let v3 = object("m@example.com", "Planning (agenda)", 1, &["bob@example.com", "carol@example.com"]);
    let v4 = object("m@example.com", "Planning (new agenda)", 1, &["bob@example.com", "carol@example.com"]);
    hold(&conn, &sender(), &change(Some(&v2), Some(&v3)), "ev1", t0() + 40, None).unwrap();
    hold(&conn, &sender(), &change(Some(&v3), Some(&v4)), "ev1", t0() + 50, None).unwrap();
    let held: Vec<_> = log(&conn).into_iter().filter(|r| r.2 == "held").collect();
    assert_eq!(held, [("CANCEL".to_string(), 1, "held".to_string()), ("REQUEST".to_string(), 2, "held".to_string())]);
}

#[test]
fn a_meeting_made_and_deleted_while_waiting_sends_nothing() {
    let conn = db();
    let new = object("m@example.com", "Planning", 0, &["bob@example.com", "carol@example.com"]);
    hold(&conn, &sender(), &change(None, Some(&new)), "ev1", t0(), None).unwrap();
    assert_eq!(hold(&conn, &sender(), &change(Some(&new), None), "ev1", t0() + 10, None).unwrap(), 0);
    assert_eq!(log(&conn), [("REQUEST".to_string(), 2, "superseded".to_string())]);
    assert!(outbox(&conn).is_empty());
    assert_eq!(waiting(&conn).unwrap(), 0);
    // A guest removed before anything went: nothing for them either.
    let other = object("o@example.com", "Other", 0, &["bob@example.com", "carol@example.com"]);
    let fewer = object("o@example.com", "Other", 0, &["bob@example.com"]);
    hold(&conn, &sender(), &change(None, Some(&other)), "ev2", t0(), None).unwrap();
    hold(&conn, &sender(), &change(Some(&other), Some(&fewer)), "ev2", t0() + 10, None).unwrap();
    let o = outbox(&conn);
    assert_eq!(o.len(), 1);
    assert_eq!(o[0].1, ["bob@example.com"]);
}

#[test]
fn a_meeting_sent_before_and_deleted_while_waiting_is_cancelled() {
    let conn = db();
    let new = object("m@example.com", "Planning", 0, &["bob@example.com"]);
    deliver::queue(&conn, &sender(), &change(None, Some(&new)), "ev1", t0(), &settings(200, 1000)).unwrap();
    hold(&conn, &sender(), &change(Some(&new), None), "ev1", t0() + 10, None).unwrap();
    assert_eq!(log(&conn)[1], ("CANCEL".to_string(), 1, "held".to_string()));
    assert!(outbox(&conn)[1].2.contains("SEQUENCE:1"), "a cancellation raises SEQUENCE");
}

#[test]
fn the_limits_hold_at_delivery_and_the_rest_waits_in_order() {
    let conn = db();
    for (i, g) in [["a@example.com", "b@example.com"], ["c@example.com", "d@example.com"]].iter().enumerate() {
        let o = object(&format!("m{i}@example.com"), "Planning", 0, g);
        hold(&conn, &sender(), &change(None, Some(&o)), &format!("ev{i}"), t0(), None).unwrap();
    }
    let r = release(&conn, t0() + 60, &settings(3, 10), true, &none()).unwrap();
    assert_eq!((r.released.len(), r.waiting), (1, 2));
    assert_eq!(r.statuses.get("ev0"), Some(&SENT));
    assert!(!r.statuses.contains_key("ev1"), "still pending");
    // An hour later it fits.
    let r = release(&conn, t0() + 3700, &settings(3, 10), true, &none()).unwrap();
    assert_eq!((r.released.len(), r.waiting), (1, 0));
}

#[test]
fn held_messages_expire_after_fourteen_days() {
    let conn = db();
    let new = object("m@example.com", "Planning", 0, &["bob@example.com"]);
    hold(&conn, &sender(), &change(None, Some(&new)), "ev1", t0(), None).unwrap();
    let r = release(&conn, t0() + EXPIRY_SECS - 1, &settings(200, 1000), false, &none()).unwrap();
    assert!(r.expired.is_empty());
    let late = t0() + EXPIRY_SECS + 1;
    let r = release(&conn, late, &settings(200, 1000), false, &none()).unwrap();
    assert_eq!(r.expired.len(), 1);
    assert_eq!(r.statuses.get("ev1"), Some(&NOT_SENT));
    assert_eq!(log(&conn)[0].2, "expired");
    assert!(outbox(&conn).is_empty());
    assert_eq!(notice(&conn, late + 5).unwrap(), Notice { waiting: 0, sent: 0, expired: 1, at: late });
}

#[test]
fn a_shared_calendars_meeting_goes_only_while_the_share_allows_it() {
    let conn = db();
    let a = object("a@example.com", "A", 0, &["bob@example.com"]);
    let b = object("b@example.com", "B", 0, &["carol@example.com"]);
    let c = object("c@example.com", "C", 0, &["dave@example.com"]);
    hold(&conn, &sender(), &change(None, Some(&a)), "share:s1:e1", t0(), None).unwrap();
    hold(&conn, &sender(), &change(None, Some(&b)), "share:s1:e2", t0(), None).unwrap();
    hold(&conn, &sender(), &change(None, Some(&c)), "share:s2:e3", t0(), None).unwrap();
    let ids: Vec<i64> = conn.prepare("SELECT id FROM itip_log ORDER BY id").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    // e1 allowed, e2 revoked, e3 not checked (waits).
    let access = HashMap::from([(ids[0], Access::Allowed), (ids[1], Access::Revoked)]);
    let r = release(&conn, t0() + 60, &settings(200, 1000), true, &access).unwrap();
    assert_eq!((r.released.len(), r.dropped.len(), r.waiting), (1, 1, 1));
    assert_eq!(r.statuses.get("share:s1:e1"), Some(&SENT));
    assert_eq!(r.statuses.get("share:s1:e2"), Some(&NO_PRIVILEGE));
    assert_eq!(log(&conn).iter().map(|r| r.2.as_str()).collect::<Vec<_>>(), ["released", "dropped", "held"]);
}

#[test]
fn the_notice_tells_what_went_and_what_waits() {
    let conn = db();
    for (i, g) in ["a@example.com", "b@example.com"].iter().enumerate() {
        let o = object(&format!("m{i}@example.com"), "Planning", 0, &[g]);
        hold(&conn, &sender(), &change(None, Some(&o)), &format!("ev{i}"), t0(), None).unwrap();
    }
    assert_eq!(notice(&conn, t0()).unwrap(), Notice { waiting: 2, sent: 0, expired: 0, at: 0 });
    release(&conn, t0() + 60, &settings(1, 10), true, &none()).unwrap();
    assert_eq!(notice(&conn, t0() + 61).unwrap(), Notice { waiting: 1, sent: 1, expired: 0, at: t0() + 60 });
    assert_eq!(notice(&conn, t0() + 60 + NOTICE_SECS + 1).unwrap().sent, 0, "told within the hour only");
}

#[test]
fn an_entry_gone_from_the_outbox_is_not_sent() {
    let conn = db();
    let new = object("m@example.com", "Planning", 0, &["bob@example.com"]);
    hold(&conn, &sender(), &change(None, Some(&new)), "ev1", t0(), None).unwrap();
    conn.execute("DELETE FROM outbox", []).unwrap();
    let r = release(&conn, t0() + 60, &settings(200, 1000), true, &none()).unwrap();
    assert!(r.released.is_empty());
    assert_eq!(r.statuses.get("ev1"), Some(&NOT_SENT));
    assert_eq!(log(&conn)[0].2, "failed");
}

/// What one change holds, with the event as it is now ([`hold`]'s `current`).
fn hold_change(conn: &Connection, before: Option<&Object>, after: Option<&Object>, at: i64) -> usize {
    let current = after.and_then(|a| crate::calendar::scheduling::current_request(a, &[ME.to_string()], Utc::now()));
    hold(conn, &sender(), &change(before, after), "ev1", at, current.as_ref()).unwrap()
}

#[test]
fn a_held_invitation_follows_later_changes_of_the_event() {
    let conn = db();
    let v0 = object("m@example.com", "Planning", 0, &["bob@example.com", "carol@example.com"]);
    hold_change(&conn, None, Some(&v0), t0());
    // Carol is taken off, then Dave added: the invitation still held is the event as it is now.
    let v1 = object("m@example.com", "Planning", 0, &["bob@example.com"]);
    hold_change(&conn, Some(&v0), Some(&v1), t0() + 10);
    let v2 = object("m@example.com", "Planning", 0, &["bob@example.com", "dave@example.com"]);
    hold_change(&conn, Some(&v1), Some(&v2), t0() + 20);
    let o = outbox(&conn);
    assert_eq!(o.len(), 2, "{o:?}");
    assert_eq!(o[0].1, ["bob@example.com"]);
    assert_eq!(o[1].1, ["dave@example.com"]);
    for (_, _, ics) in &o {
        assert!(ics.contains("mailto:dave@example.com") && !ics.contains("carol@example.com"), "{ics}");
    }
    assert_eq!(log(&conn).iter().filter(|l| l.2 == "held").count(), 2, "nothing for Carol: she was never told");

    // An occurrence removed from a series whose invitation waits: the invitation says so, no cancellation.
    let conn = db();
    let series = |exdate: Option<&str>| {
        let mut s = String::from(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s@example.com\r\nDTSTAMP:20261220T090000Z\r\nDTSTART:20270105T090000Z\r\nDTEND:20270105T100000Z\r\nRRULE:FREQ=WEEKLY;COUNT=5\r\n",
        );
        if let Some(x) = exdate {
            s.push_str(&format!("EXDATE:{x}\r\n"));
        }
        s.push_str(&format!("SUMMARY:Weekly\r\nORGANIZER:mailto:{ME}\r\nATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:bob@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"));
        Object::parse(&s, None).unwrap()
    };
    let (a, b) = (series(None), series(Some("20270112T090000Z")));
    let current = |o: &Object| crate::calendar::scheduling::current_request(o, &[ME.to_string()], Utc::now());
    hold(&conn, &sender(), &change(None, Some(&a)), "s1", t0(), current(&a).as_ref()).unwrap();
    hold(&conn, &sender(), &change(Some(&a), Some(&b)), "s1", t0() + 10, current(&b).as_ref()).unwrap();
    let o = outbox(&conn);
    assert_eq!(o.len(), 1, "{o:?}");
    assert!(o[0].2.contains("EXDATE:20270112T090000Z") && o[0].2.contains("METHOD:REQUEST"), "{}", o[0].2);
}
