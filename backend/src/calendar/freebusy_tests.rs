use super::*;
use crate::db::calendar::{CreateEvent, create_event_in};
use crate::db::calendar_series::prepare_new_rule;
use crate::db::pool::open_test_db;

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

/// An event in calendar 1 with every detail a free/busy answer must leave out.
fn new(c: &Connection, start: &str, end: &str, all_day: bool, rule: Option<&str>, status: &str, zone: Option<&str>) -> String {
    let mut data = CreateEvent {
        title: "Secret title".into(),
        description: "secret notes".into(),
        location: "secret place".into(),
        start_time: start.into(),
        end_time: end.into(),
        all_day,
        recurrence_rule: rule.map(Into::into),
        attendees: "[\"carol@example.com\"]".into(),
        organizer: String::new(),
        status: status.into(),
        source: "manual".into(),
        source_uid: None,
        source_message_uid: None,
        source_message_folder: None,
        meeting_url: None,
        color: None,
        reminder_minutes: None,
        time_zone: zone.map(Into::into),
    };
    prepare_new_rule(&mut data).unwrap();
    create_event_in(c, &data, Some(1)).unwrap().id
}

fn set_raw(c: &Connection, id: &str, raw: &str) {
    c.execute("UPDATE calendar_events SET raw_ical = ?2 WHERE id = ?1", rusqlite::params![id, raw]).unwrap();
}

fn spans(p: &[Period]) -> Vec<(String, String, Kind)> {
    p.iter().map(|p| (ical_utc(p.start), ical_utc(p.end), p.kind)).collect()
}

fn setup() -> Connection {
    let c = open_test_db();
    db::calendar::remember_time_zone(&c, Some("Europe/Stockholm")).unwrap();
    c
}

#[test]
fn timed_events_are_busy_on_their_own_or_the_owners_clock() {
    let c = setup();
    // Floating, owner's zone (Stockholm, UTC+1 in winter).
    new(&c, "2027-01-04T09:00:00", "2027-01-04T10:00:00", false, None, "confirmed", None);
    // Floating in New York (UTC-5).
    new(&c, "2027-01-04T09:00:00", "2027-01-04T09:30:00", false, None, "confirmed", Some("America/New_York"));
    // An instant.
    new(&c, "2027-01-05T12:00:00Z", "2027-01-05T13:00:00Z", false, None, "tentative", None);
    let p = busy_in(&c, &[1], utc("2027-01-04T00:00:00Z"), utc("2027-01-06T00:00:00Z")).unwrap();
    assert_eq!(spans(&p), vec![
        ("20270104T080000Z".into(), "20270104T090000Z".into(), Kind::Busy),
        ("20270104T140000Z".into(), "20270104T143000Z".into(), Kind::Busy),
        ("20270105T120000Z".into(), "20270105T130000Z".into(), Kind::Tentative),
    ]);
    // Outside the range: nothing.
    assert!(busy_in(&c, &[1], utc("2027-01-06T00:00:00Z"), utc("2027-01-07T00:00:00Z")).unwrap().is_empty());
    // Only the calendars asked for.
    assert!(busy_in(&c, &[2], utc("2027-01-04T00:00:00Z"), utc("2027-01-06T00:00:00Z")).unwrap().is_empty());
}

