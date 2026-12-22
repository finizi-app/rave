use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

/// A queued send. IMAP/SMTP credentials are never stored here — the
/// worker that drains this table holds them in memory, keyed by user.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct OutboxEntry {
    pub id: String,
    pub draft_id: Option<String>,
    pub to_addrs: Vec<String>,
    pub cc_addrs: Vec<String>,
    pub bcc_addrs: Vec<String>,
    pub subject: String,
    pub text_body: String,
    pub html_body: Option<String>,
    pub in_reply_to: Option<String>,
    pub references_hdr: Option<String>,
    pub from_identity_id: Option<i64>,
    /// JSON-encoded `PgpSendRequest`, if the message was queued with PGP
    /// params: with a signed or encrypted body, its attachments too, so only
    /// the worker has it (`get`, `list_due`); never in the API's list.
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "ts-export", ts(skip))]
    pub pgp_json: Option<String>,
    /// Queued signed or encrypted (OpenPGP).
    pub pgp: bool,
    pub state: String,
    pub fail_reason: Option<String>,
    pub attempt_count: i64,
    pub created_at: String,
    pub send_after: String,
    /// Scheduled by the user for a chosen time ("Send later"), not just
    /// waiting out the undo-send delay.
    pub scheduled: bool,
    /// UID of the entry's draft in the Drafts folder, so the message list can
    /// show that draft as scheduled. Filled in by the outbox list route.
    pub draft_uid: Option<u32>,
    /// The iCalendar part of a calendar invitation, update or cancellation
    /// (V156, `crate::calendar::scheduling`): sent as `text/calendar`.
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "ts-export", ts(skip))]
    pub calendar: Option<String>,
}

/// Fields needed to enqueue a new send. `id` and `send_after` are supplied
/// by the caller (route handler) since they depend on a fresh UUID and the
/// user's `undo_send_delay` preference.
pub struct NewOutboxEntry<'a> {
    pub id: &'a str,
    pub draft_id: Option<&'a str>,
    pub to_addrs: &'a [String],
    pub cc_addrs: &'a [String],
    pub bcc_addrs: &'a [String],
    pub subject: &'a str,
    pub text_body: &'a str,
    pub html_body: Option<&'a str>,
    pub in_reply_to: Option<&'a str>,
    pub references_hdr: Option<&'a str>,
    pub from_identity_id: Option<i64>,
    pub pgp_json: Option<&'a str>,
    pub send_after: &'a str,
    pub scheduled: bool,
    /// See [`OutboxEntry::calendar`].
    pub calendar: Option<&'a str>,
}

const SELECT_COLUMNS: &str = "id, draft_id, to_addrs, cc_addrs, bcc_addrs, subject, text_body, \
     html_body, in_reply_to, references_hdr, from_identity_id, pgp_json, state, fail_reason, \
     attempt_count, created_at, send_after, scheduled, pgp_json IS NOT NULL, calendar";

/// The same without the PGP body (up to 128 MB with attachments): for the
/// Outbox list, refreshed on every change.
const LIST_COLUMNS: &str = "id, draft_id, to_addrs, cc_addrs, bcc_addrs, subject, text_body, \
     html_body, in_reply_to, references_hdr, from_identity_id, NULL, state, fail_reason, \
     attempt_count, created_at, send_after, scheduled, pgp_json IS NOT NULL, NULL";

fn row_to_entry(row: &rusqlite::Row) -> rusqlite::Result<OutboxEntry> {
    let to_json: String = row.get(2)?;
    let cc_json: String = row.get(3)?;
    let bcc_json: String = row.get(4)?;
    Ok(OutboxEntry {
        id: row.get(0)?,
        draft_id: row.get(1)?,
        to_addrs: serde_json::from_str(&to_json).unwrap_or_default(),
        cc_addrs: serde_json::from_str(&cc_json).unwrap_or_default(),
        bcc_addrs: serde_json::from_str(&bcc_json).unwrap_or_default(),
        subject: row.get(5)?,
        text_body: row.get(6)?,
        html_body: row.get(7)?,
        in_reply_to: row.get(8)?,
        references_hdr: row.get(9)?,
        from_identity_id: row.get(10)?,
        pgp_json: row.get(11)?,
        state: row.get(12)?,
        fail_reason: row.get(13)?,
        attempt_count: row.get(14)?,
        created_at: row.get(15)?,
        send_after: row.get(16)?,
        scheduled: row.get(17)?,
        pgp: row.get(18)?,
        draft_uid: None,
        calendar: row.get(19)?,
    })
}

