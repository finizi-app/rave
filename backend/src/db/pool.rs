use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use r2d2::{CustomizeConnection, Pool};
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::Connection;

use crate::users::flags::UserFlags;
use crate::users::gate::UserGate;

/// Why a pool could not open a connection.
///
/// r2d2 reports each failure through the `log` crate, which Rave does not
/// print, and then only says that it timed out waiting for a connection. This
/// logs each failure (the SQLite error: locked, read-only, disk I/O and so on)
/// and keeps the last one for the error message.
#[derive(Debug, Clone)]
pub(crate) struct PoolErrors {
    db: &'static str,
    last: Arc<Mutex<Option<String>>>,
}

impl PoolErrors {
    pub(crate) fn new(db: &'static str) -> Self {
        Self { db, last: Arc::new(Mutex::new(None)) }
    }

    /// `error` with the last connection error, when there was one.
    pub(crate) fn explain(&self, error: impl std::fmt::Display) -> String {
        match self.last.lock().ok().and_then(|l| l.clone()) {
            Some(last) => format!("{error} (last error: {last})"),
            None => error.to_string(),
        }
    }
}

impl r2d2::HandleError<rusqlite::Error> for PoolErrors {
    fn handle_error(&self, error: rusqlite::Error) {
        tracing::warn!(db = self.db, error = %error, "could not open a database connection");
        if let Ok(mut last) = self.last.lock() {
            *last = Some(error.to_string());
        }
    }
}

/// Runs once per newly-created physical SQLite connection (not per checkout):
/// enables WAL journal mode and foreign key enforcement, plus:
/// - synchronous=FULL: a commit is on disk (the WAL fsynced) before it
///   returns. NORMAL could lose the last commits on a power cut, and not all
///   of this database is a cache that comes back from IMAP: the fetch ledger
///   (what reached this server, which lets cleanup trash mail at the other
///   account), its delivery results and the deletion records are written
///   after the fact and must survive. The price is one fsync per commit (see
///   docs/changes.md for numbers); Rave's writes are few and batched.
/// - cache_size: 32 MiB page cache per connection (default 2 MiB), filled only
///   as pages are read; up to 4 connections per user.
/// - mmap_size: read the file through the OS page cache (256 MiB window)
///   instead of copying every page into the connection's cache.
/// - temp_store=MEMORY: sorts and temp B-trees stay off the disk.
#[derive(Debug)]
pub(crate) struct PragmaCustomizer;

impl CustomizeConnection<Connection, rusqlite::Error> for PragmaCustomizer {
    fn on_acquire(&self, conn: &mut Connection) -> Result<(), rusqlite::Error> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;
             PRAGMA cache_size=-32768; PRAGMA mmap_size=268435456; PRAGMA temp_store=MEMORY;",
        )
    }
}

struct PoolEntry {
    pool: Pool<SqliteConnectionManager>,
    last_accessed: Instant,
}

/// Holds one r2d2 connection pool per user's SQLite database, created lazily
/// on first access. This replaces opening a fresh `Connection` (and re-running
/// its setup PRAGMAs) on every request.
///
/// Idle pools are dropped by the periodic eviction sweep (see
/// `spawn_eviction_sweep`) once unused for `idle_timeout`. If accepting a new
/// user would exceed `max_users` held pools, the least-recently-used pool is
/// evicted immediately to make room.
///
/// This is the only supported way to access a user's database - there is no
/// public function to open an unpooled `Connection` directly.
pub struct DbPoolManager {
    data_dir: String,
    max_connections_per_user: u32,
    idle_timeout: Duration,
    max_users: usize,
    pools: Arc<Mutex<HashMap<String, PoolEntry>>>,
    /// One lock per user, held while their pool is opened (and the database
    /// migrated) and while it is taken away: two requests do not migrate the
    /// same database at once, and a deletion waits for an opening under way.
    opening: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Users shut down (see `crate::users::shutdown`).
    gate: Arc<UserGate>,
    /// Disabled users and those who must change their password.
    flags: Arc<UserFlags>,
    /// Usage counters waiting to be written (`crate::internal_stats`).
    stats: Arc<crate::internal_stats::Counters>,
}

impl DbPoolManager {
    pub fn new(
        data_dir: String,
        max_connections_per_user: u32,
        idle_timeout: Duration,
        max_users: usize,
    ) -> Self {
        Self {
            data_dir,
            max_connections_per_user,
            idle_timeout,
            max_users,
            pools: Arc::new(Mutex::new(HashMap::new())),
            opening: Arc::new(Mutex::new(HashMap::new())),
            gate: Arc::new(UserGate::default()),
            flags: Arc::new(UserFlags::default()),
            stats: Arc::new(crate::internal_stats::Counters::from_env()),
        }
    }

    /// The directory the users' data is under (tests tell their
    /// environments apart by it).
    #[cfg(all(test, feature = "matrix"))]
    pub fn data_dir(&self) -> &str {
        &self.data_dir
    }

    /// The users' usage counters (`crate::internal_stats`), written to their
    /// databases every few seconds.
    pub fn stats(&self) -> &Arc<crate::internal_stats::Counters> {
        &self.stats
    }

    /// Which users are shut down; shared with whatever else writes under
    /// their directory.
    pub fn gate(&self) -> &Arc<UserGate> {
        &self.gate
    }

    /// Held here, next to the gate, since every request path that needs them
    /// already has the manager.
    pub fn flags(&self) -> &Arc<UserFlags> {
        &self.flags
    }

    /// Whether the user has a database (`DATA_DIR/<user_hash>/db.sqlite`),
    /// without creating one: a request made with a bearer token checks this
    /// before touching the database, which would otherwise make an empty one.
    pub fn has_user_db(&self, user_hash: &str) -> bool {
        valid_user_hash(user_hash) && Path::new(&self.data_dir).join(user_hash).join("db.sqlite").is_file()
    }

    /// Drop the user's pool (see `crate::users::shutdown`) and hand it back,
    /// so the caller can wait for connections still in use before dropping it
    /// (that closes the file).
    pub(crate) fn take_pool(&self, user_hash: &str) -> Option<Pool<SqliteConnectionManager>> {
        let opening = self.opener().user_lock(user_hash);
        let _opening = opening.lock().unwrap_or_else(|e| e.into_inner());
        self.pools.lock().expect("db pool map poisoned").remove(user_hash).map(|e| e.pool)
    }

    /// Whether a pool is held for the user.
    #[cfg(test)]
    pub(crate) fn has_pool(&self, user_hash: &str) -> bool {
        self.pools.lock().expect("db pool map poisoned").contains_key(user_hash)
    }

