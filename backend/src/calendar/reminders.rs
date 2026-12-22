//! Calendar reminders as push notifications: every minute, the reminders that
//! came due since the last check are pushed to the user's browsers and app
//! devices (`web_push::WebPush::push_reminder`). Reminders come from Rave's own
//! calendars (`reminder_minutes`, with each occurrence of a series), from
//! calendars other users share with the user (`calendar::sharing`), from the
//! selected Google calendars and from subscribed calendars that were asked to
//! remind (`store::due_reminders`); a meeting found in several reminds once.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use rusqlite::Connection;

use crate::db;
use crate::db::calendar::TimeForm;

/// A reminder that is due: the event and how long before its start it fires.
#[derive(Debug, Clone, PartialEq)]
pub struct DueReminder {
    /// The event's id in Rave (`google:<account>:<event>`, `cal:<calendar>:<event>`
    /// or a local id).
    pub id: String,
    /// iCalendar UID, to remind once for a meeting seen in two calendars.
    pub ical_uid: Option<String>,
    pub title: String,
    /// Start, UTC RFC 3339 (`2026-12-03T09:00:00Z`).
    pub start: String,
    pub location: String,
    pub meeting_url: Option<String>,
    pub minutes_before: i64,
}

impl DueReminder {
    /// Identifies one reminder of one occurrence.
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.id, self.start, self.minutes_before)
    }
}

/// Reminders further ahead than this are not fired (as for Google).
const MAX_REMINDER_MINUTES: i64 = 28 * 24 * 60;

/// Reminders of local events that fire in `(from, to]` (unix seconds).
/// Floating times are read in the event's zone, else the zone the user's
/// browser last reported, else UTC.
pub fn due_local_reminders(conn: &Connection, from: i64, to: i64) -> Result<Vec<DueReminder>, String> {
    due_local_reminders_in(conn, from, to, None, None)
}

/// [`due_local_reminders`] of some calendars only; `every`: this many
/// minutes before every timed event instead of each event's own reminder
/// (a shared calendar's member's choice).
pub fn due_local_reminders_in(conn: &Connection, from: i64, to: i64, calendars: Option<&[i64]>, every: Option<i64>) -> Result<Vec<DueReminder>, String> {
    let mut events = db::calendar::events_with_reminders_in(conn, from, to, calendars, every.is_some())?;
    if let Some(m) = every {
        for e in &mut events {
            e.reminder_minutes = Some(m);
        }
    }
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let fallback = db::calendar::saved_time_zone(conn);
    // Removed and changed occurrences (a changed one reminds as its own row).
    let skip = db::calendar::series_exceptions(conn)?;
    // Occurrences RDATEs add (objects CalDAV apps stored).
    let rdates = db::calendar::series_rdates(conn, calendars)?;
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut out = Vec::new();
    for ev in events {
        let Some(m) = ev.reminder_minutes.filter(|m| (0..=MAX_REMINDER_MINUTES).contains(m)) else { continue };
        let Some((start, form)) = db::calendar::parse_stored_time(&ev.start_time) else { continue };
        if form == TimeForm::Date {
            continue;
        }
        let zone: chrono_tz::Tz = ev
            .time_zone
            .as_deref()
            .or(fallback.as_deref())
            .and_then(|z| z.parse().ok())
            .unwrap_or(chrono_tz::UTC);
        let instant = |t: NaiveDateTime| -> Option<DateTime<Utc>> {
            match form {
                TimeForm::Utc => Some(t.and_utc()),
                _ => zone
                    .from_local_datetime(&t)
                    .earliest()
                    // A time skipped by the spring change happens an hour later.
                    .or_else(|| zone.from_local_datetime(&(t + chrono::Duration::hours(1))).earliest())
                    .map(|d| d.with_timezone(&Utc)),
            }
        };
        // Starts whose reminder fires in (from, to].
        let (lo, hi) = (from + m * 60, to + m * 60);
        let extra = rdates.get(&ev.id).map(Vec::as_slice).unwrap_or_default();
        let series = ev.recurrence_rule.is_some() || !extra.is_empty();
        let starts: Vec<NaiveDateTime> = if series {
            // The window in wall-clock time, wide enough for any zone.
            let slack = chrono::Duration::hours(15);
            let wall = |t: i64| DateTime::from_timestamp(t, 0).unwrap_or_default().naive_utc();
            // Starts only: a long occurrence that began before the window has nothing to remind of.
            let (from_wall, to_wall) = (wall(lo) - slack, wall(hi) + slack);
            match db::calendar::series_occurrences(&ev, extra, from_wall, to_wall, deadline, skip.get(&ev.id)) {
                Ok(s) => s.into_iter().map(|(s, _)| s).filter(|s| *s >= from_wall).collect(),
                Err(_) => vec![start],
            }
        } else {
            vec![start]
        };
        for s in starts {
            let Some(at) = instant(s) else { continue };
            if at.timestamp() > lo && at.timestamp() <= hi {
                // Each occurrence of a series by its own id (what the calendar shows).
                let id = if series {
                    db::calendar::occurrence_id(&ev.id, &db::calendar::format_stored_time(s, form))
                } else {
                    ev.id.clone()
                };
                out.push(DueReminder {
                    id,
                    ical_uid: ev.source_uid.clone(),
                    title: if ev.title.is_empty() { "(No title)".to_string() } else { ev.title.clone() },
                    start: at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                    location: ev.location.clone(),
                    meeting_url: ev.meeting_url.clone(),
                    minutes_before: m,
                });
            }
        }
    }
    Ok(out)
}

