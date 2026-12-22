use std::fs;
use std::path::PathBuf;

use rusqlite::Connection;
use sha2::{Digest, Sha256};

mod embedded {
    use refinery::embed_migrations;
    // The macro reads migrations/ at compile time; build.rs watches the
    // directory, so a new migration rebuilds the crate.
    embed_migrations!("migrations");
}

/// Compute a SHA-256 hash of the given email address and return it as a
/// lowercase hex-encoded string (64 characters).
pub fn hash_email(email: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(email.as_bytes());
    let result = hasher.finalize();
    // Format each byte as two lowercase hex digits.
    result.iter().map(|b| format!("{b:02x}")).collect()
}

/// Provision a per-user data directory under `data_dir`.
///
/// Creates `{data_dir}/{user_hash}/` with a `tantivy/` subdirectory,
/// opens (or creates) `db.sqlite`, and runs any pending schema migrations
/// via refinery.
///
/// This function is idempotent: calling it multiple times with the same
/// arguments is safe and will not produce errors.
///
/// Returns the path to the user directory on success.
pub fn provision_user_data(data_dir: &str, user_hash: &str) -> Result<PathBuf, String> {
    let user_dir = PathBuf::from(data_dir).join(user_hash);

    // Create the user directory and the tantivy subdirectory.
    let tantivy_dir = user_dir.join("tantivy");
    fs::create_dir_all(&tantivy_dir).map_err(|e| format!("failed to create directories: {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(mut perms) = fs::metadata(&user_dir).map(|m| m.permissions()) {
            perms.set_mode(0o700); // rwx------
            let _ = fs::set_permissions(&user_dir, perms);
        }
    }

    let db_path = user_dir.join("db.sqlite");
    let mut conn =
        Connection::open(&db_path).map_err(|e| format!("failed to open sqlite: {e}"))?;

    // Freed pages go back to the disk bit by bit (`crate::body_cache`). Only
    // takes effect on a new database: an older one is switched by its
    // one-time VACUUM.
    conn.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")
        .map_err(|e| format!("failed to set auto_vacuum: {e}"))?;
    conn.execute_batch("PRAGMA journal_mode=WAL;")
        .map_err(|e| format!("failed to enable WAL: {e}"))?;
    conn.execute_batch("PRAGMA foreign_keys=ON;")
        .map_err(|e| format!("failed to enable foreign keys: {e}"))?;

    run_user_migrations(&mut conn)?;

    Ok(user_dir)
}

/// Bring a user database up to the current schema. Run at login and when a
/// database is first opened by this process, so a deploy with a new migration
/// applies it without waiting for the next login (sessions survive restarts).
pub fn run_user_migrations(conn: &mut Connection) -> Result<(), String> {
    // Tests start a new database as a copy of one migrated once per process.
    #[cfg(test)]
    test_template::restore_if_empty(conn)?;
    embedded::migrations::runner()
        .run(conn)
        .map(|_| ())
        .map_err(|e| format!("failed to run migrations: {e}"))
}

/// One fully migrated user database per test process: running the ~150
/// migrations for every database a test makes was most of the suite's time.
/// A new database is a page-for-page copy of it (SQLite's backup API), which
/// is what the migrations would have built.
#[cfg(test)]
pub(crate) mod test_template {
    use std::sync::{LazyLock, Mutex};

    use rusqlite::{Connection, MAIN_DB};

