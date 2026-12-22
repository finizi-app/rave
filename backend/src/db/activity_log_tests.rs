use super::*;
use crate::db::pool::open_test_db;

const HOUR: i64 = 1_800_000_000 / 3600 * 3600;

fn entry(account: &str, kind: &str, outcome: &str) -> NewEntry {
    NewEntry {
        source: "account".into(),
        source_id: account.into(),
        source_name: "Work".into(),
        kind: kind.into(),
        trigger: "auto".into(),
        outcome: outcome.into(),
        details: serde_json::json!({}),
        ..NewEntry::default()
    }
}

fn all(conn: &Connection, quiet: bool) -> Vec<Entry> {
    list(conn, &Filter { quiet, limit: 200, ..Filter::default() }).unwrap().entries
}

fn moved(subject: &str, status: &str) -> MessageRow {
    MessageRow { status: status.into(), from_folder: Some("INBOX".into()), to_folder: Some("Trash".into()), subject: subject.into(), sender: "carol@example.com".into(), date: "Mon, 1 Jan 2024 10:00:00 +0000".into(), message_id: Some(format!("<{subject}@example.com>")) }
}

/// Twelve uneventful checks of one folder in an hour: one row, a count of
/// 12, the first and last time; the next hour starts another. Hidden
/// unless asked for.
#[test]
fn quiet_checks_fold_into_one_row_per_hour() {
    let conn = open_test_db();
    let details = serde_json::json!({});
    for i in 0..12 {
        note_quiet(&conn, "account", "1", "Work", "INBOX", &details, HOUR + 60 + i * 300).unwrap();
    }
    note_quiet(&conn, "account", "1", "Work", "Spam", &details, HOUR + 100).unwrap();
    let rows = all(&conn, true);
    assert_eq!(rows.len(), 2);
    let inbox = rows.iter().find(|e| e.folder.as_deref() == Some("INBOX")).unwrap();
    assert_eq!((inbox.kind.as_str(), inbox.checks, inbox.at, inbox.last_at), ("quiet", 12, HOUR + 60, HOUR + 60 + 11 * 300));
    note_quiet(&conn, "account", "1", "Work", "INBOX", &details, HOUR + 3600 + 5).unwrap();
    assert_eq!(all(&conn, true).len(), 3, "a new hour, a new row");
    assert!(all(&conn, false).is_empty(), "hidden by default");
    let only = list(&conn, &Filter { kinds: vec!["quiet".into()], limit: 10, ..Filter::default() }).unwrap();
    assert_eq!(only.entries.len(), 3, "or filtered for");
}

/// The same failure again adds to its row (attempts, last time, next
/// retry); another failure, or one after a check that worked, is new.
#[test]
fn repeated_failures_share_a_row() {
    let conn = open_test_db();
    let failing = |code: &str, retry: i64| NewEntry {
        folder: Some("INBOX".into()),
        error_code: Some(code.into()),
        error: Some("down".into()),
        retry_at: Some(retry),
        ..entry("1", "fetch", "failed")
    };
    let a = note_repeat(&conn, &failing("FETCH_PROTOCOL", HOUR + 10), HOUR).unwrap();
    let b = note_repeat(&conn, &failing("FETCH_PROTOCOL", HOUR + 70), HOUR + 60).unwrap();
    assert_eq!(a, b);
    let rows = all(&conn, false);
    assert_eq!((rows.len(), rows[0].checks, rows[0].last_at, rows[0].retry_at), (1, 2, HOUR + 60, Some(HOUR + 70)));
    note_repeat(&conn, &failing("FETCH_AUTH_FAILED", HOUR + 200), HOUR + 120).unwrap();
    assert_eq!(all(&conn, false).len(), 2, "another failure");
    note_quiet(&conn, "account", "1", "Work", "INBOX", &serde_json::json!({}), HOUR + 180).unwrap();
    note_repeat(&conn, &failing("FETCH_AUTH_FAILED", HOUR + 300), HOUR + 240).unwrap();
    assert_eq!(all(&conn, false).len(), 3, "it worked in between");
}