/// All reminders firing in `(from, to]`: Rave's own calendar first, then
/// other calendars', a meeting with the same UID, start and lead time only once.
#[cfg(test)]
pub fn due_reminders(conn: &Connection, from: i64, to: i64) -> Result<Vec<DueReminder>, String> {
    due_reminders_with(conn, from, to, Vec::new())
}

/// [`due_reminders`] and `shared` (those of calendars shared with the user,
/// `calendar::sharing::due_reminders`), a meeting the user has twice once.
pub fn due_reminders_with(conn: &Connection, from: i64, to: i64, shared: Vec<DueReminder>) -> Result<Vec<DueReminder>, String> {
    let mut all = due_local_reminders(conn, from, to)?;
    all.extend(shared);
    all.extend(crate::calendar::store::due_reminders(conn, from, to)?);
    all.extend(crate::tasks::store::due_reminders(conn, from, to)?);
    let mut seen = HashSet::new();
    all.retain(|r| match &r.ical_uid {
        Some(uid) => seen.insert(format!("{uid}|{}|{}", r.start, r.minutes_before)),
        None => true,
    });
    Ok(all)
}

/// Reminders pushed one by one per user and minute; the rest go as one
/// "and N more" push (a server that sets thousands of alarms for the same
/// minute must not hold up everyone else's reminders).
pub const MAX_PUSHES_PER_TICK: usize = 20;

/// What to push to one user this minute: the reminders not pushed before,
/// at most [`MAX_PUSHES_PER_TICK`], and how many more there were. All of
/// them count as pushed, so the rest do not fire later either.
fn plan(fired: &mut Fired, user: &str, due: Vec<DueReminder>, now: i64) -> (Vec<DueReminder>, usize) {
    let mut fresh: Vec<DueReminder> = due.into_iter().filter(|r| fired.first_time(user, r, now)).collect();
    let more = fresh.len().saturating_sub(MAX_PUSHES_PER_TICK);
    fresh.truncate(MAX_PUSHES_PER_TICK);
    (fresh, more)
}

/// Reminders already pushed, so one never fires twice (overlapping windows
/// after the clock steps back, an event seen again after an edit).
#[derive(Default)]
struct Fired(HashMap<String, i64>);

impl Fired {
    /// Whether this reminder is new for the user; remembers it.
    fn first_time(&mut self, user: &str, r: &DueReminder, now: i64) -> bool {
        match self.0.entry(format!("{user}|{}", r.key())) {
            std::collections::hash_map::Entry::Occupied(_) => false,
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(now);
                true
            }
        }
    }

    fn forget_before(&mut self, t: i64) {
        self.0.retain(|_, at| *at >= t);
    }
}

