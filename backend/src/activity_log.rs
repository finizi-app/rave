//! The Activity log (#113, Settings → Server → Activity): one log of what
//! Rave did on the user's behalf, filterable by source and kind, each user
//! seeing only their own.
//!
//! - Sources: phase 1 records the connected accounts (`source` "account",
//!   the account's id): fetches (automatic, Fetch now, existing mail,
//!   imports), cleanup at the source by age, mirrored deletions, removing
//!   imported mail at the source, and spam moves at the source. Later phases
//!   add agents (MCP), webhooks and sign-ins with their own source and kinds;
//!   the tables (V153) need no change for that.
//! - Each entry has its job (`kind`), what started it (`trigger`), how it
//!   went (`outcome`), counts and the policy in effect then (`details`), and
//!   for jobs that change mail at the source the messages (subject, sender,
//!   Date, Message-ID: enough to find one after it left the folder; never a
//!   body). A move is "moved" only once the server confirmed it;
//!   a batch cut off by a dropped connection during its move is
//!   "unconfirmed", one the server refused is "failed" (not moved, not a
//!   change at the source), and a message already missing at the source is
//!   "gone", never a move by Rave. Previews are not logged.
//! - Quiet: an automatic check that found nothing is folded into one row per
//!   account, folder and hour (the number of checks, the first and last),
//!   hidden unless asked for. Manual checks, errors and retries always get a
//!   row; a failure that repeats adds to the row of the last one, across a
//!   retry that only got back in (`db::activity_log::note_repeat`), for a
//!   day at most and only with the same trigger. A run that failed the same
//!   way as the last (a spam move refused every minute) folds into it too.
//! - A dropped connection (`is_dropped_connection`) that the next try picks
//!   up again within `RECOVER_WINDOW` is one `recovered` row (the retry, with
//!   the dropped connection's error in `details.dropped`), not a failure and a
//!   retry: servers reset idle connections now and then. When that try fails
//!   too, or comes later, the failure is logged as usual.
//! - Long jobs write their row as `running` first and add the messages after
//!   each confirmed batch; a job dropped mid-run (its task aborted, its
//!   request gone) marks it `interrupted` through its `Watch`, keeping the
//!   batches done; the maintenance pass does the same for rows left running
//!   without an update for `STALE_RUNNING`, a restart for all of them.
//! - A job still under way when its account is removed writes nothing more.
//! - Errors are sanitized: a code the app translates and Rave's own text,
//!   never the other server's raw answer, credentials or message content.
//! - Kept for the user's retention (14 days by default, `user_meta`), expired
//!   by the body-cache maintenance pass every 10 minutes. Removing an account
//!   clears its entries. The fetch ledger is never touched by either.
//! - Recording never fails a job: a failed write is logged as a warning.

use crate::db;
use crate::db::activity_log::{Finish, MessageRow, NewEntry};
use crate::db::fetch_accounts::FetchAccount;
use crate::fetch::FetchError;

pub mod source {
    /// A connected account (id: the account's id).
    pub const ACCOUNT: &str = "account";
    /// The calendar's invitations (id: '', the event's title as the folder).
    pub const CALENDAR: &str = "calendar";
}

/// Jobs.
pub mod kind {
    pub const FETCH: &str = "fetch";
    /// Existing mail of the last N days, fetched once.
    pub const BACKFILL: &str = "backfill";
    /// Import the whole account (or its folders).
    pub const IMPORT: &str = "import";
    /// Cleanup at the source by age.
    pub const CLEANUP: &str = "cleanup";
    /// Deletions here mirrored to the source.
    pub const MIRROR: &str = "mirror";
    /// Imported mail removed at the source.
    pub const IMPORT_CLEANUP: &str = "import_cleanup";
    /// Moves into or out of the spam folder at the source.
    pub const SPAM: &str = "spam";
    /// Invitations, updates or cancellations Rave mailed to a meeting's guests.
    pub const INVITATIONS: &str = "invitations";
    /// An answer, update or cancellation that came by mail, applied to an
    /// event (or refused: wrong sender).
    pub const CALENDAR_MAIL: &str = "calendar_mail";
    // "quiet": uneventful automatic checks, one row per hour
    // (`db::activity_log::note_quiet`).
}