/// Confirmed moves count as changes at the source; an unconfirmed one is
/// listed (and found by "Changes at source") but not counted; a message
/// already gone is neither.
#[test]
fn moves_confirmed_unconfirmed_and_gone() {
    let conn = open_test_db();
    let id = insert(&conn, &entry("1", "mirror", "running"), HOUR).unwrap();
    add_messages(&conn, id, &[moved("a", "moved"), moved("b", "moved"), moved("c", "gone")], HOUR + 1).unwrap();
    add_messages(&conn, id, &[moved("d", "unconfirmed")], HOUR + 2).unwrap();
    finish(&conn, id, &Finish { outcome: "interrupted".into(), error_code: Some("FETCH_PROTOCOL".into()), details: Some(serde_json::json!({ "counts": { "moved": 2 } })), ..Finish::default() }, HOUR + 3).unwrap();
    let e = &all(&conn, false)[0];
    assert_eq!((e.changes, e.messages, e.outcome.as_str(), e.last_at), (2, 4, "interrupted", HOUR + 3));
    let only_unconfirmed = insert(&conn, &entry("1", "cleanup", "failed"), HOUR + 10).unwrap();
    add_messages(&conn, only_unconfirmed, &[moved("e", "unconfirmed")], HOUR + 11).unwrap();
    let gone_only = insert(&conn, &entry("1", "mirror", "ok"), HOUR + 20).unwrap();
    add_messages(&conn, gone_only, &[moved("f", "gone")], HOUR + 21).unwrap();
    let changes: Vec<i64> = list(&conn, &Filter { changes: true, limit: 10, ..Filter::default() }).unwrap().entries.iter().map(|e| e.id).collect();
    assert_eq!(changes, vec![only_unconfirmed, id]);
    let listed = messages(&conn, id, Some("carol")).unwrap().unwrap();
    assert_eq!(listed.len(), 4);
    assert_eq!(messages(&conn, id, Some("<d@")).unwrap().unwrap()[0].status, "unconfirmed");
    assert!(messages(&conn, 999, None).unwrap().is_none());
}

/// Finishing merges into the details written at the start: the policy in
/// effect then stays.
#[test]
fn finishing_keeps_the_policy_written_at_the_start() {
    let conn = open_test_db();
    let mut e = entry("1", "cleanup", "running");
    e.details = serde_json::json!({ "policy": { "days": 30 }, "counts": { "kept": 4 } });
    let id = insert(&conn, &e, HOUR).unwrap();
    finish(&conn, id, &Finish { outcome: "ok".into(), details: Some(serde_json::json!({ "counts": { "moved": 7 } })), ..Finish::default() }, HOUR + 5).unwrap();
    let got = &all(&conn, false)[0];
    assert_eq!(got.details, serde_json::json!({ "policy": { "days": 30 }, "counts": { "kept": 4, "moved": 7 } }));
}