/// Start the reminder loop when Web Push is set up. Users with a push
/// subscription or an app device get their reminders; Google calendars are
/// kept fresh for them every ten minutes when Google is set up.
pub fn spawn(pool: Arc<db::pool::DbPoolManager>, server_db: Arc<db::server::ServerDb>) {
    let shares = crate::calendar::sharing::Env { server_db, pool: Arc::clone(&pool) };
    let Some(push) = crate::web_push::global().cloned() else {
        return;
    };
    let google = crate::calendar::google::global().cloned();
    tokio::spawn(async move {
        // After a restart, catch up on the last minute and a half only.
        let mut last = Utc::now().timestamp() - 90;
        let mut tick: u64 = 0;
        let mut fired = Fired::default();
        loop {
            // Wake just after each full minute, when reminders fall due.
            let now = Utc::now();
            let wait = 60 - now.timestamp().rem_euclid(60) + 1;
            tokio::time::sleep(Duration::from_secs(wait as u64)).await;
            let now = Utc::now().timestamp();
            for user in push.subscribed_users() {
                // Keep the events fresh also when nobody has the calendar open,
                // so moved and new meetings remind on time.
                if let Some(google) = &google
                    && tick.is_multiple_of(10)
                {
                    google.sync_soon(Arc::clone(&pool), &user);
                }
                // Calendars shared with the user, by their choice per calendar
                // (read again every minute: a removed member gets none after).
                let shared = crate::calendar::sharing::due_reminders(&shares, &user, last, now).await;
                let due = db::pool::with_user_db(&pool, &user, move |conn| due_reminders_with(conn, last, now, shared))
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!(error = %e, "Calendar reminders could not be read");
                        Vec::new()
                    });
                let (send, more) = plan(&mut fired, &user, due, now);
                // This user's reminders at once, not one after another.
                let pushes = send.iter().map(|r| push.push_reminder(&user, r));
                for result in futures::future::join_all(pushes).await {
                    if let Err(e) = result {
                        tracing::warn!(error = %e, "Calendar reminder push failed");
                    }
                }
                if more > 0 {
                    tracing::info!(more, "Calendar reminders over the per-minute cap: one summary push");
                    if let Err(e) = push.push_more_reminders(&user, more, now).await {
                        tracing::warn!(error = %e, "Calendar reminder summary push failed");
                    }
                }
            }
            fired.forget_before(now - 2 * 24 * 3600);
            last = now;
            tick += 1;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::calendar::{create_event, remember_time_zone, CreateEvent};

    fn at(s: &str) -> i64 {
        DateTime::parse_from_rfc3339(s).unwrap().timestamp()
    }

    fn event(title: &str, start: &str, end: &str, rule: Option<&str>, minutes: Option<i64>, tz: Option<&str>) -> CreateEvent {
        CreateEvent {
            title: title.into(),
            description: String::new(),
            location: "Room 1".into(),
            start_time: start.into(),
            end_time: end.into(),
            all_day: false,
            recurrence_rule: rule.map(str::to_string),
            attendees: "[]".into(),
            organizer: String::new(),
            status: "confirmed".into(),
            source: "manual".into(),
            source_uid: None,
            source_message_uid: None,
            source_message_folder: None,
            meeting_url: None,
            color: None,
            reminder_minutes: minutes,
            time_zone: tz.map(str::to_string),
        }
    }

    #[test]
    fn local_reminders_fire_in_the_events_zone() {
        let conn = db::pool::open_test_db();
        // 09:00 in Stockholm (UTC+1 in December) = 08:00Z; 15 min before = 07:45Z.
        create_event(&conn, &event("Standup", "2026-12-03T09:00:00", "2026-12-03T09:15:00", None, Some(15), Some("Europe/Stockholm"))).unwrap();
        create_event(&conn, &event("No reminder", "2026-12-03T09:00:00", "2026-12-03T09:15:00", None, None, Some("Europe/Stockholm"))).unwrap();
        let due = due_local_reminders(&conn, at("2026-12-03T07:44:00Z"), at("2026-12-03T07:45:00Z")).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!((due[0].title.as_str(), due[0].start.as_str(), due[0].minutes_before), ("Standup", "2026-12-03T08:00:00Z", 15));
        // The next minute is empty: it fires once.
        assert!(due_local_reminders(&conn, at("2026-12-03T07:45:00Z"), at("2026-12-03T07:46:00Z")).unwrap().is_empty());
    }

    #[test]
    fn floating_events_without_a_zone_use_the_remembered_one() {
        let conn = db::pool::open_test_db();
        create_event(&conn, &event("Old event", "2026-12-03T09:00:00", "2026-12-03T10:00:00", None, Some(0), None)).unwrap();
        // No zone known: UTC.
        assert_eq!(due_local_reminders(&conn, at("2026-12-03T08:59:00Z"), at("2026-12-03T09:00:00Z")).unwrap().len(), 1);
        remember_time_zone(&conn, Some("Europe/Stockholm")).unwrap();
        assert_eq!(due_local_reminders(&conn, at("2026-12-03T07:59:00Z"), at("2026-12-03T08:00:00Z")).unwrap().len(), 1);
        // Not a zone: ignored.
        remember_time_zone(&conn, Some("Mars/Olympus")).unwrap();
        assert_eq!(db::calendar::saved_time_zone(&conn).as_deref(), Some("Europe/Stockholm"));
    }

    #[test]
    fn each_occurrence_of_a_series_reminds_across_daylight_saving() {
        let conn = db::pool::open_test_db();
        // Weekly on Thursdays at 09:00 Stockholm time, from February.
        create_event(&conn, &event("Weekly", "2026-02-05T09:00:00", "2026-02-05T10:00:00", Some("FREQ=WEEKLY"), Some(10), Some("Europe/Stockholm"))).unwrap();
        // Winter: 08:50 local = 07:50Z.
        let due = due_local_reminders(&conn, at("2026-03-05T07:49:00Z"), at("2026-03-05T07:50:00Z")).unwrap();
        assert_eq!(due.iter().map(|d| d.start.as_str()).collect::<Vec<_>>(), ["2026-03-05T08:00:00Z"]);
        // Summer (after 29 March): still 08:50 local, now 06:50Z.
        let due = due_local_reminders(&conn, at("2026-04-02T06:49:00Z"), at("2026-04-02T06:50:00Z")).unwrap();
        assert_eq!(due.iter().map(|d| d.start.as_str()).collect::<Vec<_>>(), ["2026-04-02T07:00:00Z"]);
        assert!(due_local_reminders(&conn, at("2026-04-02T07:49:00Z"), at("2026-04-02T07:50:00Z")).unwrap().is_empty());
    }

    #[test]
    fn a_meeting_in_both_calendars_reminds_once() {
        let conn = db::pool::open_test_db();
        let mut local = event("Planning", "2026-12-03T09:00:00Z", "2026-12-03T10:00:00Z", None, Some(10), None);
        local.source = "invite".into();
        local.source_uid = Some("meeting-1@example.com".into());
        create_event(&conn, &local).unwrap();
        conn.execute_batch(
            "INSERT INTO google_accounts (id, email, refresh_token_enc) VALUES (1, 'a@example.com', x'00');
             INSERT INTO google_calendars (account_id, calendar_id, summary, selected, default_reminders)
               VALUES (1, 'a@example.com', 'A', 1, '[10]');
             INSERT INTO google_events (account_id, calendar_id, event_id, ical_uid, summary, start_time, end_time, all_day, reminders)
               VALUES (1, 'a@example.com', 'e1', 'meeting-1@example.com', 'Planning', '2026-12-03T09:00:00Z', '2026-12-03T10:00:00Z', 0, NULL),
                      (1, 'a@example.com', 'e2', 'other@example.com', 'Other', '2026-12-03T09:00:00Z', '2026-12-03T10:00:00Z', 0, NULL);",
        )
        .unwrap();
        let due = due_reminders(&conn, at("2026-12-03T08:49:00Z"), at("2026-12-03T08:50:00Z")).unwrap();
        let mut titles: Vec<&str> = due.iter().map(|d| d.title.as_str()).collect();
        titles.sort();
        assert_eq!(titles, ["Other", "Planning"]);
        assert!(!due.iter().any(|d| d.id == "google:1:e1"), "the local copy wins");
    }

    #[test]
    fn a_flood_of_reminders_is_capped_and_the_rest_never_fire() {
        let r = |i: usize| DueReminder {
            id: format!("task:1:{i}"),
            ical_uid: None,
            title: format!("T{i}"),
            start: "2026-12-03T09:00:00Z".into(),
            location: String::new(),
            meeting_url: None,
            minutes_before: 0,
        };
        let mut fired = Fired::default();
        let due: Vec<DueReminder> = (0..3000).map(r).collect();
        let (send, more) = plan(&mut fired, "u", due.clone(), 100);
        assert_eq!((send.len(), more), (MAX_PUSHES_PER_TICK, 3000 - MAX_PUSHES_PER_TICK));
        assert_eq!(send[0].title, "T0");
        // Seen again (an overlapping window): nothing, not even the ones summed up.
        assert_eq!(plan(&mut fired, "u", due, 160), (Vec::new(), 0));
        // Another user is not held to this one's.
        let (send, more) = plan(&mut fired, "v", (0..5).map(r).collect(), 160);
        assert_eq!((send.len(), more), (5, 0));
    }

    #[test]
    fn a_reminder_is_pushed_once_per_occurrence() {
        let r = DueReminder {
            id: "abc".into(),
            ical_uid: None,
            title: "T".into(),
            start: "2026-12-03T09:00:00Z".into(),
            location: String::new(),
            meeting_url: None,
            minutes_before: 10,
        };
        let mut fired = Fired::default();
        assert!(fired.first_time("u", &r, 100));
        assert!(!fired.first_time("u", &r, 160));
        assert!(fired.first_time("v", &r, 160), "another user");
        let next = DueReminder { start: "2026-12-10T09:00:00Z".into(), ..r.clone() };
        assert!(fired.first_time("u", &next, 160), "the next occurrence");
        fired.forget_before(150);
        assert!(fired.first_time("u", &r, 200));
    }
}
