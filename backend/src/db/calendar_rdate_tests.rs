//! RDATE occurrences of events a CalDAV app stored in Rave's own calendars
//! (kept in `raw_ical`): the listing, single occurrences, reminders,
//! free/busy and deleting occurrences.

use super::*;
use crate::caldav_server::{ical_map, store};
use crate::db::calendar_series::{delete_scoped, update_scoped, Scope};
use crate::db::pool::open_test_db;

/// Store an object as a CalDAV client's PUT does; the master's id.
fn put(conn: &Connection, body: &str) -> String {
    let (_, p) = ical_map::project(body).unwrap();
    let name = format!("{}.ics", p.uid);
    store::put(conn, 1, None, &name, &p, body, "alice@example.com").unwrap()
}

fn object(vevents: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\n{vevents}END:VCALENDAR\r\n")
}

fn vevent(lines: &str) -> String {
    format!("BEGIN:VEVENT\r\nUID:r@example.com\r\nDTSTAMP:20270101T000000Z\r\nSUMMARY:Clinic\r\n{lines}END:VEVENT\r\n")
}

/// (start, end) of what the listing shows in March 2027.
fn spans(conn: &Connection) -> Vec<(String, String)> {
    spans_in(conn, "2027-03-01T00:00:00", "2027-03-31T23:59:59")
}

fn spans_in(conn: &Connection, from: &str, to: &str) -> Vec<(String, String)> {
    list_events(conn, from, to).unwrap().into_iter().map(|e| (e.start_time, e.end_time)).collect()
}

fn span(s: &str, e: &str) -> (String, String) {
    (s.to_string(), e.to_string())
}

#[test]
fn rdates_alone_make_a_series() {
    let conn = open_test_db();
    let id = put(
        &conn,
        &object(&vevent(
            "DTSTART;TZID=Europe/Stockholm:20270301T090000\r\nDTEND;TZID=Europe/Stockholm:20270301T100000\r\n\
             RDATE;TZID=Europe/Stockholm:20270305T140000,20270310T090000\r\n",
        )),
    );
    assert_eq!(
        spans(&conn),
        [
            span("2027-03-01T09:00:00", "2027-03-01T10:00:00"),
            span("2027-03-05T14:00:00", "2027-03-05T15:00:00"),
            span("2027-03-10T09:00:00", "2027-03-10T10:00:00"),
        ]
    );
    // Each one is an occurrence of the series, found by its id.
    let listed = list_events(&conn, "2027-03-01T00:00:00", "2027-03-31T23:59:59").unwrap();
    for e in &listed {
        assert_eq!(e.series_id.as_deref(), Some(id.as_str()));
        assert_eq!(e.id, occurrence_id(&id, e.recurrence_id.as_deref().unwrap()));
    }
    let one = get_event(&conn, &occurrence_id(&id, "2027-03-05T14:00:00")).unwrap().expect("an RDATE occurrence");
    assert_eq!((one.start_time.as_str(), one.end_time.as_str()), ("2027-03-05T14:00:00", "2027-03-05T15:00:00"));
    assert!(get_event(&conn, &occurrence_id(&id, "2027-03-06T14:00:00")).unwrap().is_none());
    // A window after the first occurrence still finds the later ones.
    assert_eq!(spans_in(&conn, "2027-03-08T00:00:00", "2027-03-12T00:00:00"), [span("2027-03-10T09:00:00", "2027-03-10T10:00:00")]);
}

#[test]
fn rdates_add_to_the_rule_once_each() {
    let conn = open_test_db();
    put(
        &conn,
        &object(&vevent(
            "DTSTART;TZID=Europe/Stockholm:20270301T090000\r\nDURATION:PT30M\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\n\
             RDATE;TZID=Europe/Stockholm:20270308T090000\r\nRDATE;TZID=Europe/Stockholm:20270311T120000\r\n",
        )),
    );
    assert_eq!(
        spans(&conn),
        [
            span("2027-03-01T09:00:00", "2027-03-01T09:30:00"),
            // The rule's and an RDATE's: one occurrence.
            span("2027-03-08T09:00:00", "2027-03-08T09:30:00"),
            span("2027-03-11T12:00:00", "2027-03-11T12:30:00"),
            span("2027-03-15T09:00:00", "2027-03-15T09:30:00"),
        ]
    );
}