/// What started a job.
pub mod trigger {
    /// Rave on its own (IDLE, the 5-minute poll, after a fetch).
    pub const AUTO: &str = "auto";
    /// The user asked (Fetch now, Clean up now, Start).
    pub const MANUAL: &str = "manual";
    /// A schedule (the daily cleanup).
    pub const SCHEDULE: &str = "schedule";
    /// After a failure.
    pub const RETRY: &str = "retry";
    /// A job going on after a wait or a restart.
    pub const RESUME: &str = "resume";
    /// The user moved mail here (into or out of Junk).
    pub const LOCAL_MOVE: &str = "local_move";
    /// Saving the account's settings (e.g. fetch the last N days).
    pub const SETTINGS: &str = "settings";
}

pub mod outcome {
    pub const RUNNING: &str = "running";
    pub const OK: &str = "ok";
    pub const FAILED: &str = "failed";
    /// Cut off partway (a dropped connection, a restart): what was confirmed stays listed.
    pub const INTERRUPTED: &str = "interrupted";
    /// Stopped by the user.
    pub const STOPPED: &str = "stopped";
    /// Waiting to go on (`retry_at`).
    pub const WAITING: &str = "waiting";
    /// Could not run (no trash folder, no safe move).
    pub const BLOCKED: &str = "blocked";
    /// A retry that worked right after the connection dropped (the dropped
    /// connection is in `details.dropped`).
    pub const RECOVERED: &str = "recovered";
}

/// How soon a retry must work for a dropped connection to count as recovered.
pub const RECOVER_WINDOW: i64 = 5 * 60;

/// The summary of a `recovered` entry (searchable; the app shows its own text).
pub const RECOVERED_SUMMARY: &str = "Reconnected after the connection dropped";

/// Whether a failure is the connection dropping or the server not answering
/// (reset, lost, unreachable, timed out): worth one quiet retry before it is
/// shown. A rejected login, a refused port, TLS or what the server answered
/// are not.
pub fn is_dropped_connection(e: &FetchError) -> bool {
    use crate::error::codes;
    e.code == codes::SERVER_UNREACHABLE || e.code == codes::SERVER_TIMEOUT
}

/// `entry` (a retry that worked) as `recovered` from the dropped connection
/// `e` of `dropped_at`, the error kept in `details.dropped`.
pub fn recovered(mut entry: NewEntry, e: &FetchError, dropped_at: i64) -> NewEntry {
    let (code, text) = sanitize(e);
    entry.outcome = outcome::RECOVERED.into();
    entry.summary = RECOVERED_SUMMARY.into();
    if !entry.details.is_object() {
        entry.details = serde_json::json!({});
    }
    entry.details["dropped"] = serde_json::json!({ "at": dropped_at, "error_code": code, "error": text });
    entry
}

/// What happened to a listed message.
pub mod status {
    /// Moved, confirmed by the server.
    pub const MOVED: &str = "moved";
    /// The move was sent but not confirmed (the connection broke).
    pub const UNCONFIRMED: &str = "unconfirmed";
    /// The server refused the move (a tagged NO, an answer out of step): not moved.
    pub const FAILED: &str = "failed";
    /// Already missing at the source: nothing was moved.
    pub const GONE: &str = "gone";
    /// Another message with that Message-ID: left there.
    pub const DIFFERENT: &str = "different";
    /// Several messages matched: all left there.
    pub const AMBIGUOUS: &str = "ambiguous";
    /// Already where it was to go.
    pub const UNCHANGED: &str = "unchanged";
}

/// The status of messages whose move ended in `e`: unconfirmed only when
/// the connection dropped (the server may have moved them before its
/// answer was lost); a refusal or any other answer means they were not moved.
pub fn move_failed(e: &FetchError) -> &'static str {
    if is_dropped_connection(e) {
        status::UNCONFIRMED
    } else {
        status::FAILED
    }
}

/// Longest subject, sender or error text kept.
const MAX_TEXT: usize = 300;

/// Without control characters, clipped.
pub fn clean(text: &str) -> String {
    let t: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let t = t.trim();
    match t.char_indices().nth(MAX_TEXT) {
        Some((at, _)) => format!("{}…", &t[..at]),
        None => t.to_string(),
    }
}

