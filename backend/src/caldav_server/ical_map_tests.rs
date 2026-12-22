use super::*;

fn row(id: &str, uid: &str, f: &Fields, rid: Option<&str>) -> CalendarEvent {
    CalendarEvent {
        id: id.into(),
        title: f.title.clone(),
        description: f.description.clone(),
        location: f.location.clone(),
        start_time: f.start.clone(),
        end_time: f.end.clone(),
        all_day: f.all_day,
        recurrence_rule: f.rule.clone(),
        attendees: serde_json::to_string(&f.attendees).unwrap(),
        organizer: f.organizer.clone(),
        status: f.status.clone(),
        source: "manual".into(),
        source_uid: None,
        source_message_uid: None,
        source_message_folder: None,
        meeting_url: f.url.clone(),
        color: None,
        reminder_minutes: f.reminder,
        time_zone: f.time_zone.clone(),
        created_at: "2026-12-01T10:00:00Z".into(),
        updated_at: "2026-12-01T10:00:00Z".into(),
        series_id: rid.map(|_| "m".to_string()),
        recurrence_id: rid.map(str::to_string),
        guest_copy: false,
        exdates: (!f.exdates.is_empty()).then(|| serde_json::to_string(&f.exdates).unwrap()),
        my_response: None,
        calendar_id: Some(1),
        uid: Some(uid.into()),
        calendars: vec![],
        created_by: None,
        updated_by: None,
        shared: None,
        guests: vec![],
    }
}

fn rows_of(p: &Projected) -> (CalendarEvent, Vec<CalendarEvent>) {
    let master = row("m", &p.uid, &p.master, None);
    let overrides = p.overrides.iter().map(|(rid, f)| row(&format!("m_{rid}"), &p.uid, f, Some(rid))).collect();
    (master, overrides)
}

/// What an iPhone sends: a zoned weekly meeting with an exception, a moved
/// occurrence, two alarms, X- properties and categories.
const PHONE: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//Apple Inc.//iPhone OS 18.2//EN\r\n\
CALSCALE:GREGORIAN\r\n\
BEGIN:VTIMEZONE\r\n\
TZID:Europe/Stockholm\r\n\
BEGIN:STANDARD\r\n\
DTSTART:19701025T030000\r\n\
TZOFFSETFROM:+0200\r\n\
TZOFFSETTO:+0100\r\n\
RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\n\
END:STANDARD\r\n\
BEGIN:DAYLIGHT\r\n\
DTSTART:19700329T020000\r\n\
TZOFFSETFROM:+0100\r\n\
TZOFFSETTO:+0200\r\n\
RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\n\
END:DAYLIGHT\r\n\
END:VTIMEZONE\r\n\
BEGIN:VEVENT\r\n\
UID:4F1C2D7E-0000-4000-8000-000000000001\r\n\
DTSTAMP:20261201T100000Z\r\n\
DTSTART;TZID=Europe/Stockholm:20270104T090000\r\n\
DTEND;TZID=Europe/Stockholm:20270104T093000\r\n\
SUMMARY:Standup\\, team\r\n\
LOCATION:Room 4\r\n\
CATEGORIES:Work\r\n\
X-APPLE-TRAVEL-ADVISORY-BEHAVIOR:AUTOMATIC\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO\r\n\
EXDATE;TZID=Europe/Stockholm:20270111T090000\r\n\
BEGIN:VALARM\r\n\
ACTION:DISPLAY\r\n\
DESCRIPTION:Reminder\r\n\
TRIGGER:-PT10M\r\n\
X-WR-ALARMUID:A1\r\n\
END:VALARM\r\n\
BEGIN:VALARM\r\n\
ACTION:AUDIO\r\n\
TRIGGER:-PT1H\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
BEGIN:VEVENT\r\n\
UID:4F1C2D7E-0000-4000-8000-000000000001\r\n\
DTSTAMP:20261201T100000Z\r\n\
RECURRENCE-ID;TZID=Europe/Stockholm:20270118T090000\r\n\
DTSTART;TZID=Europe/Stockholm:20270118T100000\r\n\
DTEND;TZID=Europe/Stockholm:20270118T103000\r\n\
SUMMARY:Standup (late)\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

