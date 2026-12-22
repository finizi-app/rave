use super::*;
use crate::db::pool::open_test_db;

const NOW: i64 = 1_800_000_000;
const HOUR: i64 = 3600;

fn source(c: &Connection, kind: &str, name: &str, status: &str, last_ok_at: Option<i64>, error: Option<&str>) -> i64 {
    c.execute(
        "INSERT INTO cal_sources (kind, name, url_enc, status, last_ok_at, last_error, login) VALUES (?1, ?2, x'00', ?3, ?4, ?5, 'anna@example.com')",
        rusqlite::params![kind, name, status, last_ok_at, error],
    )
    .unwrap();
    c.last_insert_rowid()
}

fn google(c: &Connection, email: &str) -> i64 {
    c.execute("INSERT INTO google_accounts (email, refresh_token_enc) VALUES (?1, x'00')", [email]).unwrap();
    c.last_insert_rowid()
}

fn brief(p: &[SyncProblem]) -> Vec<(&str, &str, &str)> {
    p.iter().map(|p| (p.area, p.source, p.reason)).collect()
}

#[test]
fn a_subscription_counts_once_it_has_not_worked_for_six_hours() {
    let c = open_test_db();
    source(&c, "ics", "Holidays", "error", Some(NOW - HOUR), Some("HTTP 500"));
    assert!(problems(&c, NOW).unwrap().is_empty(), "failing for an hour: not yet");
    let id = source(&c, "ics", "Team", "error", Some(NOW - 7 * HOUR), Some("HTTP 404"));
    source(&c, "ics", "Never", "error", None, Some("no such host"));
    source(&c, "ics", "Fine", "ok", Some(NOW - 7 * HOUR), None);
    let p = problems(&c, NOW).unwrap();
    assert_eq!(brief(&p), [("calendar", "ics", "failing"), ("calendar", "ics", "failing")]);
    assert_eq!((p[0].id, p[0].name.as_str(), p[0].error.as_deref(), p[0].settings_target.as_str()), (id, "Team", Some("HTTP 404"), "setting-calendar-subscriptions"));
}

#[test]
fn a_subscription_turned_off_does_not_warn() {
    let c = open_test_db();
    let id = source(&c, "ics", "Team", "error", Some(NOW - 7 * HOUR), Some("HTTP 404"));
    c.execute("INSERT INTO cal_calendars (source_id, name, color, visible) VALUES (?1, 'Team', 'blue', 1)", [id]).unwrap();
    assert_eq!(problems(&c, NOW).unwrap().len(), 1, "shown: warns");
    c.execute("UPDATE cal_calendars SET visible = 0 WHERE source_id = ?1", [id]).unwrap();
    assert!(problems(&c, NOW).unwrap().is_empty(), "off: not in the calendar, no warning");
}

#[test]
fn a_refused_caldav_password_shows_in_every_view_the_account_feeds() {
    let c = open_test_db();
    let id = source(&c, "caldav", "Work", "needs_auth", Some(NOW - HOUR), Some("401"));
    c.execute("UPDATE cal_sources SET contacts = 1, tasks = 1, card_status = 'ok', task_status = 'ok' WHERE id = ?1", [id]).unwrap();
    let p = problems(&c, NOW).unwrap();
    assert_eq!(brief(&p), [("calendar", "caldav", "sign_in"), ("contacts", "caldav", "sign_in"), ("tasks", "caldav", "sign_in")]);
    assert!(p.iter().all(|p| p.settings_target == format!("account-card-caldav-{id}")));
}

#[test]
fn caldav_contacts_follow_the_account_when_it_cannot_be_reached() {
    let c = open_test_db();
    let id = source(&c, "caldav", "Home", "error", Some(NOW - 8 * HOUR), Some("connection refused"));
    // Calendars off: only contacts (stale "ok", the part never ran) and tasks.
    c.execute(
        "UPDATE cal_sources SET calendars = 0, contacts = 1, card_status = 'ok', card_last_ok_at = ?2, tasks = 1, task_status = 'error', task_error = 'unreached', task_last_ok_at = ?2 WHERE id = ?1",
        rusqlite::params![id, NOW - 8 * HOUR],
    )
    .unwrap();
    let p = problems(&c, NOW).unwrap();
    assert_eq!(brief(&p), [("contacts", "caldav", "failing"), ("tasks", "caldav", "failing")]);
    assert_eq!(p[0].error.as_deref(), Some("connection refused"));
}

#[test]
fn microsoft_calendars_needing_consent_point_at_the_mail_account() {
    let c = open_test_db();
    let id = source(&c, "graph", "", "needs_consent", None, None);
    c.execute("UPDATE cal_sources SET fetch_account_id = 7 WHERE id = ?1", [id]).unwrap();
    let p = problems(&c, NOW).unwrap();
    assert_eq!(brief(&p), [("calendar", "microsoft", "sign_in")]);
    assert_eq!((p[0].name.as_str(), p[0].settings_target.as_str()), ("anna@example.com", "account-card-mail-7"));
}

#[test]
fn google_contacts_and_tasks() {
    let c = open_test_db();
    let a = google(&c, "anna@example.com");
    c.execute(
        "UPDATE google_accounts SET contacts = 1, contact_status = 'error', contact_error = 'Google token refresh refused (reconnect the account)', contact_last_ok_at = ?2,
                tasks = 1, task_status = 'needs_scope' WHERE id = ?1",
        rusqlite::params![a, NOW - HOUR],
    )
    .unwrap();
    let b = google(&c, "bo@example.com");
    c.execute(
        "UPDATE google_accounts SET contacts = 1, contact_status = 'error', contact_error = 'HTTP 503', contact_last_ok_at = ?2, tasks = 0, task_status = 'error' WHERE id = ?1",
        rusqlite::params![b, NOW - 10 * HOUR],
    )
    .unwrap();
    let p = problems(&c, NOW).unwrap();
    assert_eq!(brief(&p), [("contacts", "google", "sign_in"), ("tasks", "google", "sign_in"), ("contacts", "google", "failing")]);
    assert_eq!(p[0].settings_target, format!("account-card-calendar-{a}"));
    assert_eq!(p[2].name, "bo@example.com");
}