/// Retention: 14 days by default; expiry drops old entries with their
/// messages, and never the fetch ledger (deduplication, cleanup, mirroring).
#[test]
fn expiry_leaves_the_fetch_ledger_alone() {
    let conn = open_test_db();
    assert_eq!(retention_days(&conn).unwrap(), DEFAULT_RETENTION_DAYS);
    assert!(set_retention_days(&conn, 0).is_err());
    assert!(set_retention_days(&conn, MAX_RETENTION_DAYS + 1).is_err());
    set_retention_days(&conn, 30).unwrap();
    assert_eq!(retention_days(&conn).unwrap(), 30);
    conn.execute("INSERT INTO fetch_accounts (id, name, host, username, password_enc, created_at, updated_at) VALUES (1, 'Work', 'h', 'u', x'00', 1, 1)", []).unwrap();
    conn.execute(
        "INSERT INTO fetch_ledger (account_id, remote_folder, remote_uid, uid_validity, message_key, size, fetched_at, result)
         VALUES (1, 'INBOX', 5, 1, '<old@example.com>', 10, 1, 'lmtp')",
        [],
    )
    .unwrap();
    let old = insert(&conn, &entry("1", "cleanup", "ok"), HOUR - 40 * 86_400).unwrap();
    add_messages(&conn, old, &[moved("old", "moved")], HOUR - 40 * 86_400).unwrap();
    let recent = insert(&conn, &entry("1", "fetch", "ok"), HOUR - 86_400).unwrap();
    // A summary still updated recently stays, however early it began.
    note_quiet(&conn, "account", "1", "Work", "INBOX", &serde_json::json!({}), HOUR - 3600).unwrap();
    assert_eq!(expire(&conn, HOUR - 30 * 86_400).unwrap(), 1);
    let left: Vec<i64> = all(&conn, true).iter().map(|e| e.id).collect();
    assert_eq!(left.len(), 2);
    assert!(left.contains(&recent));
    let orphans: i64 = conn.query_row("SELECT COUNT(*) FROM activity_log_messages", [], |r| r.get(0)).unwrap();
    assert_eq!(orphans, 0, "messages go with their entry");
    let ledger: i64 = conn.query_row("SELECT COUNT(*) FROM fetch_ledger", [], |r| r.get(0)).unwrap();
    assert_eq!(ledger, 1, "the ledger is untouched");
}

/// Removing an account clears its activity; others' stays.
#[test]
fn removing_an_account_clears_its_activity() {
    let conn = open_test_db();
    for id in [1, 2] {
        conn.execute(
            "INSERT INTO fetch_accounts (id, name, host, username, password_enc, created_at, updated_at) VALUES (?1, 'A', 'h', 'u', x'00', 1, 1)",
            [id],
        )
        .unwrap();
    }
    let gone = insert(&conn, &entry("1", "cleanup", "ok"), HOUR).unwrap();
    add_messages(&conn, gone, &[moved("x", "moved")], HOUR).unwrap();
    note_quiet(&conn, "account", "1", "A", "INBOX", &serde_json::json!({}), HOUR).unwrap();
    insert(&conn, &entry("2", "fetch", "ok"), HOUR).unwrap();
    assert!(crate::db::fetch_accounts::delete_account(&conn, 1).unwrap());
    let left = all(&conn, true);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].source_id, "2");
    assert_eq!(sources(&conn).unwrap(), vec![("account".to_string(), "2".to_string(), "Work".to_string())]);
}

/// After a restart, what was still running shows as interrupted.
#[test]
fn running_entries_are_interrupted_by_a_restart() {
    let conn = open_test_db();
    let id = insert(&conn, &entry("1", "import_cleanup", "running"), HOUR).unwrap();
    add_messages(&conn, id, &[moved("a", "moved")], HOUR + 1).unwrap();
    insert(&conn, &entry("1", "fetch", "ok"), HOUR + 2).unwrap();
    assert_eq!(mark_interrupted(&conn, i64::MAX, HOUR + 100).unwrap(), 1);
    let e = all(&conn, false).into_iter().find(|e| e.id == id).unwrap();
    assert_eq!((e.outcome.as_str(), e.changes), ("interrupted", 1), "the confirmed batch stays");
}