/// Insert a new outbox entry in the `scheduled` state.
pub fn enqueue(conn: &Connection, entry: &NewOutboxEntry) -> Result<OutboxEntry, String> {
    let to_json = serde_json::to_string(entry.to_addrs).map_err(|e| e.to_string())?;
    let cc_json = serde_json::to_string(entry.cc_addrs).map_err(|e| e.to_string())?;
    let bcc_json = serde_json::to_string(entry.bcc_addrs).map_err(|e| e.to_string())?;

    conn.execute(
        "INSERT INTO outbox (id, draft_id, to_addrs, cc_addrs, bcc_addrs, subject, text_body,
                              html_body, in_reply_to, references_hdr, from_identity_id, pgp_json,
                              send_after, scheduled, calendar)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            entry.id,
            entry.draft_id,
            to_json,
            cc_json,
            bcc_json,
            entry.subject,
            entry.text_body,
            entry.html_body,
            entry.in_reply_to,
            entry.references_hdr,
            entry.from_identity_id,
            entry.pgp_json,
            entry.send_after,
            entry.scheduled,
            entry.calendar,
        ],
    )
    .map_err(|e| format!("Failed to enqueue outbox entry: {e}"))?;

    get(conn, entry.id)?.ok_or_else(|| "Outbox entry vanished immediately after insert".to_string())
}

pub fn get(conn: &Connection, id: &str) -> Result<Option<OutboxEntry>, String> {
    conn.query_row(
        &format!("SELECT {SELECT_COLUMNS} FROM outbox WHERE id = ?1"),
        params![id],
        row_to_entry,
    )
    .optional()
    .map_err(|e| format!("Failed to load outbox entry: {e}"))
}

/// List entries visible in the Outbox UI: everything still scheduled
/// (including ones mid-retry) or permanently failed. Sent entries are
/// deleted on success and never appear here.
pub fn list_visible(conn: &Connection) -> Result<Vec<OutboxEntry>, String> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {LIST_COLUMNS} FROM outbox WHERE state IN ('scheduled', 'sending', 'failed') \
             ORDER BY scheduled ASC, send_after ASC, created_at ASC"
        ))
        .map_err(|e| format!("Failed to prepare outbox list query: {e}"))?;
    let rows = stmt
        .query_map([], row_to_entry)
        .map_err(|e| format!("Failed to list outbox entries: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to read outbox entries: {e}"))
}

/// Entries due for a send attempt right now.
pub fn list_due(conn: &Connection, now: &str) -> Result<Vec<OutboxEntry>, String> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {SELECT_COLUMNS} FROM outbox WHERE state = 'scheduled' AND send_after <= ?1 \
             ORDER BY send_after ASC"
        ))
        .map_err(|e| format!("Failed to prepare due-entries query: {e}"))?;
    let rows = stmt
        .query_map(params![now], row_to_entry)
        .map_err(|e| format!("Failed to list due outbox entries: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to read due outbox entries: {e}"))
}

/// Earliest `send_after` among still-scheduled entries, so the worker knows
/// how long it can sleep before the next one comes due.
pub fn next_send_after(conn: &Connection) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT MIN(send_after) FROM outbox WHERE state = 'scheduled'",
        [],
        |row| row.get(0),
    )
    .map_err(|e| format!("Failed to query next send_after: {e}"))
}