/// A failure as the log keeps it: its code and Rave's own text. The other
/// server's answers (protocol errors, refusals in `detail`) are left out.
pub fn sanitize(e: &FetchError) -> (Option<String>, Option<String>) {
    use crate::fetch::codes;
    let text = match e.code {
        codes::PROTOCOL => "The other server answered something unexpected".to_string(),
        codes::FOLDER_MISSING => match &e.detail {
            Some(f) => format!("{} ({})", e.message, f),
            None => e.message.clone(),
        },
        _ => e.message.clone(),
    };
    (Some(e.code.to_string()), Some(clean(&text)))
}

/// The error code of a job that could not run (`mirror::blocked`): the
/// app translates it like the account's own errors.
pub fn blocked_code(why: &str) -> String {
    use crate::db::fetch_accounts::mirror::blocked;
    use crate::fetch::codes;
    match why {
        blocked::NO_MOVE => codes::MOVE_UNSUPPORTED,
        blocked::TRASH_MISSING => codes::TRASH_MISSING,
        _ => codes::NO_TRASH,
    }
    .to_string()
}

/// A message listed under an entry.
pub fn message(status: &str, from: Option<&str>, to: Option<&str>, subject: &str, sender: &str, date: &str, message_id: Option<&str>) -> MessageRow {
    MessageRow {
        status: status.to_string(),
        from_folder: from.map(str::to_string),
        to_folder: to.map(str::to_string),
        subject: clean(subject),
        sender: clean(sender),
        date: clean(date),
        message_id: message_id.map(clean),
    }
}

/// A new entry of a connected account.
pub fn account_entry(account: &FetchAccount, kind: &str, trigger: &str, outcome: &str) -> NewEntry {
    NewEntry {
        source: source::ACCOUNT.into(),
        source_id: account.id.to_string(),
        source_name: account.name.clone(),
        kind: kind.into(),
        trigger: trigger.into(),
        outcome: outcome.into(),
        checks: 1,
        details: serde_json::json!({}),
        ..NewEntry::default()
    }
}

/// `entry` with a failure.
pub fn failed(mut entry: NewEntry, e: &FetchError) -> NewEntry {
    let (code, text) = sanitize(e);
    entry.outcome = outcome::FAILED.into();
    entry.error_code = code;
    entry.error = text;
    entry
}

fn warn(e: &str) {
    tracing::warn!(error = %e, "Activity log: could not record");
}

/// Whether the entry's source is still there: a job that was under way
/// when its account was removed must not log anything after the account's
/// entries were cleared. Sources other than accounts always are.
fn source_exists(conn: &rusqlite::Connection, entry: &NewEntry) -> Result<bool, String> {
    if entry.source != source::ACCOUNT {
        return Ok(true);
    }
    let Ok(id) = entry.source_id.parse::<i64>() else { return Ok(false) };
    account_exists(conn, id)
}

fn account_exists(conn: &rusqlite::Connection, id: i64) -> Result<bool, String> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM fetch_accounts WHERE id = ?1)", [id], |r| r.get(0))
        .map_err(|e| format!("Activity log: source: {e}"))
}

/// Write an entry; its id, or `None` when that failed (warned) or its
/// account is gone.
pub async fn record(dbm: &db::pool::DbPoolManager, user: &str, entry: NewEntry) -> Option<i64> {
    let at = crate::fetch::now();
    let written = db::pool::with_user_db(dbm, user, move |c| {
        if !source_exists(c, &entry)? {
            return Ok(None);
        }
        db::activity_log::insert(c, &entry, at).map(Some)
    })
    .await;
    match written {
        Ok(id) => id,
        Err(e) => {
            warn(&e);
            None
        }
    }
}

/// A failed automatic attempt (see `db::activity_log::note_repeat`).
pub async fn record_failure(dbm: &db::pool::DbPoolManager, user: &str, entry: NewEntry) {
    record_repeat_at(dbm, user, entry, crate::fetch::now()).await;
}

/// Something that may repeat what was logged last (a failed attempt, a
/// retry that only got back in), made at `at` (an attempt held back until
/// its retry keeps its own time): folded into its row by
/// `db::activity_log::note_repeat`.
pub async fn record_repeat_at(dbm: &db::pool::DbPoolManager, user: &str, entry: NewEntry, at: i64) {
    let written = db::pool::with_user_db(dbm, user, move |c| {
        if source_exists(c, &entry)? {
            db::activity_log::note_repeat(c, &entry, at)?;
        }
        Ok(())
    })
    .await;
    if let Err(e) = written {
        warn(&e);
    }
}

