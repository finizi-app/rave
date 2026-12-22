//! The Activity log's tables (V153, see `crate::activity_log`): entries,
//! the messages they changed at the source, the hourly summaries of quiet
//! checks, expiry and the retention setting.

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;

fn err(what: &'static str) -> impl Fn(rusqlite::Error) -> String {
    move |e| format!("Activity log: {what}: {e}")
}

/// Retention in days (Settings → Server → Activity), in `user_meta`.
const META_RETENTION: &str = "activity.retention_days";
pub const DEFAULT_RETENTION_DAYS: u32 = 14;
pub const MAX_RETENTION_DAYS: u32 = 365;
/// Messages kept per entry (a cleanup moves at most 2000 a run).
pub const MAX_MESSAGES_PER_ENTRY: i64 = 5000;
/// How long a row takes the repeats of what it records (`note_repeat`):
/// an outage longer than this starts a new row, so the log, ordered by when
/// an entry started, shows it again near its end.
pub const FOLD_SPAN: i64 = 86_400;

/// A new entry.
#[derive(Debug, Clone, Default)]
pub struct NewEntry {
    pub source: String,
    pub source_id: String,
    pub source_name: String,
    pub kind: String,
    pub trigger: String,
    pub outcome: String,
    /// `None`: no folder (stored as '').
    pub folder: Option<String>,
    pub summary: String,
    pub changes: u32,
    pub checks: u32,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub retry_at: Option<i64>,
    pub details: serde_json::Value,
}

impl NewEntry {
    /// The folder as stored: '' for none.
    fn folder_key(&self) -> &str {
        self.folder.as_deref().unwrap_or("")
    }

    /// Changes nothing and counts nothing above zero (see `Latest::bare`).
    fn bare(&self) -> bool {
        self.changes == 0 && self.details.get("counts").and_then(|c| c.as_object()).is_none_or(|c| c.values().all(|v| v.as_f64().is_none_or(|n| n <= 0.0)))
    }
}

/// A message an entry changed (or tried to) at the source.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MessageRow {
    pub status: String,
    pub from_folder: Option<String>,
    pub to_folder: Option<String>,
    pub subject: String,
    pub sender: String,
    pub date: String,
    pub message_id: Option<String>,
}

/// An entry as the API gives it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub id: i64,
    pub at: i64,
    pub last_at: i64,
    pub source: String,
    pub source_id: String,
    pub source_name: String,
    pub kind: String,
    pub trigger: String,
    pub outcome: String,
    pub folder: Option<String>,
    pub summary: String,
    pub changes: u32,
    pub checks: u32,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub retry_at: Option<i64>,
    pub details: serde_json::Value,
    /// Messages listed under it (expandable).
    pub messages: u32,
}

/// What the log is filtered by.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// (source, source id); an empty id: any of that source.
    pub source: Option<(String, String)>,
    pub kinds: Vec<String>,
    pub outcomes: Vec<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
    /// Only entries that changed something at the source.
    pub changes: bool,
    /// Show the hourly summaries of quiet checks too.
    pub quiet: bool,
    /// Words in a listed message's subject or sender (or the entry's summary).
    pub text: Option<String>,
    /// Older than this (at, id): the next page.
    pub before: Option<(i64, i64)>,
    pub limit: u32,
}

/// One page, newest first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// The cursor of the next page ("<at>:<id>"), if there is one.
    pub next: Option<String>,
}

pub fn insert(conn: &Connection, e: &NewEntry, at: i64) -> Result<i64, String> {
    conn.execute(
        "INSERT INTO activity_log (at, last_at, source, source_id, source_name, kind, trigger, outcome, folder, summary,
                                   changes, checks, error_code, error, retry_at, details)
         VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            at,
            e.source,
            e.source_id,
            e.source_name,
            e.kind,
            e.trigger,
            e.outcome,
            e.folder_key(),
            e.summary,
            e.changes,
            e.checks.max(1),
            e.error_code,
            e.error,
            e.retry_at,
            e.details.to_string()
        ],
    )
    .map_err(err("insert"))?;
    Ok(conn.last_insert_rowid())
}