/// Claim a due entry for sending. False when it is gone or no longer
/// scheduled (cancelled, or replaced by sending its draft again), in which
/// case the worker must not send it.
pub fn mark_sending(conn: &Connection, id: &str) -> Result<bool, String> {
    let changed = conn
        .execute("UPDATE outbox SET state = 'sending' WHERE id = ?1 AND state = 'scheduled'", params![id])
        .map_err(|e| format!("Failed to mark outbox entry sending: {e}"))?;
    Ok(changed > 0)
}

/// What became of a draft's queued sends when it is sent again.
#[derive(Debug, PartialEq)]
pub enum DraftResend {
    /// Ids of the queued (scheduled or failed) sends that were removed.
    Cancelled(Vec<String>),
    /// A send of this draft is in flight right now; nothing may be sent again.
    Sending,
}

/// Before a draft is sent (or queued) again: remove its earlier queued sends,
/// so a draft that was scheduled with "Send later" and then sent from Drafts
/// goes only once. Deleting first and then looking for an in-flight send is
/// race-free with [`mark_sending`], which only claims entries still here.
pub fn cancel_for_draft(conn: &Connection, draft_id: &str) -> Result<DraftResend, String> {
    let mut stmt = conn
        .prepare("DELETE FROM outbox WHERE draft_id = ?1 AND state IN ('scheduled', 'failed') RETURNING id")
        .map_err(|e| format!("Failed to prepare draft cancel: {e}"))?;
    let ids = stmt
        .query_map(params![draft_id], |row| row.get::<_, String>(0))
        .map_err(|e| format!("Failed to cancel queued sends of draft: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to read cancelled ids: {e}"))?;
    let sending: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM outbox WHERE draft_id = ?1 AND state = 'sending')",
            params![draft_id],
            |row| row.get(0),
        )
        .map_err(|e| format!("Failed to check in-flight sends: {e}"))?;
    Ok(if sending { DraftResend::Sending } else { DraftResend::Cancelled(ids) })
}

/// Transient failure: bump the attempt count and reschedule for `next_send_after`,
/// staying in `scheduled` so a restart naturally resumes it.
pub fn mark_retry(conn: &Connection, id: &str, next_send_after: &str, reason: &str) -> Result<(), String> {
    conn.execute(
        "UPDATE outbox SET state = 'scheduled', send_after = ?2, attempt_count = attempt_count + 1,
                            fail_reason = ?3
         WHERE id = ?1",
        params![id, next_send_after, reason],
    )
    .map_err(|e| format!("Failed to reschedule outbox entry: {e}"))?;
    Ok(())
}

/// Why an entry that was `sending` when Rave stopped is now `failed`.
pub const INTERRUPTED_REASON: &str =
    "Sending was interrupted when Rave stopped, so it may have gone out: check Sent before sending it again.";

/// Entries left `sending` by a worker that stopped mid-send (Rave restarted
/// or crashed, the user's worker was stopped). No worker is sending them, so
/// they would stay in the Outbox for good; nobody knows whether the server
/// took the message, so they become `failed` for the user to check and
/// resend rather than going out again on their own. Returns their ids.
/// Only for a worker that is starting: the user's previous one is gone.
pub fn fail_interrupted(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("UPDATE outbox SET state = 'failed', fail_reason = ?1 WHERE state = 'sending' RETURNING id")
        .map_err(|e| format!("Failed to prepare interrupted-send recovery: {e}"))?;
    let ids = stmt
        .query_map(params![INTERRUPTED_REASON], |row| row.get::<_, String>(0))
        .map_err(|e| format!("Failed to recover interrupted sends: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Failed to read interrupted sends: {e}"))?;
    Ok(ids)
}

pub fn mark_failed(conn: &Connection, id: &str, reason: &str) -> Result<(), String> {
    conn.execute(
        "UPDATE outbox SET state = 'failed', fail_reason = ?2 WHERE id = ?1",
        params![id, reason],
    )
    .map_err(|e| format!("Failed to mark outbox entry failed: {e}"))?;
    Ok(())
}