#[test]
fn exdates_remove_rdates_and_rule_occurrences() {
    let conn = open_test_db();
    put(
        &conn,
        &object(&vevent(
            "DTSTART;TZID=Europe/Stockholm:20270301T090000\r\nDURATION:PT1H\r\nRRULE:FREQ=WEEKLY;COUNT=2\r\n\
             RDATE;TZID=Europe/Stockholm:20270305T090000,20270312T090000\r\n\
             EXDATE;TZID=Europe/Stockholm:20270305T090000\r\nEXDATE;TZID=Europe/Stockholm:20270308T090000\r\n",
        )),
    );
    assert_eq!(spans(&conn), [span("2027-03-01T09:00:00", "2027-03-01T10:00:00"), span("2027-03-12T09:00:00", "2027-03-12T10:00:00")]);
}

#[test]
fn periods_give_their_occurrence_its_own_length() {
    let conn = open_test_db();
    put(
        &conn,
        &object(&vevent(
            "DTSTART:20270301T090000Z\r\nDURATION:PT1H\r\n\
             RDATE;VALUE=PERIOD:20270305T130000Z/20270305T153000Z,20270306T080000Z/PT30M\r\n",
        )),
    );
    assert_eq!(
        spans(&conn),
        [
            span("2027-03-01T09:00:00Z", "2027-03-01T10:00:00Z"),
            span("2027-03-05T13:00:00Z", "2027-03-05T15:30:00Z"),
            span("2027-03-06T08:00:00Z", "2027-03-06T08:30:00Z"),
        ]
    );
}

#[test]
fn rdates_in_other_zones_land_on_the_series_clock() {
    let conn = open_test_db();
    put(
        &conn,
        &object(&vevent(
            "DTSTART;TZID=Europe/Stockholm:20270301T090000\r\nDURATION:PT1H\r\n\
             RDATE:20270305T080000Z\r\nRDATE;TZID=America/New_York:20270309T030000\r\nRDATE;TZID=W. Europe Standard Time:20270312T090000\r\n",
        )),
    );
    // 08:00Z and 03:00 New York (08:00Z) are 09:00 in Stockholm in March.
    assert_eq!(
        spans(&conn),
        [
            span("2027-03-01T09:00:00", "2027-03-01T10:00:00"),
            span("2027-03-05T09:00:00", "2027-03-05T10:00:00"),
            span("2027-03-09T09:00:00", "2027-03-09T10:00:00"),
            span("2027-03-12T09:00:00", "2027-03-12T10:00:00"),
        ]
    );
}

#[test]
fn all_day_rdates() {
    let conn = open_test_db();
    put(
        &conn,
        &object(&vevent("DTSTART;VALUE=DATE:20270301\r\nDTEND;VALUE=DATE:20270302\r\nRDATE;VALUE=DATE:20270310,20270320\r\n")),
    );
    let listed = list_events(&conn, "2027-03-01T00:00:00", "2027-03-31T23:59:59").unwrap();
    assert!(listed.iter().all(|e| e.all_day));
    assert_eq!(
        spans(&conn),
        [
            span("2027-03-01T00:00:00", "2027-03-01T23:59:59"),
            span("2027-03-10T00:00:00", "2027-03-10T23:59:59"),
            span("2027-03-20T00:00:00", "2027-03-20T23:59:59"),
        ]
    );
}

#[test]
fn a_changed_rdate_occurrence_shows_as_changed() {
    let conn = open_test_db();
    put(
        &conn,
        &object(&format!(
            "{}{}",
            vevent("DTSTART;TZID=Europe/Stockholm:20270301T090000\r\nDURATION:PT1H\r\nRDATE;TZID=Europe/Stockholm:20270305T140000\r\n"),
            "BEGIN:VEVENT\r\nUID:r@example.com\r\nDTSTAMP:20270101T000000Z\r\nRECURRENCE-ID;TZID=Europe/Stockholm:20270305T140000\r\n\
             DTSTART;TZID=Europe/Stockholm:20270305T160000\r\nDTEND;TZID=Europe/Stockholm:20270305T170000\r\nSUMMARY:Clinic (late)\r\nEND:VEVENT\r\n",
        )),
    );
    let listed: Vec<(String, String)> =
        list_events(&conn, "2027-03-01T00:00:00", "2027-03-31T23:59:59").unwrap().into_iter().map(|e| (e.start_time, e.title)).collect();
    assert_eq!(listed, [("2027-03-01T09:00:00".to_string(), "Clinic".to_string()), ("2027-03-05T16:00:00".to_string(), "Clinic (late)".to_string())]);
}