/// How an entry that was started ends (or stands now).
#[derive(Debug, Clone, Default)]
pub struct Finish {
    pub outcome: String,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub retry_at: Option<i64>,
    /// Merged into the details written at the start (JSON merge patch:
    /// its keys replace theirs).
    pub details: Option<serde_json::Value>,
}

pub fn finish(conn: &Connection, id: i64, f: &Finish, at: i64) -> Result<(), String> {
    conn.execute(
        "UPDATE activity_log SET outcome = ?2, error_code = ?3, error = ?4, retry_at = ?5, last_at = ?6,
                details = CASE WHEN ?7 IS NULL THEN details ELSE json_patch(details, ?7) END
         WHERE id = ?1",
        params![id, f.outcome, f.error_code, f.error, f.retry_at, at, f.details.as_ref().map(|d| d.to_string())],
    )
    .map(|_| ())
    .map_err(err("finish"))
}

/// List messages under an entry; the moved ones count as changes at the source.
pub fn add_messages(conn: &Connection, entry_id: i64, rows: &[MessageRow], at: i64) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    // Gone meanwhile (its account removed): nothing to list them under.
    let have: Option<i64> = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM activity_log_messages WHERE entry_id = ?1) FROM activity_log WHERE id = ?1",
            [entry_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(err("count messages"))?;
    let Some(have) = have else { return Ok(()) };
    let room = (MAX_MESSAGES_PER_ENTRY - have).max(0) as usize;
    let moved = rows.iter().filter(|m| m.status == "moved").count() as i64;
    crate::db::write_atomic(conn, |tx| {
        let mut st = tx
            .prepare(
                "INSERT INTO activity_log_messages (entry_id, status, from_folder, to_folder, subject, sender, date, message_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .map_err(err("add messages"))?;
        for m in rows.iter().take(room) {
            st.execute(params![entry_id, m.status, m.from_folder, m.to_folder, m.subject, m.sender, m.date, m.message_id])
                .map_err(err("add messages"))?;
        }
        tx.execute("UPDATE activity_log SET changes = changes + ?2, last_at = ?3 WHERE id = ?1", params![entry_id, moved, at])
            .map_err(err("add messages"))?;
        Ok(())
    })
}

/// An uneventful automatic check of a source's folder: one row per hour,
/// counting the checks and keeping the first and last time.
pub fn note_quiet(conn: &Connection, source: &str, source_id: &str, source_name: &str, folder: &str, details: &serde_json::Value, at: i64) -> Result<(), String> {
    conn.execute(
        "INSERT INTO activity_log (at, last_at, source, source_id, source_name, kind, trigger, outcome, folder, checks, bucket, details)
         VALUES (?1, ?1, ?2, ?3, ?4, 'quiet', 'auto', 'ok', ?5, 1, ?6, ?7)
         ON CONFLICT (source, source_id, folder, bucket) WHERE kind = 'quiet'
         DO UPDATE SET checks = checks + 1, last_at = excluded.last_at, source_name = excluded.source_name",
        params![at, source, source_id, source_name, folder, at.div_euclid(3600), details.to_string()],
    )
    .map(|_| ())
    .map_err(err("note quiet check"))
}

/// The latest entries of a source's folder and job, newest first: what a
/// repeat is folded into (`note_repeat`, `finish_folded`).
#[derive(Debug)]
struct Latest {
    id: i64,
    at: i64,
    kind: String,
    trigger: String,
    outcome: String,
    error_code: Option<String>,
    /// Nothing changed at the source.
    unchanged: bool,
    /// No counts above zero either (nothing fetched, moved, ...): a row that
    /// only says the same thing happened again.
    bare: bool,
}

const LATEST: &str = "SELECT id, at, kind, trigger, outcome, error_code, changes = 0,
            NOT EXISTS (SELECT 1 FROM json_each(details, '$.counts') WHERE typeof(value) IN ('integer', 'real') AND value > 0)
     FROM activity_log
     WHERE source = ?1 AND source_id = ?2 AND folder = ?3 AND kind IN (?4, 'quiet') AND id <> ?5";

fn latest(conn: &Connection, e: &NewEntry, not: i64, limit: u32) -> Result<Vec<Latest>, String> {
    let mut st = conn.prepare_cached(&format!("{LATEST} ORDER BY at DESC, id DESC LIMIT {limit}")).map_err(err("latest"))?;
    let rows = st
        .query_map(params![e.source, e.source_id, e.folder_key(), e.kind, not], |r| {
            let unchanged: bool = r.get(6)?;
            Ok(Latest {
                id: r.get(0)?,
                at: r.get(1)?,
                kind: r.get(2)?,
                trigger: r.get(3)?,
                outcome: r.get(4)?,
                error_code: r.get(5)?,
                unchanged,
                bare: unchanged && r.get::<_, bool>(7)?,
            })
        })
        .map_err(err("latest"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(err("latest"))
}

impl Latest {
    /// Records the same as `e` (job, what started it, outcome, error),
    /// changed nothing at the source and started less than `FOLD_SPAN`
    /// before `at`.
    fn same(&self, e: &NewEntry, at: i64) -> bool {
        self.unchanged && self.kind == e.kind && self.trigger == e.trigger && self.outcome == e.outcome && self.error_code == e.error_code && self.at >= at - FOLD_SPAN
    }

    /// A row a repeat may be folded across: an automatic attempt or retry
    /// of the same job that only says it failed or worked again (a server
    /// that lets Rave in and fails at once alternates a failure and a retry).
    fn between(&self, e: &NewEntry) -> bool {
        self.bare && self.kind == e.kind && matches!(self.trigger.as_str(), "auto" | "retry") && matches!(self.outcome.as_str(), "failed" | "ok" | "recovered")
    }
}

/// A repeat of what the source's folder last logged for the job (a failed
/// automatic attempt, a retry that only got back in): the row that recorded
/// it takes it (the number of attempts, the last time, the next retry), one
/// row for a server that stays down or keeps dropping the connection. The
/// row is the latest of the folder and job, or the one before it when the
/// latest is the other half of the same back-and-forth (a failure and its
/// retry); it must have the same trigger, outcome and error, nothing
/// changed or counted (nor may `e`), and have started within `FOLD_SPAN`.
/// A quiet check or anything else in between means it worked meanwhile: a
/// new row.
/// Returns the entry's id.
pub fn note_repeat(conn: &Connection, e: &NewEntry, at: i64) -> Result<i64, String> {
    let rows = if e.bare() { latest(conn, e, 0, 2)? } else { Vec::new() };
    let into = match rows.as_slice() {
        [last, ..] if last.bare && last.same(e, at) => Some(last.id),
        [last, before] if last.between(e) && before.bare && before.same(e, at) => Some(before.id),
        _ => None,
    };
    let Some(id) = into else { return insert(conn, e, at) };
    conn.execute(
        "UPDATE activity_log SET checks = checks + 1, last_at = MAX(last_at, ?2), retry_at = ?3, error = ?4, source_name = ?5,
                details = json_patch(details, ?6)
         WHERE id = ?1",
        params![id, at, e.retry_at, e.error, e.source_name, e.details.to_string()],
    )
    .map_err(err("note repeat"))?;
    Ok(id)
}

/// `finish` an entry that was started; when it failed without changing
/// anything and repeats the source's previous entry of the job
/// (`note_repeat`'s rules, folded only into the latest), that entry takes
/// it (its listed messages included, once) and this one goes. A move the
/// other server refuses every minute is one row. Returns the entry's id.
pub fn finish_folded(conn: &Connection, id: i64, f: &Finish, at: i64) -> Result<i64, String> {
    finish(conn, id, f, at)?;
    crate::db::write_atomic(conn, |tx| {
        let this = tx
            .query_row(
                "SELECT source, source_id, folder, kind, trigger, outcome, error_code, error, retry_at, changes, at, source_name FROM activity_log WHERE id = ?1",
                [id],
                |r| {
                    let folder: String = r.get(2)?;
                    Ok((
                        NewEntry {
                            source: r.get(0)?,
                            source_id: r.get(1)?,
                            folder: (!folder.is_empty()).then_some(folder),
                            kind: r.get(3)?,
                            trigger: r.get(4)?,
                            outcome: r.get(5)?,
                            error_code: r.get(6)?,
                            error: r.get(7)?,
                            retry_at: r.get(8)?,
                            changes: r.get(9)?,
                            source_name: r.get(11)?,
                            ..NewEntry::default()
                        },
                        r.get::<_, i64>(10)?,
                    ))
                },
            )
            .optional()
            .map_err(err("fold"))?;
        let Some((e, started)) = this else { return Ok(id) };
        if e.changes > 0 || e.outcome != "failed" {
            return Ok(id);
        }
        let Some(prev) = latest(tx, &e, id, 1)?.into_iter().next().filter(|p| p.same(&e, started) && (p.at, p.id) < (started, id)) else {
            return Ok(id);
        };
        tx.execute(
            "INSERT INTO activity_log_messages (entry_id, status, from_folder, to_folder, subject, sender, date, message_id)
             SELECT ?1, m.status, m.from_folder, m.to_folder, m.subject, m.sender, m.date, m.message_id FROM activity_log_messages m
             WHERE m.entry_id = ?2 AND NOT EXISTS (SELECT 1 FROM activity_log_messages p WHERE p.entry_id = ?1 AND p.status = m.status
                   AND p.message_id IS m.message_id AND p.from_folder IS m.from_folder AND p.to_folder IS m.to_folder)
             ORDER BY m.id LIMIT MAX(0, ?3 - (SELECT COUNT(*) FROM activity_log_messages WHERE entry_id = ?1))",
            params![prev.id, id, MAX_MESSAGES_PER_ENTRY],
        )
        .map_err(err("fold"))?;
        tx.execute(
            "UPDATE activity_log SET checks = checks + 1, last_at = MAX(last_at, ?2), retry_at = ?3, error = ?4, source_name = ?5 WHERE id = ?1",
            params![prev.id, at, e.retry_at, e.error, e.source_name],
        )
        .map_err(err("fold"))?;
        tx.execute("DELETE FROM activity_log WHERE id = ?1", [id]).map_err(err("fold"))?;
        Ok(prev.id)
    })
}

const COLUMNS: &str = "l.id, l.at, l.last_at, l.source, l.source_id, l.source_name, l.kind, l.trigger, l.outcome, l.folder, l.summary,
     l.changes, l.checks, l.error_code, l.error, l.retry_at, l.details,
     (SELECT COUNT(*) FROM activity_log_messages m WHERE m.entry_id = l.id)";

fn entry(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    let details: String = r.get(16)?;
    Ok(Entry {
        id: r.get(0)?,
        at: r.get(1)?,
        last_at: r.get(2)?,
        source: r.get(3)?,
        source_id: r.get(4)?,
        source_name: r.get(5)?,
        kind: r.get(6)?,
        trigger: r.get(7)?,
        outcome: r.get(8)?,
        folder: Some(r.get::<_, String>(9)?).filter(|f| !f.is_empty()),
        summary: r.get(10)?,
        changes: r.get(11)?,
        checks: r.get(12)?,
        error_code: r.get(13)?,
        error: r.get(14)?,
        retry_at: r.get(15)?,
        details: serde_json::from_str(&details).unwrap_or(serde_json::Value::Null),
        messages: r.get(17)?,
    })
}

/// `%` and `_` typed in a search are matched as themselves.
fn like_pattern(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{escaped}%")
}

/// A page of the log, newest first.
pub fn list(conn: &Connection, f: &Filter) -> Result<Page, String> {
    let mut sql = format!("SELECT {COLUMNS} FROM activity_log l WHERE 1 = 1");
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    fn arg(v: rusqlite::types::Value, args: &mut Vec<rusqlite::types::Value>) -> String {
        args.push(v);
        format!("?{}", args.len())
    }
    if let Some((source, id)) = &f.source {
        let s = arg(source.clone().into(), &mut args);
        sql.push_str(&format!(" AND l.source = {s}"));
        if !id.is_empty() {
            let i = arg(id.clone().into(), &mut args);
            sql.push_str(&format!(" AND l.source_id = {i}"));
        }
    }
    if !f.kinds.is_empty() {
        let list: Vec<String> = f.kinds.iter().map(|k| arg(k.clone().into(), &mut args)).collect();
        sql.push_str(&format!(" AND l.kind IN ({})", list.join(", ")));
    }
    // The summaries of quiet checks only when asked for (or filtered for).
    if !f.quiet && !f.kinds.iter().any(|k| k == "quiet") {
        sql.push_str(" AND l.kind <> 'quiet'");
    }
    if !f.outcomes.is_empty() {
        let list: Vec<String> = f.outcomes.iter().map(|o| arg(o.clone().into(), &mut args)).collect();
        sql.push_str(&format!(" AND l.outcome IN ({})", list.join(", ")));
    }
    if let Some(from) = f.from {
        let a = arg(from.into(), &mut args);
        sql.push_str(&format!(" AND l.last_at >= {a}"));
    }
    if let Some(to) = f.to {
        let a = arg(to.into(), &mut args);
        sql.push_str(&format!(" AND l.at < {a}"));
    }
    if f.changes {
        sql.push_str(" AND (l.changes > 0 OR EXISTS (SELECT 1 FROM activity_log_messages m WHERE m.entry_id = l.id AND m.status = 'unconfirmed'))");
    }
    if let Some(text) = f.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        let p = arg(like_pattern(text).into(), &mut args);
        sql.push_str(&format!(
            " AND (l.summary LIKE {p} ESCAPE '\\' OR EXISTS (SELECT 1 FROM activity_log_messages m WHERE m.entry_id = l.id
                   AND (m.subject LIKE {p} ESCAPE '\\' OR m.sender LIKE {p} ESCAPE '\\' OR m.message_id LIKE {p} ESCAPE '\\')))"
        ));
    }
    if let Some((at, id)) = f.before {
        let a = arg(at.into(), &mut args);
        let i = arg(id.into(), &mut args);
        // A row value: a range on `activity_log_at` / `activity_log_source`.
        sql.push_str(&format!(" AND (l.at, l.id) < ({a}, {i})"));
    }
    let limit = f.limit.clamp(1, 200);
    sql.push_str(&format!(" ORDER BY l.at DESC, l.id DESC LIMIT {}", limit + 1));
    let mut st = conn.prepare(&sql).map_err(err("list"))?;
    let mut entries = st.query_map(params_from_iter(args), entry).map_err(err("list"))?.collect::<Result<Vec<_>, _>>().map_err(err("list"))?;
    let next = if entries.len() > limit as usize {
        entries.truncate(limit as usize);
        entries.last().map(|e| format!("{}:{}", e.at, e.id))
    } else {
        None
    };
    Ok(Page { entries, next })
}