/// An uneventful automatic check of an account's folder.
pub async fn record_quiet(dbm: &db::pool::DbPoolManager, user: &str, account: &FetchAccount, folder: &str) {
    let (id, name, folder, at) = (account.id, account.name.clone(), folder.to_string(), crate::fetch::now());
    let details = serde_json::json!({});
    let written = db::pool::with_user_db(dbm, user, move |c| {
        if !account_exists(c, id)? {
            return Ok(());
        }
        db::activity_log::note_quiet(c, source::ACCOUNT, &id.to_string(), &name, &folder, &details, at)
    })
    .await;
    if let Err(e) = written {
        warn(&e);
    }
}

/// A `running` entry's watch: dropped before `done` (the job's future was
/// dropped mid-run: its account's settings changed, the user's tasks
/// stopped, a batch restarted), it ends the entry as `interrupted`, keeping
/// the batches confirmed so far. Only an entry still running is changed, so
/// one finished without `done` is left as it is. The maintenance pass
/// catches what this misses (`mark_stale_interrupted`).
pub struct Watch {
    dbm: std::sync::Arc<db::pool::DbPoolManager>,
    user: String,
    entry: Option<i64>,
}

impl Watch {
    pub fn new(dbm: &std::sync::Arc<db::pool::DbPoolManager>, user: &str, entry: Option<i64>) -> Self {
        Watch { dbm: std::sync::Arc::clone(dbm), user: user.to_string(), entry }
    }

    /// The entry was finished: nothing to do on drop.
    pub fn done(&mut self) {
        self.entry = None;
    }
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch").field("entry", &self.entry).finish()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let Some(id) = self.entry.take() else { return };
        // Without a runtime (shutting down) the next start marks it.
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let (dbm, user) = (std::sync::Arc::clone(&self.dbm), std::mem::take(&mut self.user));
        rt.spawn(async move {
            let at = crate::fetch::now();
            if let Err(e) = db::pool::with_user_db(&dbm, &user, move |c| db::activity_log::interrupt(c, id, at)).await {
                warn(&e);
            }
        });
    }
}

/// List messages under an entry (nothing when it was not written).
pub async fn add_messages(dbm: &db::pool::DbPoolManager, user: &str, entry: Option<i64>, rows: Vec<MessageRow>) {
    let Some(id) = entry else { return };
    if rows.is_empty() {
        return;
    }
    let at = crate::fetch::now();
    if let Err(e) = db::pool::with_user_db(dbm, user, move |c| db::activity_log::add_messages(c, id, &rows, at)).await {
        warn(&e);
    }
}

/// `finish`, folding a failure that changed nothing into the previous
/// entry of the job when it repeats it (`db::activity_log::finish_folded`).
pub async fn finish_folded(dbm: &db::pool::DbPoolManager, user: &str, entry: Option<i64>, f: Finish) {
    let Some(id) = entry else { return };
    let at = crate::fetch::now();
    if let Err(e) = db::pool::with_user_db(dbm, user, move |c| db::activity_log::finish_folded(c, id, &f, at)).await {
        warn(&e);
    }
}

/// End (or update) an entry that was started.
pub async fn finish(dbm: &db::pool::DbPoolManager, user: &str, entry: Option<i64>, f: Finish) {
    let Some(id) = entry else { return };
    let at = crate::fetch::now();
    if let Err(e) = db::pool::with_user_db(dbm, user, move |c| db::activity_log::finish(c, id, &f, at)).await {
        warn(&e);
    }
}

/// How a started entry ended, from its result: a failure after confirmed
/// changes is "interrupted" (the batches done stay listed).
pub fn finish_from(result: Result<(), &FetchError>, changed: bool, details: serde_json::Value) -> Finish {
    match result {
        Ok(()) => Finish { outcome: outcome::OK.into(), details: Some(details), ..Finish::default() },
        Err(e) => {
            let (code, text) = sanitize(e);
            Finish {
                outcome: if changed { outcome::INTERRUPTED } else { outcome::FAILED }.into(),
                error_code: code,
                error: text,
                retry_at: None,
                details: Some(details),
            }
        }
    }
}