    /// The pool for `user_hash` when one is held (a map lookup).
    fn held_pool(&self, user_hash: &str) -> Result<Option<Pool<SqliteConnectionManager>>, String> {
        // Checked under the map lock, so a deletion that takes the pool after
        // closing the gate cannot miss one created meanwhile.
        let mut pools = self.pools.lock().expect("db pool map poisoned");
        if self.gate.is_deleted(user_hash) {
            return Err("This user's data is being removed".to_string());
        }
        Ok(pools.get_mut(user_hash).map(|entry| {
            entry.last_accessed = Instant::now();
            entry.pool.clone()
        }))
    }

    fn opener(&self) -> Opener {
        Opener {
            data_dir: self.data_dir.clone(),
            max_connections_per_user: self.max_connections_per_user,
            max_users: self.max_users,
            pools: self.pools.clone(),
            opening: self.opening.clone(),
            gate: self.gate.clone(),
        }
    }

    /// Returns the pool for `user_hash`, creating it (and the user's data
    /// directory) on first access. An existing database gets the migrations
    /// added since (an error, and no pool, when they fail); a new one is not
    /// migrated here - call `auth::user_data::provision_user_data` first.
    ///
    /// Opening (file, migrations, `PRAGMA optimize`) runs on a blocking
    /// thread and outside the map lock: other users' requests do not wait
    /// for it, nor does the async executor.
    async fn get_pool(&self, user_hash: &str) -> Result<Pool<SqliteConnectionManager>, String> {
        if let Some(pool) = self.held_pool(user_hash)? {
            return Ok(pool);
        }
        let opener = self.opener();
        let user_hash = user_hash.to_string();
        tokio::task::spawn_blocking(move || opener.open(&user_hash))
            .await
            .map_err(|e| format!("Opening the user database panicked: {e}"))?
    }

    /// Drops any pool unused for longer than `idle_timeout`.
    fn evict_idle(&self) {
        let idle_timeout = self.idle_timeout;
        let mut pools = self.pools.lock().expect("db pool map poisoned");
        pools.retain(|_, entry| entry.last_accessed.elapsed() < idle_timeout);
    }

    /// At shutdown: fold each open database's WAL back into the main file
    /// (`wal_checkpoint(TRUNCATE)`) and close the pools. A connection still in
    /// use is not waited for long; the WAL is crash-safe either way, this only
    /// leaves the files tidy. Blocking: call from `spawn_blocking`. Returns
    /// how many databases were checkpointed.
    pub fn close_all(&self) -> usize {
        let pools: Vec<(String, PoolEntry)> = self.pools.lock().expect("db pool map poisoned").drain().collect();
        let mut done = 0;
        for (user_hash, entry) in pools {
            match entry.pool.get_timeout(Duration::from_millis(500)) {
                // `optimize` first: SQLite's advice for closing a connection
                // (statistics for what the run's queries used). On its own,
                // so a failure there (busy) does not skip the checkpoint.
                Ok(conn) => {
                    if let Err(e) = conn.execute_batch("PRAGMA optimize;") {
                        tracing::debug!(user_hash = %user_hash, error = %e, "PRAGMA optimize at shutdown failed");
                    }
                    match conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
                        Ok(()) => done += 1,
                        Err(e) => tracing::warn!(user_hash = %user_hash, error = %e, "WAL checkpoint at shutdown failed"),
                    }
                }
                Err(e) => tracing::warn!(user_hash = %user_hash, error = %e, "Database busy at shutdown, not checkpointed"),
            }
        }
        done
    }

    /// Spawns a background task that periodically evicts idle pools. The
    /// sweep runs every minute regardless of the configured timeout, so
    /// timeouts as short as ~1 minute are still enforced promptly.
    pub fn spawn_eviction_sweep(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                self.evict_idle();
            }
        });
    }
}

/// What opening a user's pool needs, owned so it can run on a blocking
/// thread (see [`DbPoolManager::get_pool`]).
struct Opener {
    data_dir: String,
    max_connections_per_user: u32,
    max_users: usize,
    pools: Arc<Mutex<HashMap<String, PoolEntry>>>,
    opening: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    gate: Arc<UserGate>,
}

impl Opener {
    fn user_lock(&self, user_hash: &str) -> Arc<Mutex<()>> {
        self.opening.lock().expect("db opening map poisoned").entry(user_hash.to_string()).or_default().clone()
    }

    /// Blocking: opens (and migrates) the user's database and keeps the pool.
    fn open(&self, user_hash: &str) -> Result<Pool<SqliteConnectionManager>, String> {
        let lock = self.user_lock(user_hash);
        let _opening = lock.lock().unwrap_or_else(|e| e.into_inner());
        // Opened by the request this one waited for, or being removed.
        {
            let mut pools = self.pools.lock().expect("db pool map poisoned");
            if self.gate.is_deleted(user_hash) {
                return Err("This user's data is being removed".to_string());
            }
            if let Some(entry) = pools.get_mut(user_hash) {
                entry.last_accessed = Instant::now();
                return Ok(entry.pool.clone());
            }
        }

        let dir = Path::new(&self.data_dir).join(user_hash);
        fs::create_dir_all(&dir).map_err(|e| format!("Failed to create db dir: {e}"))?;
        let db_path = dir.join("db.sqlite");
        let existed = db_path.exists();

        let manager = SqliteConnectionManager::file(&db_path);
        let errors = PoolErrors::new("user");
        let builder = Pool::builder();
        // Tests of a database that cannot be opened end in seconds rather
        // than after r2d2's default 30 s of retries.
        #[cfg(test)]
        let builder = builder.connection_timeout(Duration::from_secs(5));
        let pool = builder
            .max_size(self.max_connections_per_user)
            .connection_customizer(Box::new(PragmaCustomizer))
            .error_handler(Box::new(errors.clone()))
            .build(manager)
            .map_err(|e| format!("Failed to build connection pool: {}", errors.explain(e)))?;

        // An existing database may predate migrations added since the user's
        // last login; new ones are provisioned (and migrated) at login. One
        // whose migrations fail is not used (code would meet a schema it
        // does not know); the pool is not kept, so the next request tries
        // again.
        if existed {
            let mut conn = pool.get().map_err(|e| {
                tracing::error!(error = %e, "Could not open user database for migrations; not using it");
                format!("Could not open the user database: {e}")
            })?;
            crate::auth::user_data::run_user_migrations(&mut conn).map_err(|e| {
                tracing::error!(error = %e, "Migrating user database failed; not using it until a migration succeeds");
                format!("The user database could not be upgraded: {e}")
            })?;
            // Query planner statistics: nothing else ever runs ANALYZE. The
            // 0x10002 form (SQLite's advice for opening a database) analyzes
            // only tables that need it, with a work limit, so it stays cheap.
            if let Err(e) = conn.execute_batch("PRAGMA optimize=0x10002;") {
                tracing::debug!(error = %e, "PRAGMA optimize at open failed");
            }
        }

        let mut pools = self.pools.lock().expect("db pool map poisoned");
        if self.gate.is_deleted(user_hash) {
            return Err("This user's data is being removed".to_string());
        }
        if pools.len() >= self.max_users
            && let Some(lru_key) = pools
                .iter()
                .min_by_key(|(_, entry)| entry.last_accessed)
                .map(|(k, _)| k.clone())
        {
            pools.remove(&lru_key);
        }
        pools.insert(
            user_hash.to_string(),
            PoolEntry {
                pool: pool.clone(),
                last_accessed: Instant::now(),
            },
        );
        Ok(pool)
    }
}