/// Parse a page cursor ("<at>:<id>").
pub fn parse_cursor(s: &str) -> Option<(i64, i64)> {
    let (at, id) = s.split_once(':')?;
    Some((at.parse().ok()?, id.parse().ok()?))
}

/// The messages listed under an entry, optionally only those matching `text`.
pub fn messages(conn: &Connection, entry_id: i64, text: Option<&str>) -> Result<Option<Vec<MessageRow>>, String> {
    let exists: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM activity_log WHERE id = ?1)", [entry_id], |r| r.get(0))
        .map_err(err("messages"))?;
    if !exists {
        return Ok(None);
    }
    let pattern = text.map(str::trim).filter(|t| !t.is_empty()).map(like_pattern);
    let mut st = conn
        .prepare(
            "SELECT status, from_folder, to_folder, subject, sender, date, message_id FROM activity_log_messages
             WHERE entry_id = ?1 AND (?2 IS NULL OR subject LIKE ?2 ESCAPE '\\' OR sender LIKE ?2 ESCAPE '\\' OR message_id LIKE ?2 ESCAPE '\\')
             ORDER BY id",
        )
        .map_err(err("messages"))?;
    let rows = st
        .query_map(params![entry_id, pattern], |r| {
            Ok(MessageRow {
                status: r.get(0)?,
                from_folder: r.get(1)?,
                to_folder: r.get(2)?,
                subject: r.get(3)?,
                sender: r.get(4)?,
                date: r.get(5)?,
                message_id: r.get(6)?,
            })
        })
        .map_err(err("messages"))?;
    rows.collect::<Result<Vec<_>, _>>().map(Some).map_err(err("messages"))
}