/// Expire a user's entries older than their retention.
pub async fn expire(dbm: &db::pool::DbPoolManager, user: &str) {
    let now = crate::fetch::now();
    let result = db::pool::with_user_db(dbm, user, move |c| {
        let days = db::activity_log::retention_days(c)?;
        db::activity_log::expire(c, now - i64::from(days) * 86_400)
    })
    .await;
    match result {
        Ok(0) => {}
        Ok(n) => tracing::debug!(expired = n, "Activity log: old entries expired"),
        Err(e) => tracing::debug!(error = %e, "Activity log: expiry failed"),
    }
}

/// After a restart: what was still running was cut off.
pub async fn mark_interrupted(dbm: &db::pool::DbPoolManager, user: &str) {
    let at = crate::fetch::now();
    if let Err(e) = db::pool::with_user_db(dbm, user, move |c| db::activity_log::mark_interrupted(c, i64::MAX, at)).await {
        warn(&e);
    }
}

/// A running entry not updated for this long was left behind by its job
/// (each confirmed batch updates it).
pub const STALE_RUNNING: i64 = 15 * 60;

/// The maintenance pass's backstop for `Watch`: entries running without an
/// update for `STALE_RUNNING` are shown as interrupted.
pub async fn mark_stale_interrupted(dbm: &db::pool::DbPoolManager, user: &str) {
    let at = crate::fetch::now();
    match db::pool::with_user_db(dbm, user, move |c| db::activity_log::mark_interrupted(c, at - STALE_RUNNING, at)).await {
        Ok(0) => {}
        Ok(n) => tracing::debug!(entries = n, "Activity log: entries left running marked interrupted"),
        Err(e) => warn(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::codes;

    #[test]
    fn errors_keep_only_rave_text() {
        let raw = FetchError::new(codes::PROTOCOL, "NO [AUTHENTICATIONFAILED] user alice@example.com pass hunter2");
        let (code, text) = sanitize(&raw);
        assert_eq!(code.as_deref(), Some(codes::PROTOCOL));
        assert!(!text.unwrap().contains("hunter2"));
        let refused = FetchError::new(codes::DELIVERY_FAILED, "Delivery over LMTP failed").with_detail("550 5.1.1 <alice@example.com> raw reply");
        assert_eq!(sanitize(&refused).1.as_deref(), Some("Delivery over LMTP failed"));
        let missing = FetchError::new(codes::FOLDER_MISSING, "A folder is missing at the source").with_detail("INBOX");
        assert_eq!(sanitize(&missing).1.as_deref(), Some("A folder is missing at the source (INBOX)"));
    }

    #[test]
    fn only_a_dropped_connection_waits_for_its_retry() {
        use crate::error::codes as server;
        assert!(is_dropped_connection(&FetchError::new(server::SERVER_UNREACHABLE, "Connection reset by peer")));
        assert!(is_dropped_connection(&FetchError::new(server::SERVER_TIMEOUT, "timed out")));
        for code in [codes::AUTH_FAILED, codes::PROTOCOL, codes::HOST_NOT_ALLOWED, codes::FOLDER_MISSING, server::SERVER_TLS_FAILED, server::SERVER_CONNECTION_REFUSED] {
            assert!(!is_dropped_connection(&FetchError::new(code, "x")), "{code}");
        }
    }

    #[test]
    fn a_recovered_entry_keeps_the_dropped_connection_in_its_details() {
        let entry = NewEntry { outcome: outcome::OK.into(), details: serde_json::json!({ "counts": { "fetched": 2 } }), ..NewEntry::default() };
        let e = FetchError::new(crate::error::codes::SERVER_UNREACHABLE, "Could not reach the mail server");
        let r = recovered(entry, &e, 1234);
        assert_eq!((r.outcome.as_str(), r.summary.as_str()), (outcome::RECOVERED, RECOVERED_SUMMARY));
        assert_eq!((r.error_code, r.error), (None, None), "not shown as an error");
        assert_eq!(r.details["counts"]["fetched"], 2);
        assert_eq!(r.details["dropped"]["at"], 1234);
        assert_eq!(r.details["dropped"]["error_code"], "SERVER_UNREACHABLE");
        assert_eq!(r.details["dropped"]["error"], "Could not reach the mail server");
    }

    #[test]
    fn text_is_clipped_and_without_control_characters() {
        assert_eq!(clean("a\r\nb\tc"), "a  b c");
        let long = "x".repeat(1000);
        assert_eq!(clean(&long).chars().count(), MAX_TEXT + 1);
    }
}
