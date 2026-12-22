use super::*;
use crate::db::calendar::{create_event, create_event_in, get_event, list_events, CreateEvent, UpdateEvent};
use crate::db::calendar_series::{delete_scoped, prepare_new_rule, update_scoped, Scope};
use crate::db::pool::open_test_db;

fn event(title: &str, start: &str, end: &str, rule: Option<&str>) -> CreateEvent {
    let mut data = CreateEvent {
        title: title.into(),
        description: String::new(),
        location: String::new(),
        start_time: start.into(),
        end_time: end.into(),
        all_day: false,
        recurrence_rule: rule.map(Into::into),
        attendees: "[]".into(),
        organizer: String::new(),
        status: "confirmed".into(),
        source: "manual".into(),
        source_uid: None,
        source_message_uid: None,
        source_message_folder: None,
        meeting_url: None,
        color: None,
        reminder_minutes: None,
        time_zone: Some("Europe/Stockholm".into()),
    };
    prepare_new_rule(&mut data).unwrap();
    data
}

fn changes(conn: &Connection) -> Vec<(i64, String, bool)> {
    let mut st = conn.prepare("SELECT calendar_id, href, removed FROM calendar_changes ORDER BY seq").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))).unwrap().map(Result::unwrap).collect()
}

fn revision(conn: &Connection, id: &str) -> i64 {
    conn.query_row("SELECT revision FROM calendar_events WHERE id = ?1", [id], |r| r.get(0)).unwrap()
}

#[test]
fn a_new_user_has_one_default_calendar_without_a_name_where_events_go() {
    let conn = open_test_db();
    let cals = list(&conn).unwrap();
    assert_eq!(cals.len(), 1);
    let c = &cals[0];
    assert_eq!((c.id, c.name.as_str(), c.color.as_str(), c.is_default, c.events), (1, "", "blue", true, 0));
    assert_eq!(c.uid.len(), 32, "16 random bytes as hex");
    let e = create_event(&conn, &event("Dentist", "2026-12-03T09:00:00", "2026-12-03T10:00:00", None)).unwrap();
    assert_eq!(e.calendar_id, Some(1));
    assert_eq!(e.uid.as_deref(), Some(format!("{}@rave", e.id).as_str()));
    assert_eq!(list(&conn).unwrap()[0].events, 1);
}

#[test]
fn calendars_are_made_renamed_recoloured_and_one_is_the_default() {
    let conn = open_test_db();
    let family = create(&conn, "  Family ", "green").unwrap();
    assert_eq!((family.name.as_str(), family.color.as_str(), family.is_default), ("Family", "green", false));
    let work = create(&conn, "Work", "red").unwrap();
    assert!(work.position > family.position, "new ones go last");
    assert_eq!(list(&conn).unwrap().iter().map(|c| c.id).collect::<Vec<_>>(), [1, family.id, work.id]);

    let renamed = update(&conn, family.id, &CalendarChange { name: Some("Home".into()), color: Some("teal".into()), ..Default::default() }).unwrap();
    assert_eq!((renamed.name.as_str(), renamed.color.as_str()), ("Home", "teal"));
    for bad in ["", "   ", "a\nb"] {
        assert_eq!(update(&conn, family.id, &CalendarChange { name: Some(bad.into()), ..Default::default() }), Err(CalendarsError::InvalidName));
    }
    assert_eq!(create(&conn, &"x".repeat(MAX_NAME + 1), "blue"), Err(CalendarsError::InvalidName));
    assert_eq!(create(&conn, "Ok", "#ff0000"), Err(CalendarsError::InvalidColor));
    assert_eq!(update(&conn, 999, &CalendarChange { name: Some("x".into()), ..Default::default() }), Err(CalendarsError::NotFound));

    // The default moves; there is always exactly one.
    update(&conn, work.id, &CalendarChange { default: Some(true), ..Default::default() }).unwrap();
    assert_eq!(default_id(&conn).unwrap(), work.id);
    update(&conn, work.id, &CalendarChange { default: Some(false), ..Default::default() }).unwrap();
    let defaults: i64 = conn.query_row("SELECT COUNT(*) FROM calendars WHERE is_default = 1", [], |r| r.get(0)).unwrap();
    assert_eq!(defaults, 1, "false does not leave the user without one");
    assert_eq!(list(&conn).unwrap()[0].id, work.id, "the default first");
    let e = create_event(&conn, &event("Standup", "2026-12-03T09:00:00", "2026-12-03T10:00:00", None)).unwrap();
    assert_eq!(e.calendar_id, Some(work.id), "new events go to the default");
}