/// The sources in the log, for its filter: (source, id, latest name).
pub fn sources(conn: &Connection) -> Result<Vec<(String, String, String)>, String> {
    let mut st = conn
        .prepare(
            "SELECT source, source_id, (SELECT source_name FROM activity_log l2 WHERE l2.source = l.source AND l2.source_id = l.source_id
                                         ORDER BY at DESC, id DESC LIMIT 1)
             FROM activity_log l GROUP BY source, source_id ORDER BY source, source_id",
        )
        .map_err(err("sources"))?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err("sources"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(err("sources"))
}

/// Drop entries (and their messages) last updated before `cutoff`.
pub fn expire(conn: &Connection, cutoff: i64) -> Result<usize, String> {
    conn.execute("DELETE FROM activity_log WHERE last_at < ?1", [cutoff]).map_err(err("expire"))
}

/// Drop everything a source logged (a removed account).
pub fn clear_source(conn: &Connection, source: &str, source_id: &str) -> Result<usize, String> {
    conn.execute("DELETE FROM activity_log WHERE source = ?1 AND source_id = ?2", params![source, source_id]).map_err(err("clear source"))
}

/// Entries still running that were last updated before `before` were cut
/// off: after a restart (all of them), or left behind by a job that ended
/// without finishing its entry. A job that is still going on finishes its
/// entry as usual (`finish` sets the outcome).
pub fn mark_interrupted(conn: &Connection, before: i64, at: i64) -> Result<usize, String> {
    conn.execute(
        "UPDATE activity_log SET outcome = 'interrupted', last_at = MAX(last_at, ?2) WHERE outcome = 'running' AND last_at < ?1",
        params![before, at],
    )
    .map_err(err("mark interrupted"))
}