#[test]
fn cancelled_and_transparent_events_are_free_and_all_day_ones_unless_opaque() {
    let c = setup();
    new(&c, "2027-01-04T09:00:00", "2027-01-04T10:00:00", false, None, "cancelled", None);
    let free = new(&c, "2027-01-04T11:00:00", "2027-01-04T12:00:00", false, None, "confirmed", None);
    set_raw(&c, &free, "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART:20270104T100000Z\r\nTRANSP:TRANSPARENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
    // A birthday: all-day without TRANSP is free.
    new(&c, "2027-01-05", "2027-01-05T23:59:59", true, None, "confirmed", None);
    // A trip written opaque by a phone: busy, midnight to midnight in Stockholm.
    let trip = new(&c, "2027-01-06", "2027-01-08", true, None, "confirmed", None);
    set_raw(&c, &trip, "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:y\r\nDTSTART;VALUE=DATE:20270106\r\nDTEND;VALUE=DATE:20270108\r\nTRANSP:OPAQUE\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
    let p = busy_in(&c, &[1], utc("2027-01-01T00:00:00Z"), utc("2027-01-31T00:00:00Z")).unwrap();
    assert_eq!(spans(&p), vec![("20270105T230000Z".into(), "20270107T230000Z".into(), Kind::Busy)]);
    assert_eq!(p[0].days, Some((NaiveDate::from_ymd_opt(2027, 1, 6).unwrap(), NaiveDate::from_ymd_opt(2027, 1, 8).unwrap())));
}

#[test]
fn repeating_events_count_per_occurrence_with_changed_ones_as_written() {
    let c = setup();
    let master = new(&c, "2027-01-04T09:00:00", "2027-01-04T09:15:00", false, Some("FREQ=DAILY;COUNT=3"), "confirmed", None);
    // The second occurrence is marked transparent by the phone that wrote the series.
    set_raw(
        &c,
        &master,
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART;TZID=Europe/Stockholm:20270104T090000\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID;TZID=Europe/Stockholm:20270105T090000\r\nDTSTART;TZID=Europe/Stockholm:20270105T090000\r\nTRANSP:TRANSPARENT\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
    );
    let p = busy_in(&c, &[1], utc("2027-01-01T00:00:00Z"), utc("2027-01-31T00:00:00Z")).unwrap();
    assert_eq!(spans(&p), vec![
        ("20270104T080000Z".into(), "20270104T081500Z".into(), Kind::Busy),
        ("20270106T080000Z".into(), "20270106T081500Z".into(), Kind::Busy),
    ]);
}

#[test]
fn back_to_back_and_overlapping_periods_merge_by_kind() {
    let c = setup();
    new(&c, "2027-01-04T09:00:00Z", "2027-01-04T10:00:00Z", false, None, "confirmed", None);
    new(&c, "2027-01-04T10:00:00Z", "2027-01-04T11:00:00Z", false, None, "confirmed", None);
    new(&c, "2027-01-04T10:30:00Z", "2027-01-04T10:45:00Z", false, None, "confirmed", None);
    new(&c, "2027-01-04T10:30:00Z", "2027-01-04T12:00:00Z", false, None, "tentative", None);
    let p = busy_in(&c, &[1], utc("2027-01-04T00:00:00Z"), utc("2027-01-05T00:00:00Z")).unwrap();
    assert_eq!(spans(&p), vec![
        ("20270104T090000Z".into(), "20270104T110000Z".into(), Kind::Busy),
        ("20270104T103000Z".into(), "20270104T120000Z".into(), Kind::Tentative),
    ]);
}

#[test]
fn vfreebusy_cuts_to_the_range_and_names_tentative_time() {
    let p = vec![
        Period { start: utc("2027-01-03T23:00:00Z"), end: utc("2027-01-04T01:00:00Z"), kind: Kind::Busy, days: None },
        Period { start: utc("2027-01-04T10:00:00Z"), end: utc("2027-01-04T11:00:00Z"), kind: Kind::Tentative, days: None },
        Period { start: utc("2027-01-06T10:00:00Z"), end: utc("2027-01-06T11:00:00Z"), kind: Kind::Busy, days: None },
    ];
    let text = vfreebusy(&p, utc("2027-01-04T00:00:00Z"), utc("2027-01-05T00:00:00Z"), Some("REPLY"), &["UID:q".to_string()]);
    assert!(text.starts_with("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Rave//EN\r\nMETHOD:REPLY\r\nBEGIN:VFREEBUSY\r\n"), "{text}");
    assert!(text.contains("\r\nDTSTART:20270104T000000Z\r\nDTEND:20270105T000000Z\r\nUID:q\r\n"));
    assert!(text.contains("\r\nFREEBUSY:20270104T000000Z/20270104T010000Z\r\n"));
    assert!(text.contains("\r\nFREEBUSY;FBTYPE=BUSY-TENTATIVE:20270104T100000Z/20270104T110000Z\r\n"));
    assert!(!text.contains("20270106"));
    assert!(text.ends_with("END:VFREEBUSY\r\nEND:VCALENDAR\r\n"));
    assert_eq!(clamp_range(utc("2027-01-01T00:00:00Z"), utc("2030-01-01T00:00:00Z")).unwrap().1, utc("2028-01-02T00:00:00Z"));
    assert_eq!(clamp_range(utc("2027-01-02T00:00:00Z"), utc("2027-01-01T00:00:00Z")), None);
}