#[test]
fn a_web_change_to_the_repetition_drops_the_rdates() {
    // As the object served to CalDAV apps does (the RRULE replaces RDATEs).
    let conn = open_test_db();
    let id = put(
        &conn,
        &object(&vevent("DTSTART:20270301T090000Z\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY;COUNT=2\r\nRDATE:20270310T090000Z\r\n")),
    );
    assert_eq!(spans(&conn).len(), 3);
    let change = UpdateEvent { recurrence_rule: Some("FREQ=DAILY;COUNT=3".into()), ..Default::default() };
    update_scoped(&conn, &id, &change, Scope::All).unwrap().unwrap();
    assert_eq!(spans(&conn).iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), ["2027-03-01T09:00:00Z", "2027-03-02T09:00:00Z", "2027-03-03T09:00:00Z"]);
    // A change that keeps the repetition keeps them.
    let id = put(
        &conn,
        &object(&vevent("DTSTART:20270401T090000Z\r\nDURATION:PT1H\r\nRDATE:20270410T090000Z\r\n").replace("r@example.com", "s@example.com")),
    );
    let retitled = UpdateEvent { title: Some("Clinic 2".into()), ..Default::default() };
    update_scoped(&conn, &occurrence_id(&id, "2027-04-10T09:00:00Z"), &retitled, Scope::All).unwrap().unwrap();
    let april: Vec<(String, String)> =
        list_events(&conn, "2027-04-01T00:00:00", "2027-04-30T00:00:00").unwrap().into_iter().map(|e| (e.start_time, e.title)).collect();
    assert_eq!(april, [("2027-04-01T09:00:00Z".to_string(), "Clinic 2".to_string()), ("2027-04-10T09:00:00Z".to_string(), "Clinic 2".to_string())]);
}

#[test]
fn rdate_occurrences_are_deleted_one_by_one_or_from_one_on() {
    let conn = open_test_db();
    let id = put(
        &conn,
        &object(&vevent("DTSTART:20270301T090000Z\r\nDURATION:PT1H\r\nRDATE:20270305T090000Z,20270310T090000Z,20270315T090000Z\r\n")),
    );
    assert!(delete_scoped(&conn, &occurrence_id(&id, "2027-03-05T09:00:00Z"), Scope::This).unwrap());
    assert_eq!(spans(&conn).iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), ["2027-03-01T09:00:00Z", "2027-03-10T09:00:00Z", "2027-03-15T09:00:00Z"]);
    assert!(delete_scoped(&conn, &occurrence_id(&id, "2027-03-10T09:00:00Z"), Scope::Following).unwrap());
    assert_eq!(spans(&conn).iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), ["2027-03-01T09:00:00Z"]);
    assert!(get_row(&conn, &id).unwrap().is_some(), "the series stays");
}

#[test]
fn rdate_occurrences_remind_and_count_as_busy() {
    let conn = open_test_db();
    let id = put(
        &conn,
        &object(&vevent(
            "DTSTART:20270301T090000Z\r\nDURATION:PT1H\r\nRDATE;VALUE=PERIOD:20270305T130000Z/PT2H\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\n",
        )),
    );
    let ts = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp();
    let due = crate::calendar::reminders::due_local_reminders(&conn, ts("2027-03-05T12:49:00Z"), ts("2027-03-05T12:50:00Z")).unwrap();
    assert_eq!(due.len(), 1, "{due:?}");
    assert_eq!((due[0].id.as_str(), due[0].start.as_str()), (occurrence_id(&id, "2027-03-05T13:00:00Z").as_str(), "2027-03-05T13:00:00Z"));

    let utc = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&chrono::Utc);
    let busy = crate::calendar::freebusy::busy_in(&conn, &[1], utc("2027-03-05T00:00:00Z"), utc("2027-03-06T00:00:00Z")).unwrap();
    assert_eq!(busy.iter().map(|p| (p.start, p.end)).collect::<Vec<_>>(), [(utc("2027-03-05T13:00:00Z"), utc("2027-03-05T15:00:00Z"))]);
}