/// One entry, if it is still running: cut off (its job was dropped).
pub fn interrupt(conn: &Connection, id: i64, at: i64) -> Result<(), String> {
    conn.execute("UPDATE activity_log SET outcome = 'interrupted', last_at = MAX(last_at, ?2) WHERE id = ?1 AND outcome = 'running'", params![id, at])
        .map(|_| ())
        .map_err(err("interrupt"))
}

pub fn retention_days(conn: &Connection) -> Result<u32, String> {
    let v: Option<String> = conn
        .query_row("SELECT value FROM user_meta WHERE key = ?1", [META_RETENTION], |r| r.get(0))
        .optional()
        .map_err(err("retention"))?;
    Ok(v.and_then(|v| v.parse::<u32>().ok()).filter(|d| (1..=MAX_RETENTION_DAYS).contains(d)).unwrap_or(DEFAULT_RETENTION_DAYS))
}

pub fn set_retention_days(conn: &Connection, days: u32) -> Result<(), String> {
    if !(1..=MAX_RETENTION_DAYS).contains(&days) {
        return Err(format!("Invalid retention_days: {days}"));
    }
    conn.execute("INSERT OR REPLACE INTO user_meta (key, value) VALUES (?1, ?2)", params![META_RETENTION, days.to_string()])
        .map(|_| ())
        .map_err(err("set retention"))
}

#[cfg(test)]
#[path = "activity_log_tests.rs"]
mod tests;