/// Delete an entry outright — used both for undo/cancel (state must be
/// `scheduled`, checked by the caller before calling this) and for cleanup
/// after a successful send.
pub fn delete(conn: &Connection, id: &str) -> Result<bool, String> {
    let changed = conn
        .execute("DELETE FROM outbox WHERE id = ?1", params![id])
        .map_err(|e| format!("Failed to delete outbox entry: {e}"))?;
    Ok(changed > 0)
}

/// "Send now" on a scheduled entry: bring its send time forward to `now`.
/// Only entries still waiting are affected (not one already being sent).
pub fn send_now(conn: &Connection, id: &str, now: &str) -> Result<bool, String> {
    let changed = conn
        .execute(
            "UPDATE outbox SET send_after = ?2 WHERE id = ?1 AND state = 'scheduled' AND send_after > ?2",
            params![id, now],
        )
        .map_err(|e| format!("Failed to bring outbox entry forward: {e}"))?;
    Ok(changed > 0)
}

/// Whether the user has mail scheduled for later that is still waiting to
/// go. The background watch keeps the login and the outbox worker alive
/// while this holds, so the message goes on time with no client open.
pub fn has_scheduled(conn: &Connection) -> Result<bool, String> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM outbox WHERE state = 'scheduled')",
        [],
        |row| row.get(0),
    )
    .map_err(|e| format!("Failed to query scheduled outbox entries: {e}"))
}