#[test]
fn filters_and_cursor() {
    let conn = open_test_db();
    for i in 0..5 {
        insert(&conn, &entry(if i % 2 == 0 { "1" } else { "2" }, "fetch", if i == 4 { "failed" } else { "ok" }), HOUR + i).unwrap();
    }
    let f = |source: Option<(&str, &str)>, outcomes: &[&str]| Filter {
        source: source.map(|(s, i)| (s.to_string(), i.to_string())),
        outcomes: outcomes.iter().map(|s| s.to_string()).collect(),
        limit: 2,
        ..Filter::default()
    };
    let page = list(&conn, &f(Some(("account", "1")), &[])).unwrap();
    assert_eq!(page.entries.iter().map(|e| e.at).collect::<Vec<_>>(), vec![HOUR + 4, HOUR + 2]);
    let next = parse_cursor(page.next.as_deref().unwrap()).unwrap();
    let page2 = list(&conn, &Filter { before: Some(next), ..f(Some(("account", "1")), &[]) }).unwrap();
    assert_eq!((page2.entries.len(), page2.entries[0].at, page2.next), (1, HOUR, None));
    assert_eq!(list(&conn, &f(None, &["failed"])).unwrap().entries.len(), 1);
    let dated = Filter { from: Some(HOUR + 1), to: Some(HOUR + 3), limit: 10, ..Filter::default() };
    assert_eq!(list(&conn, &dated).unwrap().entries.len(), 2);
    // `%` is a character, not a wildcard.
    let id = insert(&conn, &entry("1", "cleanup", "ok"), HOUR + 10).unwrap();
    add_messages(&conn, id, &[moved("100% off", "moved")], HOUR + 10).unwrap();
    let text = |t: &str| list(&conn, &Filter { text: Some(t.into()), limit: 10, ..Filter::default() }).unwrap().entries.len();
    assert_eq!((text("100%"), text("1_0"), text("OFF")), (1, 0, 1));
}

/// Entry ids are never handed out again after a delete (later phases refer
/// to entries by id).
#[test]
fn entry_ids_are_not_reused() {
    let conn = open_test_db();
    let a = insert(&conn, &entry("1", "fetch", "ok"), HOUR).unwrap();
    let b = insert(&conn, &entry("1", "fetch", "ok"), HOUR + 1).unwrap();
    assert_eq!(expire(&conn, HOUR + 10).unwrap(), 2);
    let c = insert(&conn, &entry("1", "fetch", "ok"), HOUR + 20).unwrap();
    assert!(c > a.max(b), "{c} after {a}, {b}");
}

/// A source without folders (an agent, a webhook) has its quiet checks
/// folded too: no folder is '' in the table and none in the API.
#[test]
fn quiet_checks_without_a_folder_fold_too() {
    let conn = open_test_db();
    for i in 0..3 {
        note_quiet(&conn, "mcp", "7", "Agent", "", &serde_json::json!({}), HOUR + i).unwrap();
    }
    let rows = all(&conn, true);
    assert_eq!((rows.len(), rows[0].checks, rows[0].folder.as_deref()), (1, 3, None));
    insert(&conn, &entry("1", "fetch", "ok"), HOUR).unwrap();
    assert!(all(&conn, false).iter().all(|e| e.folder.is_none()));
}