tokio::task_local! {
    static AGENT: bool;
}

thread_local! {
    static AGENT_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` as an MCP agent's work: the database work it does through
/// [`with_user_db`] sees [`by_agent`] (a shared board marks the agent's card
/// changes as an agent's, so members and the user's own Rave tell them apart).
pub async fn as_agent<F: std::future::Future>(f: F) -> F::Output {
    AGENT.scope(true, f).await
}

/// Whether the task running now is an MCP agent's ([`as_agent`]): on the
/// async side, before any database work (calendars shared with the user are
/// never an agent's to see, `calendar::sharing`).
pub fn in_agent_task() -> bool {
    AGENT.try_with(|a| *a).unwrap_or(false)
}

/// Whether the database work on this thread is an MCP agent's ([`as_agent`]).
pub fn by_agent() -> bool {
    AGENT_HERE.with(|a| a.get())
}

/// Sets [`by_agent`] for a blocking task and puts it back when dropped
/// (the blocking pool's threads are reused); tests set it directly.
#[must_use]
pub struct AgentHere(bool);

impl AgentHere {
    pub fn set(on: bool) -> AgentHere {
        AgentHere(AGENT_HERE.with(|a| a.replace(on)))
    }
}

impl Drop for AgentHere {
    fn drop(&mut self) {
        AGENT_HERE.with(|a| a.set(self.0));
    }
}

/// Runs `f` against a pooled connection for `user_hash`, off the async
/// executor thread. This is the only supported way to touch a user's SQLite
/// database from request or worker code.
pub async fn with_user_db<F, T>(manager: &DbPoolManager, user_hash: &str, f: F) -> Result<T, String>
where
    F: FnOnce(&Connection) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    let pool = manager.get_pool(user_hash).await?;
    let agent = AGENT.try_with(|a| *a).unwrap_or(false);
    tokio::task::spawn_blocking(move || {
        let conn = pool
            .get()
            .map_err(|e| format!("Failed to get pooled connection: {e}"))?;
        let _agent = AgentHere::set(agent);
        f(&conn)
    })
    .await
    .map_err(|e| format!("Blocking task panicked: {e}"))?
}

/// User directories are hex hashes; anything else is not ours to read.
pub fn valid_user_hash(user_hash: &str) -> bool {
    !user_hash.is_empty() && user_hash.len() <= 128 && user_hash.chars().all(|c| c.is_ascii_hexdigit())
}

/// Users with a database under `data_dir` (one scan of the directory, for
/// startup work that has to look at every user once).
pub fn users_with_db(data_dir: &str) -> Vec<String> {
    let Ok(dirs) = fs::read_dir(data_dir) else {
        return Vec::new();
    };
    let mut users: Vec<String> = dirs
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| valid_user_hash(name))
        .filter(|name| Path::new(data_dir).join(name).join("db.sqlite").exists())
        .collect();
    users.sort();
    users
}

/// Opens an in-memory SQLite database with the full user schema, copied
/// from the test process's template (see `auth::user_data::test_template`).
#[cfg(test)]
pub fn open_test_db() -> Connection {
    let mut conn = Connection::open_in_memory().expect("Failed to open in-memory SQLite");
    crate::auth::user_data::test_template::restore(&mut conn);
    conn.execute_batch("PRAGMA foreign_keys=ON;")
        .expect("Failed to enable foreign keys");
    conn
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::user_data::test_template::MIGRATIONS;

    /// Apply the migrations after the database's `user_version` (the tests
    /// below build an older schema by hand and mark how far they got).
    fn migrate_rest(conn: &Connection) {
        let current: u32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v > current) {
            conn.execute_batch(sql).unwrap_or_else(|e| panic!("V{version:03}: {e}"));
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
    }

    /// V082 rebuilds the calendar source tables (a wider kind CHECK) without
    /// losing subscriptions, their calendars' settings or events.
    #[test]
    fn caldav_migration_keeps_subscriptions() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 82) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO cal_sources (id, kind, name, url_enc, host, status, next_sync_at) VALUES (7, 'ics', 'Fixtures', x'0102', 'example.com', 'ok', 99);
             INSERT INTO cal_calendars (id, source_id, name, color, visible, reminder_minutes) VALUES (3, 7, 'Fixtures', 'green', 0, 15);
             INSERT INTO cal_events (calendar_id, event_id, summary, start_time, end_time) VALUES (3, 'k1', 'Match', '2027-01-01', '2027-01-02');",
        )
        .unwrap();
        let (_, v82) = MIGRATIONS.iter().find(|(v, _)| *v == 82).unwrap();
        conn.execute_batch(v82).unwrap();
        let row: (String, Vec<u8>, i64, String, i64, Option<i64>) = conn
            .query_row(
                "SELECT s.name, s.url_enc, s.next_sync_at, c.color, c.visible, c.reminder_minutes FROM cal_sources s JOIN cal_calendars c ON c.source_id = s.id",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .unwrap();
        assert_eq!(row, ("Fixtures".to_string(), vec![1, 2], 99, "green".to_string(), 0, Some(15)));
        let id: String = conn.query_row("SELECT id FROM remote_events", [], |r| r.get(0)).unwrap();
        assert_eq!(id, "cal:3:k1");
        conn.execute("INSERT INTO cal_sources (kind, name, url_enc) VALUES ('caldav', 'Server', x'00')", []).unwrap();
        let next: i64 = conn.query_row("SELECT MAX(id) FROM cal_sources", [], |r| r.get(0)).unwrap();
        assert_eq!(next, 8, "ids go on after the kept ones");
    }

    /// V117 rebuilds task_lists and tasks (kind 'matrix' for shared boards)
    /// without losing lists, tasks or their ids.
    #[test]
    fn task_boards_migration_keeps_lists_and_tasks() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 117) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO task_lists (id, kind, source_id, remote_id, name, color, detached, position) VALUES (4, 'caldav', 2, 'https://dav.example.com/t/', 'Work', 'green', 0, 3);
             INSERT INTO tasks (id, list_id, uid, href, raw, title, due, reminder_minutes, mail_uid) VALUES ('t1', 4, 'u1', '/t/u1.ics', 'BEGIN:VCALENDAR', 'Report', '2027-01-02', 15, 9);",
        )
        .unwrap();
        let (_, v117) = MIGRATIONS.iter().find(|(v, _)| *v == 117).unwrap();
        conn.execute_batch(v117).unwrap();
        let row: (String, String, i64, String, Option<i64>, Option<i64>, String, i64, String) = conn
            .query_row(
                "SELECT l.name, l.color, l.position, t.title, t.reminder_minutes, t.mail_uid, t.order_key, t.archived, l.view_mode
                 FROM task_lists l JOIN tasks t ON t.list_id = l.id WHERE t.id = 't1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
            )
            .unwrap();
        assert_eq!(row, ("Work".into(), "green".into(), 3, "Report".into(), Some(15), Some(9), String::new(), 0, "list".into()));
        conn.execute("INSERT INTO task_lists (kind, remote_id, name) VALUES ('matrix', '!room:example.com', 'Board')", []).unwrap();
        let next: i64 = conn.query_row("SELECT MAX(id) FROM task_lists", [], |r| r.get(0)).unwrap();
        assert_eq!(next, 5, "ids go on after the kept ones");
        conn.execute("DELETE FROM task_lists WHERE id = 4", []).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "tasks still go with their list");
    }

    /// V137 turns a shared board's notify on/off into a level: on is `me`,
    /// off is `off`; boards without a row stay at the default.
    #[test]
    fn board_notify_level_migration_keeps_on_and_off() {
        let conn = Connection::open_in_memory().unwrap();
        for &(_, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 137) {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO task_lists (id, kind, remote_id, name) VALUES (1, 'matrix', '!a:example.com', 'A'), (2, 'matrix', '!b:example.com', 'B');
             INSERT INTO board_notify (list_id, enabled) VALUES (1, 1), (2, 0);",
        )
        .unwrap();
        let (_, v137) = MIGRATIONS.iter().find(|(v, _)| *v == 137).unwrap();
        conn.execute_batch(v137).unwrap();
        let level = |id: i64| conn.query_row("SELECT level FROM board_notify WHERE list_id = ?1", [id], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!((level(1).as_str(), level(2).as_str()), ("me", "off"));
        assert!(conn.execute("UPDATE board_notify SET level = 'loud' WHERE list_id = 1", []).is_err(), "only the three levels");
    }

    /// V087 makes the inbox's direct mail unknown again (for the backfill to
    /// classify by recipient); accounts' rows and other folders stay.
    #[test]
    fn inbox_source_migration_resets_direct_inbox_mail() {
        let conn = Connection::open_in_memory().unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 87) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch("INSERT INTO folders (name) VALUES ('INBOX'), ('Lists');").unwrap();
        for (folder, uid, source) in [("INBOX", 1, Some("")), ("INBOX", 2, Some("Work")), ("INBOX", 3, None), ("Lists", 4, Some(""))] {
            conn.execute(
                "INSERT INTO messages (folder, uid, subject, from_address, from_name, to_addresses, cc_addresses, date, flags, fetched_from) VALUES (?1, ?2, '', '', '', '[]', '[]', '', '', ?3)",
                rusqlite::params![folder, uid, source],
            )
            .unwrap();
        }
        let (_, v87) = MIGRATIONS.iter().find(|(v, _)| *v == 87).unwrap();
        conn.execute_batch(v87).unwrap();
        let mut stmt = conn.prepare("SELECT uid, fetched_from FROM messages ORDER BY uid").unwrap();
        let rows: Vec<(u32, Option<String>)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        assert_eq!(rows, vec![(1, None), (2, Some("Work".into())), (3, None), (4, Some(String::new()))]);
    }

    /// V107 makes inbox rows whose source names no connected account (a
    /// forged `X-Rave-Fetched-From`) and every row of a folder an account
    /// delivers into unknown again; the inbox's accounts' rows and direct
    /// mail, and other folders, stay.
    #[test]
    fn known_accounts_migration_resets_unknown_inbox_sources() {
        let conn = Connection::open_in_memory().unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 107) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO fetch_accounts (id, name, host, username, auth, password_enc, created_at, updated_at)
                 VALUES (1, 'Work', 'imap.work.example', 'anna@work.example', 'password', x'00', 0, 0);
             INSERT INTO fetch_accounts (id, name, host, username, auth, password_enc, created_at, updated_at, deliver_folder)
                 VALUES (2, 'Company', 'imap.company.example', 'anna@company.example', 'password', x'00', 0, 0, 'Company');
             INSERT INTO folders (name) VALUES ('INBOX'), ('Lists'), ('Company');",
        )
        .unwrap();
        let rows = [
            ("INBOX", 1, Some("Work")),
            ("INBOX", 2, Some("PayPal Security")),
            ("INBOX", 3, Some("")),
            ("INBOX", 4, None),
            ("Lists", 5, Some("PayPal Security")),
            ("Company", 6, Some("")),
            ("Company", 7, Some("Company")),
        ];
        for (folder, uid, source) in rows {
            conn.execute(
                "INSERT INTO messages (folder, uid, subject, from_address, from_name, to_addresses, cc_addresses, date, flags, fetched_from) VALUES (?1, ?2, '', '', '', '[]', '[]', '', '', ?3)",
                rusqlite::params![folder, uid, source],
            )
            .unwrap();
        }
        let (_, v107) = MIGRATIONS.iter().find(|(v, _)| *v == 107).unwrap();
        conn.execute_batch(v107).unwrap();
        let mut stmt = conn.prepare("SELECT uid, fetched_from FROM messages ORDER BY uid").unwrap();
        let got: Vec<(u32, Option<String>)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        assert_eq!(
            got,
            vec![(1, Some("Work".into())), (2, None), (3, Some(String::new())), (4, None), (5, Some("PayPal Security".into())), (6, None), (7, None)]
        );
    }

    /// V108 makes inbox sources unknown again when an account with its own
    /// folder has filters on (its addresses now count in the inbox), and
    /// leaves everything alone otherwise.
    #[test]
    fn filtered_accounts_migration_resets_inbox_sources() {
        let migrate = |deliver: &str, filters: i32| {
            let conn = Connection::open_in_memory().unwrap();
            for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 108) {
                conn.execute_batch(sql).unwrap();
                conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
            }
            conn.execute(
                "INSERT INTO fetch_accounts (id, name, host, username, auth, password_enc, created_at, updated_at, deliver_folder, apply_filters)
                 VALUES (1, 'Company', 'imap.company.example', 'anna@company.example', 'password', x'00', 0, 0, NULLIF(?1, ''), ?2)",
                rusqlite::params![deliver, filters],
            )
            .unwrap();
            conn.execute_batch("INSERT INTO folders (name) VALUES ('INBOX'), ('Company');").unwrap();
            for (folder, uid, source) in [("INBOX", 1, Some("")), ("INBOX", 2, Some("Company")), ("INBOX", 3, None), ("Company", 4, Some("Company"))] {
                conn.execute(
                    "INSERT INTO messages (folder, uid, subject, from_address, from_name, to_addresses, cc_addresses, date, flags, fetched_from) VALUES (?1, ?2, '', '', '', '[]', '[]', '', '', ?3)",
                    rusqlite::params![folder, uid, source],
                )
                .unwrap();
            }
            let (_, v108) = MIGRATIONS.iter().find(|(v, _)| *v == 108).unwrap();
            conn.execute_batch(v108).unwrap();
            let mut stmt = conn.prepare("SELECT fetched_from FROM messages ORDER BY uid").unwrap();
            stmt.query_map([], |r| r.get::<_, Option<String>>(0)).unwrap().map(Result::unwrap).collect::<Vec<_>>()
        };
        let s = |v: &str| Some(v.to_string());
        assert_eq!(migrate("Company", 1), vec![None, None, None, s("Company")]);
        let unchanged = vec![s(""), s("Company"), None, s("Company")];
        assert_eq!(migrate("Company", 0), unchanged);
        assert_eq!(migrate("", 1), unchanged);
        assert_eq!(migrate("inbox", 1), unchanged);
    }

    /// V109 notes the cached rows still dated in the future for the sync to
    /// read again, per folder on the (folder, date_epoch) index.
    #[test]
    fn date_recheck_migration_notes_future_rows() {
        let conn = Connection::open_in_memory().unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 109) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch("INSERT INTO folders (name) VALUES ('INBOX'), ('Junk');").unwrap();
        let now = chrono::Utc::now().timestamp();
        for (folder, uid, epoch) in [("INBOX", 1, now - 86_400), ("INBOX", 2, now + 16 * 86_400), ("Junk", 3, now + 3600), ("Junk", 4, 0)] {
            conn.execute(
                "INSERT INTO messages (folder, uid, subject, from_address, from_name, to_addresses, cc_addresses, date, flags, date_epoch) VALUES (?1, ?2, '', '', '', '[]', '[]', '', '', ?3)",
                rusqlite::params![folder, uid, epoch],
            )
            .unwrap();
        }
        let (_, v109) = MIGRATIONS.iter().find(|(v, _)| *v == 109).unwrap();
        conn.execute_batch(v109).unwrap();
        let mut stmt = conn.prepare("SELECT folder, uid FROM date_recheck ORDER BY uid").unwrap();
        let got: Vec<(String, u32)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
        assert_eq!(got, vec![("INBOX".to_string(), 2), ("Junk".to_string(), 3)]);

        let plan: Vec<String> = conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT folder, uid FROM messages WHERE folder IN (SELECT name FROM folders) AND date_epoch > CAST(strftime('%s', 'now') AS INTEGER)",
            )
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(plan.iter().any(|p| p.contains("USING") && p.contains("INDEX") && p.contains("date_epoch>?")), "{plan:?}");
    }

    /// V083 makes CalDAV calendars the server lets the user write to
    /// writable, and has them expanded again (to learn their occurrences);
    /// subscriptions stay read-only.
    #[test]
    fn caldav_write_migration_follows_the_servers_permission() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 83) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO cal_sources (id, kind, name, url_enc) VALUES (1, 'caldav', 'Server', x'00'), (2, 'ics', 'Feed', x'00');
             INSERT INTO cal_calendars (id, source_id, remote_id, name, can_write, expanded_at) VALUES
                 (1, 1, 'https://dav.example.com/a/', 'A', 1, 99), (2, 1, 'https://dav.example.com/b/', 'B', 0, 99), (3, 2, '', 'Feed', 0, 99);
             INSERT INTO cal_events (calendar_id, event_id, summary, start_time, end_time) VALUES (1, 'k1', 'Kept', '2027-01-01', '2027-01-02');",
        )
        .unwrap();
        let (_, v83) = MIGRATIONS.iter().find(|(v, _)| *v == 83).unwrap();
        conn.execute_batch(v83).unwrap();
        let rows: Vec<(i64, i64, i64)> = conn
            .prepare("SELECT id, writable, expanded_at FROM cal_calendars ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, [(1, 1, 0), (2, 0, 0), (3, 0, 99)]);
        let (id, kind, rid): (String, String, Option<String>) =
            conn.query_row("SELECT id, kind, recurrence_id FROM remote_events", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((id.as_str(), kind.as_str(), rid), ("cal:1:k1", "caldav", None));
    }

    /// V084 rebuilds the calendar source tables (a `graph` kind) keeping
    /// every source, calendar, event and CalDAV object with its ids.
    #[test]
    fn graph_migration_keeps_sources_and_objects() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 84) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO cal_sources (id, kind, name, url_enc, login, secret_enc, origins) VALUES (4, 'caldav', 'Server', x'01', 'alex', x'02', '[]');
             INSERT INTO cal_calendars (id, source_id, remote_id, name, can_write, writable, sync_token) VALUES (9, 4, 'https://dav.example.com/a/', 'A', 1, 1, 'tok');
             INSERT INTO cal_objects (calendar_id, href, url_path, etag, raw) VALUES (9, '/a/x.ics', '/a/x.ics', '\"1\"', 'BEGIN:VCALENDAR');
             INSERT INTO cal_events (calendar_id, event_id, summary, start_time, end_time, object_href, recurrence_id, rrule)
                 VALUES (9, 'k1', 'Kept', '2027-01-01T09:00:00Z', '2027-01-01T10:00:00Z', '/a/x.ics', 'T20270101T090000', 'FREQ=DAILY');",
        )
        .unwrap();
        let (_, v84) = MIGRATIONS.iter().find(|(v, _)| *v == 84).unwrap();
        conn.execute_batch(v84).unwrap();
        let (login, token, raw): (String, String, String) = conn
            .query_row(
                "SELECT s.login, c.sync_token, o.raw FROM cal_sources s JOIN cal_calendars c ON c.source_id = s.id JOIN cal_objects o ON o.calendar_id = c.id",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((login.as_str(), token.as_str(), raw.as_str()), ("alex", "tok", "BEGIN:VCALENDAR"));
        let (id, series, guest): (String, String, i64) =
            conn.query_row("SELECT id, series_id, guest_copy FROM remote_events", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((id.as_str(), series.as_str(), guest), ("cal:9:k1", "9:/a/x.ics", 0));
        conn.execute("INSERT INTO cal_sources (kind, name, url_enc, fetch_account_id) VALUES ('graph', 'Outlook', x'', 3)", []).unwrap();
        let next: i64 = conn.query_row("SELECT MAX(id) FROM cal_sources", [], |r| r.get(0)).unwrap();
        assert_eq!(next, 5, "ids go on after the kept ones");
    }

    /// V104 makes the address-book tables again (a book of a Google account)
    /// keeping every book and vCard with its ids, the contacts' links, and
    /// the cascade from a removed CalDAV account.
    #[test]
    fn google_contacts_migration_keeps_books_and_cards() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 104) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO cal_sources (id, kind, name, url_enc) VALUES (4, 'caldav', 'Server', x'01');
             INSERT INTO card_books (id, source_id, remote_id, name, can_write, sync_token, enabled) VALUES (7, 4, 'https://dav.example.com/ab/', 'Friends', 1, 'tok', 0);
             INSERT INTO card_objects (book_id, href, url_path, etag, uid, raw) VALUES (7, '/ab/a.vcf', '/ab/a.vcf', '\"1\"', 'a', 'BEGIN:VCARD');
             INSERT INTO contacts (id, email, book_id, card_href, source) VALUES ('c1', 'a@example.com', 7, '/ab/a.vcf', 'carddav');",
        )
        .unwrap();
        let (_, v104) = MIGRATIONS.iter().find(|(v, _)| *v == 104).unwrap();
        // As refinery runs it: in a transaction, foreign keys on.
        conn.execute_batch(&format!("BEGIN; {v104} COMMIT;")).unwrap();
        let (name, token, enabled, raw): (String, String, i64, String) = conn
            .query_row("SELECT b.name, b.sync_token, b.enabled, o.raw FROM card_books b JOIN card_objects o ON o.book_id = b.id WHERE b.id = 7", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!((name.as_str(), token.as_str(), enabled, raw.as_str()), ("Friends", "tok", 0, "BEGIN:VCARD"));
        conn.execute("INSERT INTO google_accounts (id, email, refresh_token_enc) VALUES (2, 'me@example.com', x'00')", []).unwrap();
        conn.execute("INSERT INTO card_books (google_id, remote_id, name, can_write) VALUES (2, 'people/me', 'My Contacts', 1)", []).unwrap();
        let next: i64 = conn.query_row("SELECT MAX(id) FROM card_books", [], |r| r.get(0)).unwrap();
        assert_eq!(next, 8, "ids go on after the kept ones");
        assert!(conn.execute("INSERT INTO card_books (source_id, google_id, remote_id, name) VALUES (4, 2, 'x', 'Both')", []).is_err(), "one owner");
        assert!(conn.execute("INSERT INTO card_books (remote_id, name) VALUES ('x', 'None')", []).is_err(), "an owner");
        let fk: String = conn.query_row("SELECT \"table\" FROM pragma_foreign_key_list('card_objects')", [], |r| r.get(0)).unwrap();
        assert_eq!(fk, "card_books");
        conn.execute("DELETE FROM cal_sources WHERE id = 4", []).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM card_objects", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "a removed account's books and cards go with it");
        conn.execute("DELETE FROM google_accounts WHERE id = 2", []).unwrap();
        let books: i64 = conn.query_row("SELECT COUNT(*) FROM card_books", [], |r| r.get(0)).unwrap();
        assert_eq!(books, 0);
    }

    /// V105 keeps the ids of books removed before V104 from coming back (as
    /// far as contacts still name them) and makes contacts of a gone book
    /// Rave's own, removing none.
    #[test]
    fn card_book_ids_migration_detaches_contacts_of_gone_books() {
        let conn = Connection::open_in_memory().unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 105) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO cal_sources (id, kind, name, url_enc) VALUES (4, 'caldav', 'Server', x'01');
             INSERT INTO card_books (id, source_id, remote_id, name) VALUES (3, 4, 'https://dav.example.com/ab/', 'Friends');
             INSERT INTO contacts (id, email, book_id, card_href, source, local_fields, photo) VALUES ('kept', 'a@example.com', 3, '/ab/a.vcf', 'carddav', NULL, 'v1');
             INSERT INTO contacts (id, email, book_id, card_href, source, local_fields, photo) VALUES ('stray', 'b@example.com', 9, '/old/b.vcf', 'manual', '{}', 'v2');",
        )
        .unwrap();
        let (_, v105) = MIGRATIONS.iter().find(|(v, _)| *v == 105).unwrap();
        conn.execute_batch(&format!("BEGIN; {v105} COMMIT;")).unwrap();
        let stray: (Option<i64>, Option<String>, Option<String>, String) =
            conn.query_row("SELECT book_id, card_href, local_fields, photo FROM contacts WHERE id = 'stray'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!(stray, (None, None, None, String::new()));
        let kept: Option<i64> = conn.query_row("SELECT book_id FROM contacts WHERE id = 'kept'", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, Some(3));
        conn.execute("INSERT INTO card_books (source_id, remote_id, name) VALUES (4, 'https://dav.example.com/new/', 'New')", []).unwrap();
        assert_eq!(conn.last_insert_rowid(), 10, "after the largest id a contact named");
        let tries: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('card_objects') WHERE name IN ('photo_tries', 'photo_retry_at')", [], |r| r.get(0)).unwrap();
        assert_eq!(tries, 2);
    }

    /// V106 lets contacts be without an address ('') while addresses stay
    /// unique, keeping every contact, its id, groups, photo and book link.
    #[test]
    fn contacts_without_address_migration_keeps_everything() {
        const ROW: &str = "SELECT id, email || '|' || name || '|' || company || '|' || is_favorite || '|' || contact_count || '|' || source || '|' || COALESCE(book_id, '') || '|' \
                           || COALESCE(card_href, '') || '|' || phones || '|' || emails || '|' || COALESCE(local_fields, '') || '|' || COALESCE(photo, '') FROM contacts ORDER BY id";
        let rows = |conn: &Connection| -> Vec<(String, String)> {
            let mut st = conn.prepare(ROW).unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
        };
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 106) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO cal_sources (id, kind, name, url_enc) VALUES (4, 'caldav', 'Server', x'01');
             INSERT INTO card_books (id, source_id, remote_id, name, can_write) VALUES (3, 4, 'https://dav.example.com/ab/', 'Friends', 1);
             INSERT INTO card_objects (book_id, href, url_path, raw) VALUES (3, '/ab/a.vcf', '/ab/a.vcf', 'BEGIN:VCARD');
             INSERT INTO contacts (id, email, name, company, is_favorite, contact_count, source, book_id, card_href, phones, emails, local_fields, photo)
                 VALUES ('anna', 'anna@example.com', 'Anna', 'Acme', 1, 12, 'carddav', 3, '/ab/a.vcf', '[{\"value\":\"+46 70 1\",\"types\":[\"cell\"]}]', '[{\"value\":\"a2@example.com\"}]', '{}', 'v1');
             INSERT INTO contacts (id, email, name, source, photo) VALUES ('bo', 'Bo@Example.com', 'Bo', 'manual', 'p1');
             INSERT INTO contacts (id, email, name, source) VALUES ('empty', '', 'Old empty', 'manual');
             INSERT INTO contact_groups (id, name) VALUES ('g1', 'Friends');
             INSERT INTO contact_group_members (group_id, contact_id) VALUES ('g1', 'anna'), ('g1', 'bo');
             INSERT INTO contact_photos (contact_id, mime, data, version) VALUES ('bo', 'image/png', x'89504E47', 'p1');",
        )
        .unwrap();
        let before = rows(&conn);
        let (_, v106) = MIGRATIONS.iter().find(|(v, _)| *v == 106).unwrap();
        // As refinery runs it: in a transaction, foreign keys on.
        conn.execute_batch(&format!("BEGIN; {v106} COMMIT;")).unwrap();
        assert_eq!(rows(&conn), before, "every contact as it was");
        let members: i64 = conn.query_row("SELECT COUNT(*) FROM contact_group_members", [], |r| r.get(0)).unwrap();
        let photos: i64 = conn.query_row("SELECT COUNT(*) FROM contact_photos", [], |r| r.get(0)).unwrap();
        assert_eq!((members, photos), (2, 1), "groups and photos kept");
        // Any number without an address; an address stays unique.
        conn.execute("INSERT INTO contacts (id, email, name) VALUES ('p1', '', 'Plumber')", []).unwrap();
        conn.execute("INSERT INTO contacts (id, email, name) VALUES ('p2', '', 'Painter')", []).unwrap();
        assert!(conn.execute("INSERT INTO contacts (id, email) VALUES ('dup', 'anna@example.com')", []).is_err());
        let indexes: Vec<String> = {
            let mut st = conn.prepare("SELECT name FROM pragma_index_list('contacts') WHERE origin = 'c' ORDER BY name").unwrap();
            st.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
        };
        assert_eq!(indexes, ["idx_contacts_card", "idx_contacts_contact_count", "idx_contacts_email", "idx_contacts_email_nocase", "idx_contacts_last_contacted", "idx_contacts_name"]);
        let partial: i64 = conn.query_row("SELECT \"partial\" FROM pragma_index_list('contacts') WHERE name = 'idx_contacts_email'", [], |r| r.get(0)).unwrap();
        assert_eq!(partial, 1);
        // The foreign keys still hold.
        conn.execute("DELETE FROM contacts WHERE id = 'bo'", []).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM contact_group_members WHERE contact_id = 'bo'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    /// V069 links what belongs to one account in databases from before it:
    /// identities sending through an account, the identity with an account's
    /// address, and a Google calendar connection with the same address.
    #[test]
    fn accounts_migration_links_existing_data() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 69) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO fetch_accounts (id, name, host, username, auth, password_enc, created_at, updated_at)
                 VALUES (1, 'Gmail', 'imap.gmail.com', 'Anna@gmail.com', 'google', x'00', 0, 0),
                        (2, 'Work', 'imap.work.example', 'anna@work.example', 'password', x'00', 0, 0),
                        (3, 'Old', 'imap.old.example', 'anna-old', 'password', x'00', 0, 0);
             INSERT INTO identities (id, display_name, email, is_default) VALUES
                 (1, 'Anna', 'anna@here.example', 1),
                 (2, 'Anna', 'alias@work.example', 0),
                 (3, 'Anna', 'anna@gmail.com', 0),
                 (4, 'Anna', 'other@here.example', 0);
             INSERT INTO identity_smtp (identity_id, mode, account_id, host, port, security, updated_at)
                 VALUES (2, 'account', 2, 'smtp.work.example', 465, 'tls', 0),
                        (4, 'custom', NULL, 'smtp.relay.example', 587, 'starttls', 0);
             INSERT INTO google_accounts (id, email, refresh_token_enc) VALUES
                 (1, 'anna@gmail.com', x'00'), (2, 'work@corp.example', x'00');",
        )
        .unwrap();
        migrate_rest(&conn);
        let account_of = |id: i64| -> Option<i64> {
            conn.query_row("SELECT account_id FROM identities WHERE id = ?1", [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(account_of(1), None, "the mailbox's own address");
        assert_eq!(account_of(2), Some(2), "sends through Work");
        assert_eq!(account_of(3), Some(1), "the Gmail account's address");
        assert_eq!(account_of(4), None, "a custom server is no account");
        let calendar_of = |id: i64| -> Option<i64> {
            conn.query_row("SELECT fetch_account_id FROM google_accounts WHERE id = ?1", [id], |r| r.get(0)).unwrap()
        };
        assert_eq!(calendar_of(1), Some(1));
        assert_eq!(calendar_of(2), None, "no account with that address");
        let (folder, reply_to): (Option<String>, String) = conn
            .query_row("SELECT f.deliver_folder, i.reply_to FROM fetch_accounts f, identities i WHERE f.id = 1 AND i.id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((folder, reply_to.as_str()), (None, ""));
    }

    /// V070: the deep indexer's cursor moves from body_cached to `indexed`,
    /// without rewriting the rows that hold a body (DEFAULT 1); rows without
    /// a body are still to index. New rows start unindexed.
    #[test]
    fn indexed_cursor_migration() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 70) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO folders (name) VALUES ('INBOX');
             INSERT INTO messages (uid, folder, date, body_cached, body_text) VALUES
                 (1, 'INBOX', '', 1, 'a cached body'),
                 (2, 'INBOX', '', 0, NULL);",
        )
        .unwrap();
        migrate_rest(&conn);
        let state = |uid: u32| -> (i64, i64) {
            conn.query_row("SELECT indexed, body_opened_at FROM messages WHERE uid = ?1", [uid], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
        };
        assert_eq!(state(1), (1, 0), "a cached body was indexed when it was cached");
        assert_eq!(state(2), (0, 0), "left for the deep indexer");
        assert_eq!(crate::db::messages::get_unindexed_messages(&conn, 10, 0).unwrap(), [("INBOX".to_string(), 2)]);
        crate::db::messages::upsert_message(&conn, "INBOX", 3, crate::db::messages::UpsertMessageParams { message_id: None, in_reply_to: None, references_header: None, subject: "", from_address: "", from_name: "", to_json: "[]", cc_json: "[]", date: "", date_epoch: 0, flags_csv: "", size: 0, has_attachments: false, snippet: "", reaction: None }).unwrap();
        assert_eq!(state(3).0, 0, "a new row is not indexed yet");
        let rebuild: i64 = conn.query_row("SELECT COUNT(*) FROM search_rebuild", [], |r| r.get(0)).unwrap();
        assert_eq!(rebuild, 0);
    }

    /// V074: an existing preferences row gets archive by year switched on,
    /// and the unread-per-year index covers only unread messages.
    #[test]
    fn archive_years_migration() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 74) {
            conn.execute_batch(sql).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version};")).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO display_preferences (id, density) VALUES (1, 'compact');
             INSERT INTO folders (name) VALUES ('Archive');
             INSERT INTO messages (uid, folder, date, date_epoch, flags) VALUES
                 (1, 'Archive', '', 1735689600, '\\Seen'),
                 (2, 'Archive', '', 1735689600, '');",
        )
        .unwrap();
        migrate_rest(&conn);
        let prefs = crate::db::display_preferences::get_preferences(&conn).unwrap();
        assert!(prefs.archive_by_year);
        assert_eq!(prefs.density, "compact", "the row is kept");
        let sql: String = conn
            .query_row("SELECT sql FROM sqlite_master WHERE name = 'idx_messages_folder_unread_date'", [], |r| r.get(0))
            .unwrap();
        assert!(sql.contains("NOT LIKE '%\\Seen%'"), "{sql}");
        let years = crate::db::messages::count_by_year(&conn, "Archive", 0).unwrap();
        assert_eq!(years, [crate::db::messages::YearCount { year: 2025, count: 2, unread: 1 }]);
    }

    /// A database created now gives freed pages back incrementally.
    #[test]
    fn new_databases_use_incremental_auto_vacuum() {
        let tmp = tempfile::tempdir().unwrap();
        crate::auth::user_data::provision_user_data(tmp.path().to_str().unwrap(), "abc").unwrap();
        let conn = Connection::open(tmp.path().join("abc").join("db.sqlite")).unwrap();
        let mode: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, 2);
    }

    #[test]
    fn test_open_test_db_has_tables() {
        let conn = open_test_db();

        // Verify the three expected tables exist.
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();

        assert!(tables.contains(&"user_meta".to_string()));
        assert!(tables.contains(&"folders".to_string()));
        assert!(tables.contains(&"messages".to_string()));
        assert!(tables.contains(&"draft_staging".to_string()));
        assert!(tables.contains(&"draft_attachments".to_string()));
    }

    #[tokio::test]
    async fn pooled_connection_creates_file_with_pragmas_set() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_str().unwrap().to_string();

        let manager = DbPoolManager::new(data_dir, 4, Duration::from_secs(600), 500);

        with_user_db(&manager, "abc123", |conn| {
            let fk: i32 = conn
                .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
                .unwrap();
            assert_eq!(fk, 1);
            let journal_mode: String = conn
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))
                .unwrap();
            assert_eq!(journal_mode.to_lowercase(), "wal");
            // Durable commits: 2 = FULL (NORMAL, 1, could lose the last ones).
            let synchronous: i32 = conn.query_row("PRAGMA synchronous", [], |row| row.get(0)).unwrap();
            assert_eq!(synchronous, 2);
            Ok(())
        })
        .await
        .unwrap();

        let db_file = tmp.path().join("abc123").join("db.sqlite");
        assert!(db_file.exists());
    }

    #[tokio::test]
    async fn a_database_whose_migrations_fail_is_not_used() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_str().unwrap().to_string();
        let user = "abc123";
        crate::auth::user_data::provision_user_data(&data_dir, user).unwrap();
        // A migration recorded as applied that is not the one Rave has: refinery refuses to go on.
        let conn = Connection::open(tmp.path().join(user).join("db.sqlite")).unwrap();
        conn.execute("UPDATE refinery_schema_history SET checksum = '1' WHERE version = 1", []).unwrap();
        drop(conn);
        let manager = DbPoolManager::new(data_dir, 4, Duration::from_secs(600), 500);
        let e = with_user_db(&manager, user, |_| Ok(())).await.unwrap_err();
        assert!(e.contains("could not be upgraded"), "{e}");
        assert!(!manager.has_pool(user), "tried again at the next request");
    }

    #[tokio::test]
    async fn lru_eviction_drops_least_recently_used_pool_at_capacity() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_str().unwrap().to_string();

        // Cap at 2 users so a 3rd access forces an eviction.
        let manager = DbPoolManager::new(data_dir, 4, Duration::from_secs(600), 2);

        with_user_db(&manager, "user_a", |_| Ok(())).await.unwrap();
        with_user_db(&manager, "user_b", |_| Ok(())).await.unwrap();
        assert_eq!(manager.pools.lock().unwrap().len(), 2);

        with_user_db(&manager, "user_c", |_| Ok(())).await.unwrap();

        let pools = manager.pools.lock().unwrap();
        assert_eq!(pools.len(), 2);
        // user_a was least recently used and should have been evicted.
        assert!(!pools.contains_key("user_a"));
        assert!(pools.contains_key("user_b"));
        assert!(pools.contains_key("user_c"));
    }

    #[tokio::test]
    async fn idle_eviction_sweep_drops_pools_past_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_str().unwrap().to_string();

        // Zero-second timeout: any pool is immediately eligible for eviction.
        let manager = DbPoolManager::new(data_dir, 4, Duration::from_secs(0), 500);

        with_user_db(&manager, "abc123", |_| Ok(())).await.unwrap();
        assert_eq!(manager.pools.lock().unwrap().len(), 1);

        manager.evict_idle();

        assert_eq!(manager.pools.lock().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn close_all_checkpoints_the_wal_and_drops_the_pools() {
        let tmp = tempfile::tempdir().unwrap();
        let manager = DbPoolManager::new(tmp.path().to_str().unwrap().to_string(), 4, Duration::from_secs(600), 500);
        with_user_db(&manager, "abc123", |conn| {
            conn.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (1);").map_err(|e| e.to_string())
        })
        .await
        .unwrap();
        let wal = tmp.path().join("abc123").join("db.sqlite-wal");
        assert!(wal.metadata().unwrap().len() > 0, "the write is in the WAL");

        assert_eq!(manager.close_all(), 1);
        assert!(manager.pools.lock().unwrap().is_empty());
        assert_eq!(wal.metadata().map(|m| m.len()).unwrap_or(0), 0, "WAL folded into the database");
    }
}

#[cfg(test)]
mod pool_error_tests {
    use super::*;

    #[derive(Debug)]
    struct Locked;

    impl CustomizeConnection<Connection, rusqlite::Error> for Locked {
        fn on_acquire(&self, _: &mut Connection) -> Result<(), rusqlite::Error> {
            Err(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(5), Some("database is locked".into())))
        }
    }

    /// A pool that cannot open a connection says why, not only that it timed out.
    #[test]
    fn a_pool_that_cannot_connect_says_why() {
        let errors = PoolErrors::new("test");
        let e = Pool::builder()
            .max_size(1)
            .connection_timeout(Duration::from_millis(300))
            .connection_customizer(Box::new(Locked))
            .error_handler(Box::new(errors.clone()))
            .build(SqliteConnectionManager::memory())
            .unwrap_err();
        let message = errors.explain(e);
        assert!(message.contains("timed out"), "{message}");
        assert!(message.contains("database is locked"), "{message}");
    }

    #[test]
    fn without_a_connection_error_the_message_is_unchanged() {
        assert_eq!(PoolErrors::new("test").explain("timed out waiting for connection"), "timed out waiting for connection");
    }
}