    /// The user migrations as (version, SQL), from the same embedded set
    /// production runs, for tests that build a database up to some version.
    pub(crate) static MIGRATIONS: LazyLock<Vec<(u32, &'static str)>> = LazyLock::new(|| {
        let mut migrations = super::embedded::migrations::runner()
            .get_migrations()
            .iter()
            .map(|m| {
                let version = u32::try_from(m.version()).expect("migration version");
                let sql: &'static str = Box::leak(m.sql().unwrap_or_default().to_owned().into_boxed_str());
                (version, sql)
            })
            .collect::<Vec<_>>();
        migrations.sort_by_key(|&(version, _)| version);
        migrations
    });

    /// Built as `provision_user_data` builds a database (incremental
    /// auto-vacuum is kept in the header and so in every copy), in memory.
    static TEMPLATE: LazyLock<Mutex<Connection>> = LazyLock::new(|| {
        let mut conn = Connection::open_in_memory().expect("template database");
        conn.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; PRAGMA foreign_keys=ON;")
            .expect("template pragmas");
        super::embedded::migrations::runner().run(&mut conn).expect("template migrations");
        Mutex::new(conn)
    });

    /// Copy the template into `conn` when its database has no schema yet.
    pub(crate) fn restore_if_empty(conn: &mut Connection) -> Result<(), String> {
        let objects: i64 = conn
            .query_row("SELECT COUNT(*) FROM sqlite_schema", [], |r| r.get(0))
            .map_err(|e| format!("failed to read the schema: {e}"))?;
        if objects == 0 {
            restore(conn);
        }
        Ok(())
    }

    /// Overwrite `conn`'s main database with the template.
    pub(crate) fn restore(conn: &mut Connection) {
        let template = TEMPLATE.lock().unwrap_or_else(|e| e.into_inner());
        rusqlite::backup::Backup::new_with_names(&template, MAIN_DB, conn, MAIN_DB)
            .and_then(|b| b.step(-1).map(|_| ()))
            .expect("copy the template database");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_email_is_deterministic() {
        let email = "alice@example.com";
        let h1 = hash_email(email);
        let h2 = hash_email(email);
        assert_eq!(h1, h2);
    }

    #[test]
    fn hash_email_differs_for_different_emails() {
        let h1 = hash_email("alice@example.com");
        let h2 = hash_email("bob@example.com");
        assert_ne!(h1, h2);
    }

    #[test]
    fn hash_email_produces_64_char_hex_string() {
        let h = hash_email("test@example.com");
        assert_eq!(h.len(), 64);
        assert!(
            h.chars().all(|c| c.is_ascii_hexdigit()),
            "hash should be hex-encoded"
        );
    }

    #[test]
    fn a_copy_of_the_test_template_is_what_the_migrations_build() {
        // Built by the migrations, as production builds a database.
        let mut migrated = Connection::open_in_memory().unwrap();
        migrated.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; PRAGMA foreign_keys=ON;").unwrap();
        embedded::migrations::runner().run(&mut migrated).unwrap();
        // Provisioned in a test: the template's copy.
        let tmp = tempfile::tempdir().unwrap();
        let dir = provision_user_data(tmp.path().to_str().unwrap(), &hash_email("t@example.com")).unwrap();
        let copy = Connection::open(dir.join("db.sqlite")).unwrap();
        let schema = |c: &Connection| -> Vec<(String, Option<String>)> {
            let mut st = c.prepare("SELECT name, sql FROM sqlite_schema ORDER BY name").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
        };
        assert_eq!(schema(&copy), schema(&migrated));
        let applied = |c: &Connection| -> i64 { c.query_row("SELECT COUNT(*) FROM refinery_schema_history", [], |r| r.get(0)).unwrap() };
        assert_eq!(applied(&copy), applied(&migrated));
        let pragma = |name: &str| -> String { copy.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, rusqlite::types::Value>(0)).map(|v| format!("{v:?}")).unwrap() };
        assert_eq!(pragma("journal_mode"), "Text(\"wal\")");
        assert_eq!(pragma("auto_vacuum"), "Integer(2)", "incremental");
    }

    #[test]
    fn provision_creates_directories_and_db() {
        let tmp = tempfile::tempdir().expect("failed to create temp dir");
        let data_dir = tmp.path().to_str().unwrap();
        let user_hash = hash_email("test@example.com");

        let user_dir = provision_user_data(data_dir, &user_hash).expect("provisioning failed");

        assert!(user_dir.exists(), "user directory should exist");
        assert!(user_dir.join("db.sqlite").exists(), "db.sqlite should exist");
        assert!(
            user_dir.join("tantivy").is_dir(),
            "tantivy/ subdirectory should exist"
        );
    }

    #[test]
    fn provision_is_idempotent() {
        let tmp = tempfile::tempdir().expect("failed to create temp dir");
        let data_dir = tmp.path().to_str().unwrap();
        let user_hash = hash_email("idem@example.com");

        let dir1 = provision_user_data(data_dir, &user_hash).expect("first call failed");
        let dir2 = provision_user_data(data_dir, &user_hash).expect("second call failed");

        assert_eq!(dir1, dir2);
        assert!(dir2.join("db.sqlite").exists());
        assert!(dir2.join("tantivy").is_dir());
    }

    #[test]
    fn migration_creates_user_meta_table() {
        let tmp = tempfile::tempdir().expect("failed to create temp dir");
        let data_dir = tmp.path().to_str().unwrap();
        let user_hash = hash_email("meta@example.com");

        let user_dir = provision_user_data(data_dir, &user_hash).expect("provisioning failed");

        let conn =
            rusqlite::Connection::open(user_dir.join("db.sqlite")).expect("failed to open db");

        let value: String = conn
            .query_row(
                "SELECT value FROM user_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .expect("failed to query user_meta");

        assert_eq!(value, "1");
    }

    /// V155 (several own calendars): an existing database's events all go
    /// into the default calendar it makes, unnamed and blue as before; every
    /// event gets its iCalendar UID (a changed occurrence its series'); and
    /// running the migrations again changes nothing.
    #[test]
    fn calendars_migration_puts_existing_events_into_the_default_calendar() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        embedded::migrations::runner().set_target(refinery::Target::Version(154)).run(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO calendar_events (id, title, start_time, end_time, color) VALUES ('a', 'Dentist', '2026-12-03T09:00:00', '2026-12-03T10:00:00', 'red');
             INSERT INTO calendar_events (id, title, start_time, end_time, source, source_uid) VALUES ('b', 'Invited', '2026-12-04T09:00:00Z', '2026-12-04T10:00:00Z', 'invite', 'abc@example.com');
             INSERT INTO calendar_events (id, title, start_time, end_time, recurrence_rule) VALUES ('s', 'Practice', '2026-12-01T18:00:00', '2026-12-01T19:00:00', 'FREQ=WEEKLY');
             INSERT INTO calendar_events (id, title, start_time, end_time, series_id, recurrence_id) VALUES ('s_20261208T180000', 'Moved', '2026-12-08T19:00:00', '2026-12-08T20:00:00', 's', '2026-12-08T18:00:00');",
        )
        .unwrap();
        run_user_migrations(&mut conn).unwrap();

        let cals: Vec<(i64, String, String, i64)> = conn
            .prepare("SELECT id, name, color, is_default FROM calendars")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(cals, [(1, String::new(), "blue".to_string(), 1)]);
        let events: Vec<(String, i64, String, i64, Option<String>)> = conn
            .prepare("SELECT id, calendar_id, uid, revision, color FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let row = |id: &str, uid: &str, color: Option<&str>| (id.to_string(), 1, uid.to_string(), 1, color.map(str::to_string));
        assert_eq!(
            events,
            [row("a", "a@rave", Some("red")), row("b", "abc@example.com", None), row("s", "s@rave", None), row("s_20261208T180000", "s@rave", None)]
        );
        let logged: i64 = conn.query_row("SELECT COUNT(*) FROM calendar_changes", [], |r| r.get(0)).unwrap();
        assert_eq!(logged, 0, "the back-fill is no change");
        // What the app reads is as before: the same events, colours kept.
        let listed = crate::db::calendar::list_events(&conn, "2026-12-01T00:00:00", "2026-12-09T00:00:00").unwrap();
        assert_eq!(listed.iter().filter(|e| e.calendar_id == Some(1)).count(), listed.len());
        assert_eq!(listed.iter().find(|e| e.id == "a").unwrap().color.as_deref(), Some("red"));

        // Again: nothing more happens.
        run_user_migrations(&mut conn).unwrap();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM calendars", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 1);
    }
    /// V156 (scheduling): existing events start at SEQUENCE 0, organized by
    /// nobody yet, and the outbox and iTIP log take what Rave sends.
    #[test]
    fn scheduling_migration_keeps_events_and_adds_the_itip_log() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        embedded::migrations::runner().set_target(refinery::Target::Version(155)).run(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO calendar_events (id, title, start_time, end_time, attendees) VALUES ('a', 'Planning', '2027-01-05T09:00:00Z', '2027-01-05T10:00:00Z', '[\"bob@example.com\"]');",
        )
        .unwrap();
        run_user_migrations(&mut conn).unwrap();
        let row: (i64, Option<String>, i64, Option<String>, i64) = conn
            .query_row("SELECT sequence, dtstamp, i_organize, guest_status, revision FROM calendar_events WHERE id = 'a'", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap();
        assert_eq!(row, (0, None, 0, None, 1));
        conn.execute(
            "INSERT INTO itip_log (at, direction, method, ical_uid, sequence, message_id, peer, target, outcome) VALUES (1, 'in', 'REPLY', 'a@rave', 0, '<m@example.com>', 'bob@example.com', 'a', 'applied')",
            [],
        )
        .unwrap();
        let again = conn.execute(
            "INSERT INTO itip_log (at, direction, method, ical_uid, sequence, message_id, peer, target, outcome) VALUES (2, 'in', 'REPLY', 'a@rave', 0, '<m@example.com>', 'bob@example.com', 'a', 'applied')",
            [],
        );
        assert!(again.is_err(), "one message is applied once");
        assert!(conn.execute("INSERT INTO itip_log (at, direction, method, ical_uid, sequence, message_id, peer, target, outcome) VALUES (1, 'sideways', 'REPLY', 'u', 0, 'm', 'p', 't', 'o')", []).is_err());
        let with_calendar: i64 = conn.query_row("SELECT COUNT(calendar) FROM outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(with_calendar, 0, "the outbox has its calendar column");
        let organizer: Option<i64> = conn.query_row("SELECT organizer_identity_id FROM calendars WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert!(organizer.is_none());
    }
}