#[test]
fn a_phone_object_is_projected() {
    let (_, p) = project(PHONE).unwrap();
    assert_eq!(p.uid, "4F1C2D7E-0000-4000-8000-000000000001");
    let m = &p.master;
    assert_eq!((m.start.as_str(), m.end.as_str(), m.time_zone.as_deref()), ("2027-01-04T09:00:00", "2027-01-04T09:30:00", Some("Europe/Stockholm")));
    assert_eq!(m.title, "Standup, team");
    assert_eq!(m.rule.as_deref(), Some("FREQ=WEEKLY;BYDAY=MO"));
    assert_eq!(m.exdates, vec!["2027-01-11T09:00:00".to_string()]);
    assert_eq!(m.reminder, Some(10));
    assert!(!p.raw_timing);
    assert_eq!(p.overrides.len(), 1);
    assert_eq!(p.overrides[0].0, "2027-01-18T09:00:00");
    assert_eq!(p.overrides[0].1.start, "2027-01-18T10:00:00");
}

#[test]
fn an_unchanged_object_is_served_byte_for_byte() {
    let (_, p) = project(PHONE).unwrap();
    let (m, o) = rows_of(&p);
    assert_eq!(render(&m, &o, Some(PHONE), "alice@example.com").unwrap(), PHONE);
}

#[test]
fn a_change_in_rave_keeps_what_rave_does_not_model() {
    let (_, p) = project(PHONE).unwrap();
    let (mut m, o) = rows_of(&p);
    m.title = "Daily sync".into();
    m.reminder_minutes = Some(15);
    let out = render(&m, &o, Some(PHONE), "alice@example.com").unwrap();
    assert!(out.contains("SUMMARY:Daily sync\r\n"), "{out}");
    assert!(!out.contains("Standup\\, team"));
    for kept in ["CATEGORIES:Work", "X-APPLE-TRAVEL-ADVISORY-BEHAVIOR:AUTOMATIC", "LOCATION:Room 4", "DTSTART;TZID=Europe/Stockholm:20270104T090000", "SUMMARY:Standup (late)", "EXDATE;TZID=Europe/Stockholm:20270111T090000", "TZOFFSETTO:+0100"] {
        assert!(out.contains(kept), "{kept} lost:\n{out}");
    }
    assert!(out.contains("TRIGGER:-PT15M") && !out.contains("TRIGGER:-PT10M"), "{out}");
    // Read back, it says what the rows say.
    let (_, again) = project(&out).unwrap();
    assert_eq!(again.master.title, "Daily sync");
    assert_eq!(again.master.reminder, Some(15));
    assert_eq!(again.overrides, p.overrides);
}

#[test]
fn a_new_occurrence_change_and_a_removed_one_follow_the_rows() {
    let (_, p) = project(PHONE).unwrap();
    let (mut m, _) = rows_of(&p);
    m.exdates = Some(serde_json::to_string(&["2027-01-11T09:00:00", "2027-01-25T09:00:00"]).unwrap());
    let out = render(&m, &[], Some(PHONE), "alice@example.com").unwrap();
    assert!(!out.contains("RECURRENCE-ID"), "{out}");
    assert!(out.contains("20270125T090000"), "{out}");
    assert!(out.contains("X-APPLE-TRAVEL-ADVISORY-BEHAVIOR"));
}

#[test]
fn rows_without_an_object_round_trip() {
    let all_day = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:a@x\r\nDTSTART;VALUE=DATE:20270301\r\nDTEND;VALUE=DATE:20270303\r\nSUMMARY:Trip\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let (_, p) = project(all_day).unwrap();
    assert_eq!((p.master.start.as_str(), p.master.end.as_str(), p.master.all_day), ("2027-03-01T00:00:00", "2027-03-02T23:59:59", true));
    let (m, o) = rows_of(&p);
    let out = render(&m, &o, None, "a@example.com").unwrap();
    assert!(out.contains("DTSTART;VALUE=DATE:20270301") && out.contains("DTEND;VALUE=DATE:20270303"), "{out}");
    assert_eq!(project(&out).unwrap().1.master, p.master);

    // Web events: floating wall-clock with the browser's zone; imported dates exclusive.
    let mut m2 = m.clone();
    m2.all_day = false;
    m2.start_time = "2027-03-01T09:00:00".into();
    m2.end_time = "2027-03-01T10:00:00".into();
    m2.time_zone = Some("America/New_York".into());
    m2.attendees = r#"["Bob <bob@example.com>"]"#.into();
    let out = render(&m2, &[], None, "alice@example.com").unwrap();
    assert!(out.contains("DTSTART;TZID=America/New_York:20270301T090000") && out.contains("BEGIN:VTIMEZONE"), "{out}");
    assert!(out.contains("ORGANIZER:mailto:alice@example.com") && out.contains("ATTENDEE:mailto:bob@example.com"), "{out}");
    let mut m3 = m.clone();
    m3.start_time = "2027-03-01".into();
    m3.end_time = "2027-03-02".into();
    let out = render(&m3, &[], None, "a@example.com").unwrap();
    assert!(out.contains("DTEND;VALUE=DATE:20270302"), "{out}");
}