#[test]
fn there_is_a_limit_on_calendars() {
    let conn = open_test_db();
    for i in 1..MAX_CALENDARS {
        create(&conn, &format!("C{i}"), "blue").unwrap();
    }
    assert_eq!(create(&conn, "One too many", "blue"), Err(CalendarsError::Limit));
}

#[test]
fn deleting_a_calendar_takes_its_events_and_log_but_never_the_default() {
    let conn = open_test_db();
    let family = create(&conn, "Family", "green").unwrap();
    let kept = create_event(&conn, &event("Mine", "2026-12-03T09:00:00", "2026-12-03T10:00:00", None)).unwrap();
    let series = create_event_in(&conn, &event("Practice", "2026-12-01T18:00:00", "2026-12-01T19:00:00", Some("FREQ=WEEKLY;COUNT=5")), Some(family.id)).unwrap();
    let occurrence = format!("{}_20261208T180000", series.id);
    update_scoped(&conn, &occurrence, &UpdateEvent { title: Some("Practice (moved)".into()), ..Default::default() }, Scope::This).unwrap().unwrap();
    assert_eq!(get(&conn, family.id).unwrap().unwrap().events, 1, "a series counts once");

    assert_eq!(delete(&conn, 1), Err(CalendarsError::IsDefault));
    assert_eq!(delete(&conn, 999), Err(CalendarsError::NotFound));
    assert_eq!(delete(&conn, family.id), Ok(1));
    assert!(get(&conn, family.id).unwrap().is_none());
    let left: i64 = conn.query_row("SELECT COUNT(*) FROM calendar_events", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 1, "the series and its changed occurrence went");
    assert!(get_event(&conn, &kept.id).unwrap().is_some());
    assert!(changes(&conn).iter().all(|(c, _, _)| *c != family.id), "its log went too");
    // An event cannot be put into a calendar that is gone.
    let err = create_event_in(&conn, &event("Late", "2026-12-04T09:00:00", "2026-12-04T10:00:00", None), Some(family.id)).unwrap_err();
    assert!(err.contains("No such calendar"), "{err}");
}

#[test]
fn moving_an_event_moves_its_whole_series() {
    let conn = open_test_db();
    let family = create(&conn, "Family", "green").unwrap();
    let series = create_event(&conn, &event("Practice", "2026-12-01T18:00:00", "2026-12-01T19:00:00", Some("FREQ=WEEKLY;COUNT=5"))).unwrap();
    let occurrence = format!("{}_20261208T180000", series.id);
    update_scoped(&conn, &occurrence, &UpdateEvent { title: Some("Changed".into()), ..Default::default() }, Scope::This).unwrap().unwrap();
    assert_eq!(calendar_of(&conn, &format!("{}_20261215T180000", series.id)).unwrap(), Some(1), "a virtual occurrence");

    // Any occurrence's id moves the series.
    assert_eq!(move_event(&conn, &format!("{}_20261222T180000", series.id), family.id).unwrap(), Some(1));
    let in_family: Vec<String> = list_events(&conn, "2026-12-01T00:00:00", "2027-01-01T00:00:00")
        .unwrap()
        .into_iter()
        .filter(|e| e.calendar_id == Some(family.id))
        .map(|e| e.title)
        .collect();
    assert_eq!(in_family.len(), 5, "{in_family:?}");
    assert!(in_family.contains(&"Changed".to_string()));
    assert_eq!(calendar_of(&conn, &occurrence).unwrap(), Some(family.id));
    assert_eq!(move_event(&conn, "nope", family.id).unwrap(), None);
    assert_eq!(move_event(&conn, &series.id, 999), Err(CalendarsError::NotFound));

    // Changing the moved series keeps it where it is now.
    update_scoped(&conn, &series.id, &UpdateEvent { title: Some("Practice!".into()), ..Default::default() }, Scope::All).unwrap().unwrap();
    let cals: Vec<Option<i64>> = list_events(&conn, "2026-12-01T00:00:00", "2027-01-01T00:00:00").unwrap().into_iter().map(|e| e.calendar_id).collect();
    assert!(cals.iter().all(|c| *c == Some(family.id)), "{cals:?}");
    // Split: the new series is in the same calendar, with a UID of its own.
    let split = update_scoped(&conn, &format!("{}_20261222T180000", series.id), &UpdateEvent { title: Some("Later".into()), ..Default::default() }, Scope::Following)
        .unwrap()
        .unwrap();
    assert_eq!(split.calendar_id, Some(family.id));
    assert_eq!(split.uid.as_deref(), Some(format!("{}@rave", split.id).as_str()));
}