/// User-triggered retry of a permanently failed entry: reset it back to
/// `scheduled` with a fresh attempt count so the backoff schedule restarts.
pub fn requeue(conn: &Connection, id: &str, send_after: &str) -> Result<bool, String> {
    let changed = conn
        .execute(
            "UPDATE outbox SET state = 'scheduled', send_after = ?2, attempt_count = 0, fail_reason = NULL
             WHERE id = ?1 AND state = 'failed'",
            params![id, send_after],
        )
        .map_err(|e| format!("Failed to requeue outbox entry: {e}"))?;
    Ok(changed > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::pool::open_test_db;

    fn sample_entry<'a>(id: &'a str, to: &'a [String]) -> NewOutboxEntry<'a> {
        NewOutboxEntry {
            id,
            draft_id: None,
            to_addrs: to,
            cc_addrs: &[],
            bcc_addrs: &[],
            subject: "Hello",
            text_body: "Body",
            html_body: None,
            in_reply_to: None,
            references_hdr: None,
            from_identity_id: None,
            pgp_json: None,
            send_after: "2026-01-01T00:00:05Z",
            scheduled: false,
            calendar: None,
        }
    }

    #[test]
    fn enqueue_and_get_round_trip() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        let entry = enqueue(&conn, &sample_entry("id-1", &to)).unwrap();

        assert_eq!(entry.id, "id-1");
        assert_eq!(entry.to_addrs, to);
        assert_eq!(entry.state, "scheduled");
        assert_eq!(entry.attempt_count, 0);

        let fetched = get(&conn, "id-1").unwrap().unwrap();
        assert_eq!(fetched.subject, "Hello");
    }

    #[test]
    fn the_list_leaves_the_pgp_body_out_and_the_worker_has_it() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        let body = r#"{"mode":"sign","signed_part":"Content-Type: text/plain\r\n\r\nHi\r\n"}"#;
        enqueue(&conn, &NewOutboxEntry { pgp_json: Some(body), ..sample_entry("pgp", &to) }).unwrap();
        enqueue(&conn, &sample_entry("plain", &to)).unwrap();

        let listed = list_visible(&conn).unwrap();
        let pgp = listed.iter().find(|e| e.id == "pgp").unwrap();
        assert!(pgp.pgp);
        assert_eq!(pgp.pgp_json, None);
        assert!(!listed.iter().find(|e| e.id == "plain").unwrap().pgp);
        // Not in what the API sends either.
        let json = serde_json::to_value(pgp).unwrap();
        assert!(json.get("pgp_json").is_none(), "{json}");
        assert_eq!(json["pgp"], true);

        assert_eq!(get(&conn, "pgp").unwrap().unwrap().pgp_json.as_deref(), Some(body));
        let due = list_due(&conn, "2026-01-01T00:00:10Z").unwrap();
        assert_eq!(due.iter().find(|e| e.id == "pgp").unwrap().pgp_json.as_deref(), Some(body));
    }

    #[test]
    fn list_due_respects_send_after() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &sample_entry("id-1", &to)).unwrap();

        assert!(list_due(&conn, "2026-01-01T00:00:00Z").unwrap().is_empty());
        assert_eq!(list_due(&conn, "2026-01-01T00:00:10Z").unwrap().len(), 1);
    }

    #[test]
    fn mark_retry_reschedules_and_bumps_attempt_count() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &sample_entry("id-1", &to)).unwrap();

        mark_retry(&conn, "id-1", "2026-01-01T01:00:00Z", "smtp timeout").unwrap();

        let entry = get(&conn, "id-1").unwrap().unwrap();
        assert_eq!(entry.state, "scheduled");
        assert_eq!(entry.attempt_count, 1);
        assert_eq!(entry.send_after, "2026-01-01T01:00:00Z");
        assert_eq!(entry.fail_reason.as_deref(), Some("smtp timeout"));
    }

    #[test]
    fn mark_failed_sets_state_and_reason() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &sample_entry("id-1", &to)).unwrap();

        mark_failed(&conn, "id-1", "invalid recipient").unwrap();

        let entry = get(&conn, "id-1").unwrap().unwrap();
        assert_eq!(entry.state, "failed");
        assert_eq!(entry.fail_reason.as_deref(), Some("invalid recipient"));
    }

    #[test]
    fn delete_removes_entry() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &sample_entry("id-1", &to)).unwrap();

        assert!(delete(&conn, "id-1").unwrap());
        assert!(get(&conn, "id-1").unwrap().is_none());
        assert!(!delete(&conn, "id-1").unwrap());
    }

    #[test]
    fn requeue_only_affects_failed_entries() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &sample_entry("id-1", &to)).unwrap();

        // Not failed yet — requeue should be a no-op.
        assert!(!requeue(&conn, "id-1", "2026-01-01T02:00:00Z").unwrap());

        mark_failed(&conn, "id-1", "boom").unwrap();
        mark_retry(&conn, "id-1", "2026-01-01T01:00:00Z", "boom").unwrap(); // bump attempt_count via retry path first
        mark_failed(&conn, "id-1", "boom again").unwrap();

        assert!(requeue(&conn, "id-1", "2026-01-01T02:00:00Z").unwrap());
        let entry = get(&conn, "id-1").unwrap().unwrap();
        assert_eq!(entry.state, "scheduled");
        assert_eq!(entry.attempt_count, 0);
        assert!(entry.fail_reason.is_none());
        assert_eq!(entry.send_after, "2026-01-01T02:00:00Z");
    }

    #[test]
    fn list_visible_excludes_nothing_but_sent() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &sample_entry("id-1", &to)).unwrap();
        enqueue(&conn, &sample_entry("id-2", &to)).unwrap();
        mark_failed(&conn, "id-2", "boom").unwrap();

        let visible = list_visible(&conn).unwrap();
        assert_eq!(visible.len(), 2);
    }

    fn scheduled_entry<'a>(id: &'a str, to: &'a [String], send_after: &'a str) -> NewOutboxEntry<'a> {
        NewOutboxEntry { send_after, scheduled: true, ..sample_entry(id, to) }
    }

    #[test]
    fn scheduled_entry_is_due_only_at_its_time() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        let entry = enqueue(&conn, &scheduled_entry("later", &to, "2026-12-07T07:00:00Z")).unwrap();
        assert!(entry.scheduled);
        assert!(has_scheduled(&conn).unwrap());

        // Not due the evening before, nor a second early.
        assert!(list_due(&conn, "2026-12-06T20:00:00Z").unwrap().is_empty());
        assert!(list_due(&conn, "2026-12-07T06:59:59Z").unwrap().is_empty());
        assert_eq!(next_send_after(&conn).unwrap().as_deref(), Some("2026-12-07T07:00:00Z"));

        // Due at and after the chosen time.
        let due = list_due(&conn, "2026-12-07T07:00:00Z").unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "later");
        assert_eq!(list_due(&conn, "2026-12-08T00:00:00Z").unwrap().len(), 1);
    }

    #[test]
    fn scheduled_entry_can_be_cancelled() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &scheduled_entry("later", &to, "2026-12-07T07:00:00Z")).unwrap();

        assert!(delete(&conn, "later").unwrap());
        assert!(!has_scheduled(&conn).unwrap());
        assert!(list_due(&conn, "2026-12-08T00:00:00Z").unwrap().is_empty());
        assert!(list_visible(&conn).unwrap().is_empty());
    }

    #[test]
    fn send_now_makes_a_scheduled_entry_due() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &scheduled_entry("later", &to, "2026-12-07T07:00:00Z")).unwrap();

        assert!(send_now(&conn, "later", "2026-12-04T12:00:00Z").unwrap());
        assert_eq!(list_due(&conn, "2026-12-04T12:00:00Z").unwrap().len(), 1);
        // Already due: nothing to bring forward.
        assert!(!send_now(&conn, "later", "2026-12-04T12:00:00Z").unwrap());

        // Not while it is being sent.
        mark_sending(&conn, "later").unwrap();
        assert!(!send_now(&conn, "later", "2026-12-04T11:00:00Z").unwrap());
        assert!(!has_scheduled(&conn).unwrap());
    }

    #[test]
    fn list_visible_puts_undo_window_entries_before_scheduled_ones() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        enqueue(&conn, &scheduled_entry("monday", &to, "2026-12-07T07:00:00Z")).unwrap();
        enqueue(&conn, &scheduled_entry("tomorrow", &to, "2026-12-05T07:00:00Z")).unwrap();
        enqueue(&conn, &sample_entry("now", &to)).unwrap();

        let ids: Vec<String> = list_visible(&conn).unwrap().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, ["now", "tomorrow", "monday"]);
    }

    #[test]
    fn sending_a_scheduled_draft_again_cancels_the_queued_copy() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        let draft = "0b0d7c1e-7c35-4a8e-9a43-3f0e8c1b2a11";
        enqueue(&conn, &NewOutboxEntry { draft_id: Some(draft), ..scheduled_entry("later", &to, "2026-12-07T07:00:00Z") }).unwrap();
        enqueue(&conn, &scheduled_entry("other", &to, "2026-12-07T07:00:00Z")).unwrap();

        assert_eq!(cancel_for_draft(&conn, draft).unwrap(), DraftResend::Cancelled(vec!["later".to_string()]));
        assert!(get(&conn, "later").unwrap().is_none());
        assert!(get(&conn, "other").unwrap().is_some(), "other messages stay queued");
        // The worker may have listed it as due before: it must not claim it now.
        assert!(!mark_sending(&conn, "later").unwrap());
        assert_eq!(cancel_for_draft(&conn, draft).unwrap(), DraftResend::Cancelled(vec![]));
    }

    #[test]
    fn a_draft_being_sent_cannot_be_sent_again() {
        let conn = open_test_db();
        let to = vec!["bob@example.com".to_string()];
        let draft = "0b0d7c1e-7c35-4a8e-9a43-3f0e8c1b2a11";
        enqueue(&conn, &NewOutboxEntry { draft_id: Some(draft), ..scheduled_entry("later", &to, "2026-12-04T07:00:00Z") }).unwrap();
        assert!(mark_sending(&conn, "later").unwrap());
        assert_eq!(cancel_for_draft(&conn, draft).unwrap(), DraftResend::Sending);
        assert!(get(&conn, "later").unwrap().is_some());
    }
}