#[test]
fn durations_windows_zones_and_odd_timing() {
    let obj = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:b@x\r\nDTSTART;TZID=W. Europe Standard Time:20270301T090000\r\nDURATION:PT90M\r\nRRULE:FREQ=DAILY;COUNT=3\r\nRDATE;TZID=W. Europe Standard Time:20270310T090000\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let (_, p) = project(obj).unwrap();
    assert_eq!(p.master.end, "2027-03-01T10:30:00");
    assert_eq!(p.master.time_zone.as_deref(), Some("Europe/Berlin"));
    assert!(p.raw_timing, "RDATE needs the object");
    let (m, o) = rows_of(&p);
    // Unchanged: RDATE and DURATION come back as sent.
    assert_eq!(render(&m, &o, Some(obj), "a@x").unwrap(), obj);
    let utc = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:c@x\r\nDTSTART:20270301T090000Z\r\nDTEND;TZID=Europe/Stockholm:20270301T110000\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let (_, p) = project(utc).unwrap();
    assert_eq!((p.master.start.as_str(), p.master.end.as_str()), ("2027-03-01T09:00:00Z", "2027-03-01T10:00:00Z"));
}

#[test]
fn objects_that_are_not_one_event_are_refused() {
    let wrap = |inner: &str| format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{inner}END:VCALENDAR\r\n");
    assert_eq!(project("hello").unwrap_err(), Refusal::NotCalendar);
    assert_eq!(project(&wrap("BEGIN:VTODO\r\nUID:t\r\nSUMMARY:x\r\nEND:VTODO\r\n")).unwrap_err(), Refusal::Component);
    let ev = |uid: &str| format!("BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:20270301T090000Z\r\nSUMMARY:x\r\nEND:VEVENT\r\n");
    assert_eq!(project(&wrap(&format!("{}{}", ev("a"), ev("b")))).unwrap_err(), Refusal::Invalid, "two UIDs");
    assert_eq!(project(&wrap(&format!("{}{}", ev("a"), ev("a")))).unwrap_err(), Refusal::Invalid, "two masters");
    assert_eq!(project(&format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n{}END:VCALENDAR\r\n", ev("a"))).unwrap_err(), Refusal::Invalid);
    assert_eq!(project(&wrap("BEGIN:VEVENT\r\nUID:a\r\nSUMMARY:no start\r\nEND:VEVENT\r\n")).unwrap_err(), Refusal::Invalid);
    let only_override = "BEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID:20270301T090000Z\r\nDTSTART:20270301T100000Z\r\nEND:VEVENT\r\n";
    assert_eq!(project(&wrap(only_override)).unwrap_err(), Refusal::Invalid);
    assert!(project(&wrap(&ev("a"))).is_ok());
}

#[test]
fn guests_answers_go_onto_their_attendee_lines() {
    let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:m@x\r\nDTSTART:20270101T090000Z\r\nORGANIZER:mailto:alice@example.com\r\n\
ATTENDEE;PARTSTAT=ACCEPTED:mailto:alice@example.com\r\nATTENDEE;CN=Bob;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:Bob@Example.com\r\n\
ATTENDEE;PARTSTAT=ACCEPTED:mailto:guest@example.org\r\nATTENDEE:mailto:new@example.org\r\nX-KEEP:yes\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:m@x\r\nRECURRENCE-ID:20270108T090000Z\r\nDTSTART:20270108T100000Z\r\nORGANIZER:mailto:alice@example.com\r\n\
ATTENDEE:mailto:bob@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let answers: std::collections::BTreeMap<String, String> =
        [("bob@example.com".to_string(), "ACCEPTED".to_string()), ("alice@example.com".to_string(), "DECLINED".to_string())].into();
    let out = with_answers(text, &answers).replace("\r\n ", "");
    // Bob's answer on his line in every component, his other parameters kept.
    assert!(out.contains("ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:Bob@Example.com\r\n"), "{out}");
    assert!(out.contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:bob@example.com\r\n"), "{out}");
    // No answer from Rave: asked again, whatever the client's copy said.
    assert!(out.contains("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:guest@example.org\r\n"), "{out}");
    assert!(out.contains("ATTENDEE:mailto:new@example.org\r\n"), "no PARTSTAT is NEEDS-ACTION already: {out}");
    // The organizer's own line and everything else stay.
    assert!(out.contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:alice@example.com\r\n") && out.contains("X-KEEP:yes"), "{out}");
    // Nothing to change: the same text, byte for byte.
    assert_eq!(with_answers(&out, &answers), out);
}
