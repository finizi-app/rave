//! Background syncs of calendars, contacts and tasks that keep failing, for
//! the warnings in the view each belongs to (`GET /api/status/sync-problems`).
//! Their state is on the sources' own rows (written by the syncs); this only
//! reads it. Google Calendar keeps no sync state, so it is not here.

use rusqlite::Connection;
use serde::Serialize;

/// A failure counts once nothing has worked for this long (a sync that
/// failed once and works on the next run is not worth a warning).
pub const LASTING_AFTER_SECONDS: i64 = 6 * 3600;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SyncProblem {
    /// The view it is shown in: "calendar", "contacts" or "tasks".
    pub area: &'static str,
    /// "ics" (a calendar subscription), "caldav", "microsoft" or "google".
    pub source: &'static str,
    /// The source's id (cal_sources or google_accounts).
    pub id: i64,
    /// Its name as Settings shows it (the subscription's or account's name, or the address).
    pub name: String,
    /// "sign_in" (sign in again or grant access; the sync has stopped) or "failing".
    pub reason: &'static str,
    pub error: Option<String>,
    /// The last time it worked (Unix seconds); null: never.
    pub last_ok_at: Option<i64>,
    /// The element in Settings → Accounts to open (focusSettingsTarget).
    pub settings_target: String,
}

fn lasting(status: Option<&str>, last_ok_at: Option<i64>, now: i64) -> bool {
    status == Some("error") && last_ok_at.is_none_or(|t| now - t >= LASTING_AFTER_SECONDS)
}

/// Google's refresh refused (revoked, expired): the account must be connected again.
fn google_sign_in(error: Option<&str>) -> bool {
    error.is_some_and(|e| e.contains("reconnect the account") || e.contains("invalid_grant"))
}

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

pub fn problems(conn: &Connection, now: i64) -> Result<Vec<SyncProblem>, String> {
    let mut out = Vec::new();
    let mut stmt = conn
        .prepare(
            "SELECT id, kind, name, COALESCE(login, ''), status, last_ok_at, last_error, fetch_account_id,
                    calendars, contacts, card_status, card_error, card_last_ok_at,
                    tasks, task_status, task_error, task_last_ok_at
             FROM cal_sources ORDER BY id",
        )
        .map_err(sql)?;
    type Row = (i64, String, String, String, String, Option<i64>, Option<String>, Option<i64>, bool, bool, Option<String>, Option<String>, Option<i64>, bool, Option<String>, Option<String>, Option<i64>);
    let rows: Vec<Row> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get::<_, i64>(8)? != 0,
                r.get::<_, i64>(9)? != 0,
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
                r.get::<_, i64>(13)? != 0,
                r.get(14)?,
                r.get(15)?,
                r.get(16)?,
            ))
        })
        .map_err(sql)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql)?;
    for (id, kind, name, login, status, last_ok_at, last_error, fetch_account_id, calendars, contacts, card_status, card_error, card_last_ok_at, tasks, task_status, task_error, task_last_ok_at) in rows {
        let problem = |area, source, reason, error: Option<String>, last_ok_at, settings_target: String| SyncProblem {
            area,
            source,
            id,
            name: if name.is_empty() { login.clone() } else { name.clone() },
            reason,
            error,
            last_ok_at,
            settings_target,
        };
        match kind.as_str() {
            "ics" => {
                // A subscription turned off (its calendar hidden) is not in
                // the calendar: its failures are not shown there either.
                let off: bool = conn
                    .query_row("SELECT EXISTS (SELECT 1 FROM cal_calendars WHERE source_id = ?1 AND visible = 0)", [id], |r| r.get(0))
                    .map_err(sql)?;
                let shown = !off;
                if shown && lasting(Some(&status), last_ok_at, now) {
                    out.push(problem("calendar", "ics", "failing", last_error, last_ok_at, "setting-calendar-subscriptions".into()));
                }
            }
            "graph" => {
                let target = format!("account-card-mail-{}", fetch_account_id.unwrap_or(0));
                if status == "needs_consent" {
                    out.push(problem("calendar", "microsoft", "sign_in", last_error, last_ok_at, target));
                } else if lasting(Some(&status), last_ok_at, now) {
                    out.push(problem("calendar", "microsoft", "failing", last_error, last_ok_at, target));
                }
            }
            "caldav" => {
                let target = format!("account-card-caldav-{id}");
                // A refused password stops the whole account: every part of it says so.
                if status == "needs_auth" {
                    for (on, area, ok_at) in [(calendars, "calendar", last_ok_at), (contacts, "contacts", card_last_ok_at), (tasks, "tasks", task_last_ok_at)] {
                        if on {
                            out.push(problem(area, "caldav", "sign_in", last_error.clone(), ok_at, target.clone()));
                        }
                    }
                    continue;
                }
                let account_failing = lasting(Some(&status), last_ok_at, now);
                if calendars && account_failing {
                    out.push(problem("calendar", "caldav", "failing", last_error.clone(), last_ok_at, target.clone()));
                }
                // When the account cannot be reached the contacts part never
                // runs and keeps its old "ok": the account's failure is its too.
                if contacts {
                    if lasting(card_status.as_deref(), card_last_ok_at, now) {
                        out.push(problem("contacts", "caldav", "failing", card_error, card_last_ok_at, target.clone()));
                    } else if account_failing {
                        out.push(problem("contacts", "caldav", "failing", last_error.clone(), card_last_ok_at.or(last_ok_at), target.clone()));
                    }
                }
                if tasks && lasting(task_status.as_deref(), task_last_ok_at, now) {
                    out.push(problem("tasks", "caldav", "failing", task_error, task_last_ok_at, target.clone()));
                }
            }
            _ => {}
        }
    }

    let mut stmt = conn
        .prepare(
            "SELECT id, email, fetch_account_id, contacts, contact_status, contact_error, contact_last_ok_at,
                    tasks, task_status, task_error, task_last_ok_at
             FROM google_accounts ORDER BY id",
        )
        .map_err(sql)?;
    type GRow = (i64, String, Option<i64>, bool, Option<String>, Option<String>, Option<i64>, bool, Option<String>, Option<String>, Option<i64>);
    let rows: Vec<GRow> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get::<_, i64>(3)? != 0,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get::<_, i64>(7)? != 0,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })
        .map_err(sql)?
        .collect::<rusqlite::Result<_>>()
        .map_err(sql)?;
    for (id, email, fetch_account_id, contacts, contact_status, contact_error, contact_last_ok_at, tasks, task_status, task_error, task_last_ok_at) in rows {
        let target = match fetch_account_id {
            Some(f) => format!("account-card-mail-{f}"),
            None => format!("account-card-calendar-{id}"),
        };
        for (on, area, status, error, ok_at) in [(contacts, "contacts", contact_status, contact_error, contact_last_ok_at), (tasks, "tasks", task_status, task_error, task_last_ok_at)] {
            if !on {
                continue;
            }
            let reason = if status.as_deref() == Some("needs_scope") || (status.as_deref() == Some("error") && google_sign_in(error.as_deref())) {
                "sign_in"
            } else if lasting(status.as_deref(), ok_at, now) {
                "failing"
            } else {
                continue;
            };
            out.push(SyncProblem { area, source: "google", id, name: email.clone(), reason, error, last_ok_at: ok_at, settings_target: target.clone() });
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "sync_problems_tests.rs"]
mod tests;