/// The log's pages and one source's log read their indexes in order: no
/// sort of the whole log for a page.
#[test]
fn pages_read_the_index_in_order() {
    let conn = open_test_db();
    let plan = |f: &Filter| -> String {
        // The SQL `list` builds, as EXPLAIN QUERY PLAN sees it.
        let mut sql = String::from("EXPLAIN QUERY PLAN SELECT l.id FROM activity_log l WHERE l.kind <> 'quiet'");
        if f.source.is_some() {
            sql.push_str(" AND l.source = 'account' AND l.source_id = '1'");
        }
        if f.before.is_some() {
            sql.push_str(" AND (l.at, l.id) < (5, 5)");
        }
        sql.push_str(" ORDER BY l.at DESC, l.id DESC LIMIT 51");
        let mut st = conn.prepare(&sql).unwrap();
        st.query_map([], |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect::<Vec<_>>().join("; ")
    };
    let source = Some(("account".to_string(), "1".to_string()));
    for (f, index) in [
        (Filter::default(), "activity_log_at"),
        (Filter { before: Some((5, 5)), ..Filter::default() }, "activity_log_at"),
        (Filter { source: source.clone(), ..Filter::default() }, "activity_log_source"),
        (Filter { source, before: Some((5, 5)), ..Filter::default() }, "activity_log_source"),
    ] {
        let p = plan(&f);
        assert!(p.contains(index) && !p.contains("TEMP B-TREE"), "{p}");
    }
    let expiry: String = conn.query_row("EXPLAIN QUERY PLAN DELETE FROM activity_log WHERE last_at < 5", [], |r| r.get(3)).unwrap();
    assert!(expiry.contains("activity_log_last_at"), "{expiry}");
    let stale: String =
        conn.query_row("EXPLAIN QUERY PLAN UPDATE activity_log SET outcome = 'interrupted' WHERE outcome = 'running' AND last_at < 5", [], |r| r.get(3)).unwrap();
    assert!(stale.contains("activity_log_running"), "{stale}");
}

fn failing(code: &str, trigger: &str) -> NewEntry {
    NewEntry { folder: Some("INBOX".into()), trigger: trigger.into(), error_code: Some(code.into()), error: Some("down".into()), ..entry("1", "fetch", "failed") }
}

fn retry(outcome: &str, fetched: u32) -> NewEntry {
    NewEntry {
        folder: Some("INBOX".into()),
        trigger: "retry".into(),
        details: serde_json::json!({ "counts": { "fetched": fetched, "skipped": 0 } }),
        ..entry("1", "fetch", outcome)
    }
}

/// A server that lets Rave in and fails right after: the failure and its
/// retry alternate, folded into two rows (one each, counting the rounds)
/// instead of two a cycle. A retry that fetched mail is a row of its own
/// and ends the fold.
#[test]
fn a_failure_and_its_retry_back_and_forth_are_two_rows() {
    let conn = open_test_db();
    for i in 0..5 {
        note_repeat(&conn, &failing("FETCH_PROTOCOL", "auto"), HOUR + i * 10).unwrap();
        note_repeat(&conn, &retry("ok", 0), HOUR + i * 10 + 5).unwrap();
    }
    let rows = all(&conn, false);
    let got: Vec<(&str, &str, u32, i64)> = rows.iter().map(|e| (e.trigger.as_str(), e.outcome.as_str(), e.checks, e.last_at)).collect();
    assert_eq!(got, vec![("retry", "ok", 5, HOUR + 45), ("auto", "failed", 5, HOUR + 40)]);
    // Mail came in on a retry: shown, and the next failure starts anew.
    note_repeat(&conn, &retry("ok", 3), HOUR + 50).unwrap();
    note_repeat(&conn, &failing("FETCH_PROTOCOL", "auto"), HOUR + 60).unwrap();
    assert_eq!(all(&conn, false).len(), 4);
    // Reconnects after a dropped connection: one row.
    let conn = open_test_db();
    for i in 0..4 {
        note_repeat(&conn, &retry("recovered", 0), HOUR + i * 10).unwrap();
    }
    let rows = all(&conn, false);
    assert_eq!((rows.len(), rows[0].checks), (1, 4));
}

/// A manual attempt's failure is not folded into the automatic ones (or
/// the other way round), and an outage longer than a day starts a new row,
/// shown again near its end (the log is ordered by when an entry started).
#[test]
fn folding_keeps_triggers_apart_and_starts_a_new_row_after_a_day() {
    let conn = open_test_db();
    let auto = note_repeat(&conn, &failing("FETCH_PROTOCOL", "auto"), HOUR).unwrap();
    let manual = note_repeat(&conn, &failing("FETCH_PROTOCOL", "manual"), HOUR + 10).unwrap();
    assert_ne!(auto, manual);
    assert_eq!(note_repeat(&conn, &failing("FETCH_PROTOCOL", "manual"), HOUR + 20).unwrap(), manual);
    let conn = open_test_db();
    let first = note_repeat(&conn, &failing("FETCH_PROTOCOL", "auto"), HOUR).unwrap();
    assert_eq!(note_repeat(&conn, &failing("FETCH_PROTOCOL", "auto"), HOUR + FOLD_SPAN).unwrap(), first);
    let next = note_repeat(&conn, &failing("FETCH_PROTOCOL", "auto"), HOUR + FOLD_SPAN + 1).unwrap();
    assert_ne!(next, first);
    assert_eq!(all(&conn, false)[0].at, HOUR + FOLD_SPAN + 1, "the new row sorts first");
}

/// A spam move the other server refuses every minute: each run's entry
/// folds into the last one (its messages listed once), while the error
/// stays the same; a run that moved something, or another error, stands.
#[test]
fn a_repeated_failed_run_folds_into_the_last() {
    let conn = open_test_db();
    let failed = |code: &str| Finish { outcome: "failed".into(), error_code: Some(code.into()), error: Some("refused".into()), ..Finish::default() };
    let run = |at: i64, code: &str| {
        let id = insert(&conn, &entry("1", "spam", "running"), at).unwrap();
        add_messages(&conn, id, &[moved("a", "failed")], at).unwrap();
        finish_folded(&conn, id, &failed(code), at + 1).unwrap()
    };
    let first = run(HOUR, "FETCH_PROTOCOL");
    assert_eq!(run(HOUR + 60, "FETCH_PROTOCOL"), first);
    assert_eq!(run(HOUR + 120, "FETCH_PROTOCOL"), first);
    let rows = all(&conn, false);
    assert_eq!((rows.len(), rows[0].checks, rows[0].last_at, rows[0].changes), (1, 3, HOUR + 121, 0));
    assert_eq!(messages(&conn, first, None).unwrap().unwrap().len(), 1, "listed once");
    assert_ne!(run(HOUR + 180, "FETCH_MOVE_UNSUPPORTED"), first, "another error");
    // One that moved something is not folded.
    let id = insert(&conn, &entry("1", "spam", "running"), HOUR + 240).unwrap();
    add_messages(&conn, id, &[moved("b", "moved")], HOUR + 240).unwrap();
    assert_eq!(finish_folded(&conn, id, &failed("FETCH_MOVE_UNSUPPORTED"), HOUR + 241).unwrap(), id);
    let orphans: i64 = conn.query_row("SELECT COUNT(*) FROM activity_log_messages WHERE entry_id NOT IN (SELECT id FROM activity_log)", [], |r| r.get(0)).unwrap();
    assert_eq!(orphans, 0);
}

/// A job dropped mid-run: its entry (only while still running) becomes
/// interrupted; the maintenance pass catches entries left running without
/// an update for a while, not the ones still moving.
#[test]
fn entries_left_running_are_interrupted() {
    let conn = open_test_db();
    let dropped = insert(&conn, &entry("1", "cleanup", "running"), HOUR).unwrap();
    let done = insert(&conn, &entry("1", "cleanup", "ok"), HOUR).unwrap();
    interrupt(&conn, dropped, HOUR + 5).unwrap();
    interrupt(&conn, done, HOUR + 5).unwrap();
    let outcome = |id: i64| all(&conn, false).into_iter().find(|e| e.id == id).unwrap().outcome;
    assert_eq!((outcome(dropped).as_str(), outcome(done).as_str()), ("interrupted", "ok"));
    let stale = insert(&conn, &entry("1", "mirror", "running"), HOUR).unwrap();
    let busy = insert(&conn, &entry("1", "mirror", "running"), HOUR).unwrap();
    add_messages(&conn, busy, &[moved("a", "moved")], HOUR + 1000).unwrap();
    assert_eq!(mark_interrupted(&conn, HOUR + 900, HOUR + 1100).unwrap(), 1);
    assert_eq!((outcome(stale).as_str(), outcome(busy).as_str()), ("interrupted", "running"));
}

/// Messages for an entry removed meanwhile (its account deleted) are dropped.
#[test]
fn messages_for_a_removed_entry_are_dropped() {
    let conn = open_test_db();
    let id = insert(&conn, &entry("1", "cleanup", "running"), HOUR).unwrap();
    clear_source(&conn, "account", "1").unwrap();
    add_messages(&conn, id, &[moved("a", "moved")], HOUR + 1).unwrap();
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM activity_log_messages", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}