#[test]
fn every_change_is_logged_for_its_calendar_and_bumps_the_revision() {
    let conn = open_test_db();
    let family = create(&conn, "Family", "green").unwrap();
    let e = create_event(&conn, &event("Lunch", "2026-12-03T12:00:00", "2026-12-03T13:00:00", None)).unwrap();
    let href = format!("{}@rave.ics", e.id);
    assert_eq!(changes(&conn), [(1, href.clone(), false)]);
    assert_eq!(revision(&conn, &e.id), 1);

    update_scoped(&conn, &e.id, &UpdateEvent { title: Some("Long lunch".into()), ..Default::default() }, Scope::This).unwrap();
    assert_eq!(revision(&conn, &e.id), 2);
    assert_eq!(changes(&conn).len(), 2, "one row per change");
    let before_move = ctag(&conn, 1).unwrap();
    assert!(before_move > 0);

    move_event(&conn, &e.id, family.id).unwrap();
    assert_eq!(&changes(&conn)[2..], [(1, href.clone(), true), (family.id, href.clone(), false)], "gone from one, new in the other");
    assert!(ctag(&conn, family.id).unwrap() > before_move);

    // A series: its changed occurrences are part of the master's resource.
    let series = create_event(&conn, &event("Practice", "2026-12-01T18:00:00", "2026-12-01T19:00:00", Some("FREQ=WEEKLY;COUNT=5"))).unwrap();
    let series_href = format!("{}@rave.ics", series.id);
    let n = changes(&conn).len();
    let occurrence = format!("{}_20261208T180000", series.id);
    let changed = update_scoped(&conn, &occurrence, &UpdateEvent { title: Some("Changed".into()), ..Default::default() }, Scope::This).unwrap().unwrap();
    assert_eq!(changed.uid.as_deref(), Some(format!("{}@rave", series.id).as_str()), "an occurrence has its series' UID");
    assert!(changes(&conn)[n..].iter().all(|(c, h, removed)| *c == 1 && *h == series_href && !removed), "{:?}", &changes(&conn)[n..]);
    let n = changes(&conn).len();
    delete_scoped(&conn, &occurrence, Scope::This).unwrap();
    assert!(changes(&conn)[n..].iter().all(|(_, h, removed)| *h == series_href && !removed), "a removed occurrence changes the series");
    let n = changes(&conn).len();
    delete_scoped(&conn, &series.id, Scope::All).unwrap();
    assert!(changes(&conn)[n..].contains(&(1, series_href.clone(), true)), "a removed series is gone");

    // Old changes are pruned, each calendar's last one kept for its ctag.
    let tag = ctag(&conn, family.id).unwrap();
    let now = chrono::Utc::now().timestamp();
    assert_eq!(prune_changes(&conn, now).unwrap(), 0, "nothing old yet");
    prune_changes(&conn, now + CHANGES_KEPT_SECS + 10).unwrap();
    assert_eq!(ctag(&conn, family.id).unwrap(), tag);
    assert_eq!(changes(&conn).len(), 2, "the last of each calendar");
}

#[test]
fn events_without_a_colour_of_their_own_have_their_calendars() {
    let conn = open_test_db();
    let family = create(&conn, "Family", "green").unwrap();
    let plain = create_event_in(&conn, &event("Plain", "2026-12-03T09:00:00", "2026-12-03T10:00:00", None), Some(family.id)).unwrap();
    assert_eq!(plain.color.as_deref(), Some("green"));
    let mut red = event("Red", "2026-12-03T11:00:00", "2026-12-03T12:00:00", None);
    red.color = Some("red".into());
    let red = create_event_in(&conn, &red, Some(family.id)).unwrap();
    assert_eq!(red.color.as_deref(), Some("red"));

    update(&conn, family.id, &CalendarChange { color: Some("purple".into()), ..Default::default() }).unwrap();
    let colours: Vec<(String, Option<String>)> =
        list_events(&conn, "2026-12-03T00:00:00", "2026-12-04T00:00:00").unwrap().into_iter().map(|e| (e.title, e.color)).collect();
    assert_eq!(colours, [("Plain".to_string(), Some("purple".to_string())), ("Red".to_string(), Some("red".to_string()))]);
    // Stored without one: an empty colour from the form clears it again.
    let stored: Option<String> = conn.query_row("SELECT color FROM calendar_events WHERE id = ?1", [&plain.id], |r| r.get(0)).unwrap();
    assert_eq!(stored, None);
    update_scoped(&conn, &red.id, &UpdateEvent { color: Some(String::new()), ..Default::default() }, Scope::This).unwrap();
    assert_eq!(get_event(&conn, &red.id).unwrap().unwrap().color.as_deref(), Some("purple"));
}
