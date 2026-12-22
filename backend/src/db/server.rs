//! The server database, `DATA_DIR/server.sqlite`: what Rave keeps about the
//! install as a whole rather than one user (the users it has seen, the
//! administrators' log). Its own migrations, in `migrations_server/`.

use std::path::Path;

use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

mod embedded {
    use refinery::embed_migrations;
    // Read at compile time; build.rs watches migrations_server/, so a new
    // migration rebuilds the crate.
    embed_migrations!("migrations_server");
}

/// A user as Rave sees them (the mail server decides who can sign in).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerUser {
    pub login: String,
    pub user_hash: String,
    pub created_at: Option<i64>,
    pub created_by: Option<String>,
    pub must_change_password: bool,
    pub disabled_at: Option<i64>,
    pub last_login_at: Option<i64>,
    /// Deleted by an administrator at this time; the mail is purged after
    /// the grace period (`users::deletion`).
    pub deletion_pending_at: Option<i64>,
}

/// One entry of the administrators' log.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdminLogEntry {
    pub id: i64,
    pub at: i64,
    pub admin: String,
    pub action: String,
    pub target: Option<String>,
    pub detail: Option<String>,
}

pub struct ServerDb {
    pool: Pool<SqliteConnectionManager>,
}

impl ServerDb {
    /// Open (or create) `data_dir/server.sqlite` and bring its schema up to date.
    pub fn open(data_dir: &str) -> Result<Self, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| format!("Failed to create {data_dir}: {e}"))?;
        let path = Path::new(data_dir).join("server.sqlite");
        // Switch a new file to WAL once, alone: the pool opens its connections
        // in parallel, and each switching a fresh file logged "database is locked".
        rusqlite::Connection::open(&path)
            .and_then(|c| c.execute_batch("PRAGMA journal_mode=WAL;"))
            .map_err(|e| format!("Failed to open the server database: {e}"))?;
        Self::build(SqliteConnectionManager::file(path), 4)
    }

    /// An empty database in memory, for tests. One connection: each in-memory
    /// connection would be a database of its own.
    #[cfg(test)]
    pub fn open_in_memory() -> Self {
        Self::build(SqliteConnectionManager::memory(), 1).expect("in-memory server database")
    }

    fn build(manager: SqliteConnectionManager, max_size: u32) -> Result<Self, String> {
        let errors = super::pool::PoolErrors::new("server");
        let pool = Pool::builder()
            .max_size(max_size)
            .connection_customizer(Box::new(ServerCustomizer))
            .error_handler(Box::new(errors.clone()))
            .build(manager)
            .map_err(|e| format!("Failed to open the server database: {}", errors.explain(e)))?;
        let mut conn = pool.get().map_err(|e| format!("Failed to open the server database: {}", errors.explain(e)))?;
        embedded::migrations::runner()
            .run(&mut *conn)
            .map_err(|e| format!("Server database migrations failed: {e}"))?;
        drop(conn);
        Ok(Self { pool })
    }
}

/// The server schema on a bare connection (tests of the modules that keep
/// rows here).
#[cfg(test)]
pub fn run_migrations_for_tests(conn: &mut Connection) {
    embedded::migrations::runner().run(conn).expect("server migrations");
}

/// The SQL functions the server database's queries use, on a connection:
/// `rave_lower(text)`, Unicode lower case as Rust has it (SQLite's `lower()`
/// only knows ASCII, so `Örjan@` and `örjan@` would be two logins to it but
/// one to the rest of Rave). Every connection to `server.sqlite` needs them,
/// the pool's and those other processes (the user-directory helper) open.
pub fn register_functions(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function(
        "rave_lower",
        1,
        rusqlite::functions::FunctionFlags::SQLITE_UTF8 | rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|s| s.to_lowercase())),
    )
}

/// The user databases' pragmas, and [`register_functions`].
#[derive(Debug)]
struct ServerCustomizer;

impl r2d2::CustomizeConnection<Connection, rusqlite::Error> for ServerCustomizer {
    fn on_acquire(&self, conn: &mut Connection) -> Result<(), rusqlite::Error> {
        r2d2::CustomizeConnection::on_acquire(&super::pool::PragmaCustomizer, conn)?;
        register_functions(conn)
    }
}

/// Runs `f` against a pooled connection to the server database, off the async
/// executor thread (as `with_user_db` does for a user's).
pub async fn with_server_db<F, T>(db: &ServerDb, f: F) -> Result<T, String>
where
    F: FnOnce(&Connection) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    let pool = db.pool.clone();
    tokio::task::spawn_blocking(move || {
        let conn = pool.get().map_err(|e| format!("Failed to get pooled connection: {e}"))?;
        f(&conn)
    })
    .await
    .map_err(|e| format!("Blocking task panicked: {e}"))?
}

/// The server database could not be reached (the pool, or the blocking task).
#[derive(Debug)]
pub struct ServerDbUnavailable(pub String);

/// As [`with_server_db`], for code with a typed error that says when the
/// database itself could not be reached.
pub async fn with_server_db_as<F, T, E>(db: &ServerDb, f: F) -> Result<T, E>
where
    F: FnOnce(&Connection) -> Result<T, E> + Send + 'static,
    T: Send + 'static,
    E: From<ServerDbUnavailable> + Send + 'static,
{
    let pool = db.pool.clone();
    tokio::task::spawn_blocking(move || {
        let conn = pool.get().map_err(|e| E::from(ServerDbUnavailable(format!("Failed to get pooled connection: {e}"))))?;
        f(&conn)
    })
    .await
    .map_err(|e| E::from(ServerDbUnavailable(format!("Blocking task panicked: {e}"))))?
}

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

/// A successful sign-in: add the user on their first, note the time on every one.
/// A directory of that name left by an earlier, removed login was gone when
/// the sign-in looked (`users::login_case`): this one is new, and the login's.
/// One transaction: both or neither.
pub fn record_login(conn: &Connection, login: &str, user_hash: &str, now: i64) -> Result<(), String> {
    let tx = crate::db::write_tx(conn).map_err(sql)?;
    claim_dir(&tx, user_hash)?;
    tx.execute(
        "INSERT INTO users (login, user_hash, created_at, last_login_at) VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT (login) DO UPDATE SET user_hash = excluded.user_hash, last_login_at = excluded.last_login_at",
        params![login, user_hash, now],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)
}

/// A sign-in is about to make the directory `user_hash` for a new login: one
/// of that name left by an earlier, removed login was gone when it looked
/// (`users::login_case::resolve`), so the new one is not left behind. Done
/// before the directory is made, so a sign-in whose record then fails does
/// not leave a new user's directory marked as left behind.
pub fn claim_dir(conn: &Connection, user_hash: &str) -> Result<(), String> {
    conn.execute("DELETE FROM orphaned_dirs WHERE user_hash = ?1", [user_hash]).map(|_| ()).map_err(sql)
}

const USER_COLUMNS: &str =
    "login, user_hash, created_at, created_by, must_change_password, disabled_at, last_login_at, deletion_pending_at";

fn user_row(r: &rusqlite::Row) -> rusqlite::Result<ServerUser> {
    Ok(ServerUser {
        login: r.get(0)?,
        user_hash: r.get(1)?,
        created_at: r.get(2)?,
        created_by: r.get(3)?,
        must_change_password: r.get::<_, i64>(4)? != 0,
        disabled_at: r.get(5)?,
        last_login_at: r.get(6)?,
        deletion_pending_at: r.get(7)?,
    })
}

#[cfg_attr(not(test), allow(dead_code))] // tests read single users
pub fn get_user(conn: &Connection, login: &str) -> Result<Option<ServerUser>, String> {
    conn.query_row(&format!("SELECT {USER_COLUMNS} FROM users WHERE login = ?1"), [login], user_row)
        .optional()
        .map_err(sql)
}

/// As [`get_user`], ignoring case and returning the spelling recorded in the
/// server database first (the same person may have rows from before
/// LOGIN_CASE=lower). Used by SSO sign-in and mailbox-token checks.
pub fn get_user_ci(conn: &Connection, login: &str) -> Result<Option<ServerUser>, String> {
    conn.query_row(
        &format!(
            "SELECT {USER_COLUMNS} FROM users WHERE rave_lower(login) = rave_lower(?1)
             ORDER BY CASE WHEN login = ?1 THEN 0 ELSE 1 END LIMIT 1"
        ),
        [login],
        user_row,
    )
    .optional()
    .map_err(sql)
}

/// Whether any spelling of the login has signed in to Rave.
pub fn login_signed_in(conn: &Connection, login: &str) -> Result<bool, String> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM users WHERE rave_lower(login) = rave_lower(?1) AND last_login_at IS NOT NULL)",
        [login],
        |r| r.get(0),
    )
    .map_err(sql)
}

/// The logins Rave has seen with this data directory (normally one).
pub fn logins_for_hash(conn: &Connection, user_hash: &str) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT login FROM users WHERE user_hash = ?1").map_err(sql)?;
    let rows = stmt.query_map([user_hash], |r| r.get(0)).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

pub fn list_users(conn: &Connection) -> Result<Vec<ServerUser>, String> {
    let mut stmt = conn.prepare(&format!("SELECT {USER_COLUMNS} FROM users ORDER BY login")).map_err(sql)?;
    let rows = stmt.query_map([], user_row).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// A row for `login`, if there is none yet (an administrator acts on a user
/// who never signed in to Rave).
fn ensure_row(conn: &Connection, login: &str, user_hash: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO users (login, user_hash) VALUES (?1, ?2) ON CONFLICT (login) DO NOTHING",
        params![login, user_hash],
    )
    .map(|_| ())
    .map_err(sql)
}

/// An administrator added the user: who and when, and they must choose a
/// password of their own. A row left from an earlier user of the login is
/// taken over (not disabled any more).
pub fn add_user(conn: &Connection, login: &str, user_hash: &str, created_by: &str, now: i64) -> Result<(), String> {
    ensure_row(conn, login, user_hash)?;
    conn.execute(
        "UPDATE users SET user_hash = ?2, created_at = ?3, created_by = ?4, must_change_password = 1,
                          disabled_at = NULL WHERE login = ?1",
        params![login, user_hash, now, created_by],
    )
    .map(|_| ())
    .map_err(sql)
}

/// An administrator's Files quota for the user (MB); `None` goes back to
/// `FILES_QUOTA_MB`.
pub fn set_files_quota(conn: &Connection, login: &str, user_hash: &str, quota_mb: Option<u64>) -> Result<(), String> {
    ensure_row(conn, login, user_hash)?;
    let mb = quota_mb.map(|q| q.min(i64::MAX as u64) as i64);
    conn.execute("UPDATE users SET files_quota_mb = ?2 WHERE rave_lower(login) = rave_lower(?1)", params![login, mb])
        .map(|_| ())
        .map_err(sql)
}

/// The administrator's Files quota for a data directory (MB), if set (the
/// largest, should two logins share it).
pub fn files_quota_for_hash(conn: &Connection, user_hash: &str) -> Result<Option<u64>, String> {
    conn.query_row("SELECT MAX(files_quota_mb) FROM users WHERE user_hash = ?1", [user_hash], |r| r.get::<_, Option<i64>>(0))
        .map(|v| v.map(|v| v.max(0) as u64))
        .map_err(sql)
}

/// Every Files quota an administrator set, by lower-case login.
pub fn files_quotas(conn: &Connection) -> Result<std::collections::HashMap<String, u64>, String> {
    let mut stmt = conn.prepare("SELECT login, files_quota_mb FROM users WHERE files_quota_mb IS NOT NULL").map_err(sql)?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?.to_lowercase(), r.get::<_, i64>(1)?.max(0) as u64))).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// Set or clear "must change password" for the user.
pub fn set_must_change(conn: &Connection, login: &str, user_hash: &str, on: bool) -> Result<(), String> {
    ensure_row(conn, login, user_hash)?;
    conn.execute("UPDATE users SET must_change_password = ?2 WHERE login = ?1", params![login, on as i64])
        .map(|_| ())
        .map_err(sql)
}

/// The user chose a new password: clear the flag on every row of the login,
/// whatever case it was signed in with.
pub fn clear_must_change(conn: &Connection, login: &str) -> Result<usize, String> {
    conn.execute("UPDATE users SET must_change_password = 0 WHERE rave_lower(login) = rave_lower(?1)", [login]).map_err(sql)
}

/// Mark the user disabled (`Some(time)`) or enabled (`None`).
pub fn set_disabled(conn: &Connection, login: &str, user_hash: &str, at: Option<i64>) -> Result<(), String> {
    ensure_row(conn, login, user_hash)?;
    conn.execute("UPDATE users SET disabled_at = ?2 WHERE rave_lower(login) = rave_lower(?1)", params![login, at])
        .map(|_| ())
        .map_err(sql)
}

/// The data directories of the login, in whatever case it was signed in with.
pub fn hashes_for_login(conn: &Connection, login: &str) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT DISTINCT user_hash FROM users WHERE rave_lower(login) = rave_lower(?1)").map_err(sql)?;
    let rows = stmt.query_map([login], |r| r.get(0)).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// The data directory `from` was moved to `to` (LOGIN_CASE=lower, see
/// `users::login_case`): its rows follow it. Returns how many.
pub fn move_user_hash(conn: &Connection, from: &str, to: &str) -> Result<usize, String> {
    let tx = crate::db::write_tx(conn).map_err(sql)?;
    // Files' links and shares follow their owner and recipient.
    crate::files::sharing::move_user(&tx, from, to)?;
    // So do calendar shares (owner and member).
    crate::calendar::sharing::move_user(&tx, from, to)?;
    let n = tx.execute("UPDATE users SET user_hash = ?2 WHERE user_hash = ?1", params![from, to]).map_err(sql)?;
    tx.execute("UPDATE oidc_links SET user_hash = ?2 WHERE user_hash = ?1", params![from, to]).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(n)
}

/// Drop the login's rows and app tokens (the user was deleted on the command
/// line). The log keeps its entries. Returns how many user rows went.
pub fn forget_user(conn: &Connection, login: &str) -> Result<usize, String> {
    // The browser language noted for the OCR's languages (`ocr::langs`).
    conn.execute(
        "DELETE FROM server_meta WHERE key IN (SELECT 'ui_language:' || user_hash FROM users WHERE rave_lower(login) = rave_lower(?1))",
        [login],
    )
    .map_err(sql)?;
    conn.execute("DELETE FROM app_tokens WHERE rave_lower(login) = rave_lower(?1)", [login]).map_err(sql)?;

    /* 
    Files' links and shares of its data directories: the same login made
    again gets the same directory name and must not find them.
    */
    for hash in hashes_for_login(conn, login)? {
        crate::files::sharing::forget_user(conn, &hash)?;
    }
    conn.execute(
        "DELETE FROM oidc_links WHERE rave_lower(login) = rave_lower(?1) OR user_hash IN (SELECT user_hash FROM users WHERE rave_lower(login) = rave_lower(?1))",
        [login],
    )
    .map_err(sql)?;
    conn.execute("DELETE FROM users WHERE rave_lower(login) = rave_lower(?1)", [login]).map_err(sql)
}

/// The user was deleted by an administrator: sign-in off and the mail kept
/// until the purge (`at` starts the grace period).
pub fn mark_deletion(conn: &Connection, login: &str, user_hash: &str, at: i64) -> Result<(), String> {
    ensure_row(conn, login, user_hash)?;
    conn.execute(
        "UPDATE users SET deletion_pending_at = ?2, disabled_at = ?2 WHERE rave_lower(login) = rave_lower(?1)",
        params![login, at],
    )
    .map(|_| ())
    .map_err(sql)
}

/// Restored within the grace period: neither pending nor disabled. Returns
/// how many rows were pending (0: there was nothing to restore).
pub fn clear_deletion(conn: &Connection, login: &str) -> Result<usize, String> {
    conn.execute(
        "UPDATE users SET deletion_pending_at = NULL, disabled_at = NULL
         WHERE rave_lower(login) = rave_lower(?1) AND deletion_pending_at IS NOT NULL",
        [login],
    )
    .map_err(sql)
}

/// When the login (any spelling) was deleted, if it waits for the purge.
pub fn deletion_pending(conn: &Connection, login: &str) -> Result<Option<i64>, String> {
    conn.query_row("SELECT max(deletion_pending_at) FROM users WHERE rave_lower(login) = rave_lower(?1)", [login], |r| r.get(0))
        .map_err(sql)
}

/// Users waiting to be purged, oldest first; with `before`, only those
/// deleted before it (their grace period is over).
pub fn pending_deletions(conn: &Connection, before: Option<i64>) -> Result<Vec<ServerUser>, String> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {USER_COLUMNS} FROM users WHERE deletion_pending_at IS NOT NULL
             AND (?1 IS NULL OR deletion_pending_at <= ?1) ORDER BY deletion_pending_at, login"
        ))
        .map_err(sql)?;
    let rows = stmt.query_map([before], user_row).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// An administrator exported the user's mailbox: show them a notice.
pub fn set_export_notice(conn: &Connection, login: &str, user_hash: &str, at: i64) -> Result<(), String> {
    ensure_row(conn, login, user_hash)?;
    conn.execute("UPDATE users SET export_notice_at = ?2 WHERE rave_lower(login) = rave_lower(?1)", params![login, at])
        .map(|_| ())
        .map_err(sql)
}

/// When the user's mailbox was last exported, while they have not dismissed it.
pub fn export_notice(conn: &Connection, login: &str) -> Result<Option<i64>, String> {
    conn.query_row("SELECT max(export_notice_at) FROM users WHERE rave_lower(login) = rave_lower(?1)", [login], |r| r.get(0))
        .map_err(sql)
}

pub fn dismiss_export_notice(conn: &Connection, login: &str) -> Result<(), String> {
    conn.execute("UPDATE users SET export_notice_at = NULL WHERE rave_lower(login) = rave_lower(?1)", [login])
        .map(|_| ())
        .map_err(sql)
}

/// Append to the administrators' log. Returns the entry's id.
pub fn log_admin_action(
    conn: &Connection,
    at: i64,
    admin: &str,
    action: &str,
    target: Option<&str>,
    detail: Option<&str>,
) -> Result<i64, String> {
    conn.execute(
        "INSERT INTO admin_log (at, admin, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![at, admin, action, target, detail],
    )
    .map_err(sql)?;
    Ok(conn.last_insert_rowid())
}

/// A data directory that was found on disk without a row (made before the
/// server database recorded sign-ins) and whose login was proven by its hash
/// (`users::login_case::backfill_logins`). Nothing happens when the login has
/// a row already.
pub fn record_known_login(conn: &Connection, login: &str, user_hash: &str) -> Result<bool, String> {
    conn.execute(
        "INSERT INTO users (login, user_hash) VALUES (?1, ?2) ON CONFLICT (login) DO NOTHING",
        params![login, user_hash],
    )
    .map(|n| n > 0)
    .map_err(sql)
}

/// Every data directory hash the server database knows (users,
/// custom-server directories and those left by a removed login).
pub fn known_hashes(conn: &Connection) -> Result<std::collections::HashSet<String>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT user_hash FROM users UNION SELECT user_hash FROM custom_host_dirs
             UNION SELECT user_hash FROM orphaned_dirs",
        )
        .map_err(sql)?;
    let rows = stmt.query_map([], |r| r.get(0)).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// The mail server a data directory is bound to (ALLOW_CUSTOM_MAIL_SERVERS),
/// lower case; `None` for a directory of the configured server.
pub fn custom_host_of(conn: &Connection, user_hash: &str) -> Result<Option<String>, String> {
    conn.query_row("SELECT imap_host FROM custom_host_dirs WHERE user_hash = ?1", [user_hash], |r| r.get(0))
        .optional()
        .map_err(sql)
}

/// The data directories bound to the login (any spelling) on that mail
/// server: host, port and TLS. Rows from before the port and TLS were
/// recorded (V012) bind to no server.
pub fn custom_host_dirs_for(conn: &Connection, login: &str, imap_host: &str, port: u16, tls: bool) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT user_hash FROM custom_host_dirs
             WHERE rave_lower(login) = rave_lower(?1) AND imap_host = ?2 AND imap_port = ?3 AND imap_tls = ?4",
        )
        .map_err(sql)?;
    let rows = stmt
        .query_map(params![login.trim(), imap_host.trim().to_lowercase(), port, tls], |r| r.get(0))
        .map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// Bind the data directory to the login on that mail server (see
/// `custom_host_of`), at a sign-in there or by `server-db bind-host`.
pub fn bind_custom_host(
    conn: &Connection,
    user_hash: &str,
    login: &str,
    imap_host: &str,
    port: u16,
    tls: bool,
    now: i64,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO custom_host_dirs (user_hash, login, imap_host, imap_port, imap_tls, bound_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (user_hash) DO UPDATE SET login = excluded.login, imap_host = excluded.imap_host,
             imap_port = excluded.imap_port, imap_tls = excluded.imap_tls",
        params![user_hash, login.trim().to_lowercase(), imap_host.trim().to_lowercase(), port, tls, now],
    )
    .map(|_| ())
    .map_err(sql)
}

/// Every data directory ever used with a mail server other than IMAP_HOST
/// (bound, now or before V012).
pub fn custom_host_hashes(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT user_hash FROM custom_host_dirs ORDER BY user_hash").map_err(sql)?;
    let rows = stmt.query_map([], |r| r.get(0)).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// The directory was left behind when `login` was removed (see V012).
pub fn orphan_dir(conn: &Connection, user_hash: &str, login: &str, now: i64) -> Result<(), String> {
    conn.execute(
        "INSERT INTO orphaned_dirs (user_hash, login, orphaned_at) VALUES (?1, ?2, ?3) ON CONFLICT (user_hash) DO NOTHING",
        params![user_hash, login, now],
    )
    .map(|_| ())
    .map_err(sql)
}

/// The directories left behind by a removed login of any spelling of `login`.
pub fn orphaned_for_login(conn: &Connection, login: &str) -> Result<Vec<String>, String> {
    let mut stmt =
        conn.prepare("SELECT user_hash FROM orphaned_dirs WHERE rave_lower(login) = rave_lower(?1)").map_err(sql)?;
    let rows = stmt.query_map([login.trim()], |r| r.get(0)).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// Whether the directory was left behind by a removed login.
pub fn is_orphaned(conn: &Connection, user_hash: &str) -> Result<bool, String> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM orphaned_dirs WHERE user_hash = ?1)", [user_hash], |r| r.get(0))
        .map_err(sql)
}

/// A one-time step at start (`key`) has run: when, or `None`.
pub fn meta(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row("SELECT value FROM server_meta WHERE key = ?1", [key], |r| r.get(0)).optional().map_err(sql)
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO server_meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map(|_| ())
    .map_err(sql)
}

/// The latest `limit` entries, newest first.
pub fn list_admin_log(conn: &Connection, limit: u32) -> Result<Vec<AdminLogEntry>, String> {
    let mut stmt = conn
        .prepare("SELECT id, at, admin, action, target, detail FROM admin_log ORDER BY id DESC LIMIT ?1")
        .map_err(sql)?;
    let rows = stmt
        .query_map([limit], |r| {
            Ok(AdminLogEntry {
                id: r.get(0)?,
                at: r.get(1)?,
                admin: r.get(2)?,
                action: r.get(3)?,
                target: r.get(4)?,
                detail: r.get(5)?,
            })
        })
        .map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}


/// An OIDC provider configured by an administrator for SSO.
#[derive(Debug, Clone)]
pub struct OidcProviderRecord {
    pub id: String,
    pub display_name: String,
    pub issuer: String,
    pub client_id: String,
    pub client_secret_sealed: Option<Vec<u8>>,
    pub redirect_uri: String,
    pub scopes: String,
    pub enabled: bool,
    pub trusted_admin_two_step: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

fn row_oidc_provider(r: &rusqlite::Row<'_>) -> rusqlite::Result<OidcProviderRecord> {
    Ok(OidcProviderRecord {
        id: r.get(0)?,
        display_name: r.get(1)?,
        issuer: r.get(2)?,
        client_id: r.get(3)?,
        client_secret_sealed: r.get(4)?,
        redirect_uri: r.get(5)?,
        scopes: r.get(6)?,
        enabled: r.get::<_, i64>(7)? != 0,
        trusted_admin_two_step: r.get::<_, i64>(8)? != 0,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

pub fn list_oidc_providers(c: &Connection) -> Result<Vec<OidcProviderRecord>, String> {
    let mut stmt = c
        .prepare(
            "SELECT id, display_name, issuer, client_id, client_secret_sealed, redirect_uri, scopes, enabled, trusted_admin_two_step, created_at, updated_at
             FROM oidc_providers ORDER BY display_name COLLATE NOCASE, id",
        )
        .map_err(|e| format!("DB error: {e}"))?;
    let rows = stmt
        .query_map([], row_oidc_provider)
        .map_err(|e| format!("DB error: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("DB error: {e}"))
}

pub fn get_oidc_provider(c: &Connection, id: &str) -> Result<Option<OidcProviderRecord>, String> {
    c.query_row(
        "SELECT id, display_name, issuer, client_id, client_secret_sealed, redirect_uri, scopes, enabled, trusted_admin_two_step, created_at, updated_at
         FROM oidc_providers WHERE id = ?1",
        [id],
        row_oidc_provider,
    )
    .optional()
    .map_err(|e| format!("DB error: {e}"))
}

/// Insert a new provider. Returns `false` when a provider with this ID exists
/// already (and leaves it untouched).
pub fn create_oidc_provider(c: &Connection, p: &OidcProviderRecord) -> Result<bool, String> {
    let n = c
        .execute(
            "INSERT INTO oidc_providers (id, display_name, issuer, client_id, client_secret_sealed, redirect_uri, scopes, enabled, trusted_admin_two_step, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(id) DO NOTHING",
            params![
                p.id, p.display_name, p.issuer, p.client_id, p.client_secret_sealed, p.redirect_uri,
                p.scopes, p.enabled as i64, p.trusted_admin_two_step as i64, p.created_at, p.updated_at
            ],
        )
        .map_err(|e| format!("DB error: {e}"))?;
    Ok(n > 0)
}

pub fn save_oidc_provider(c: &Connection, p: &OidcProviderRecord) -> Result<(), String> {
    let tx = c.unchecked_transaction().map_err(|e| format!("DB error: {e}"))?;
    // A link's issuer is part of the linked identity: changing the issuer
    // invalidates the provider's existing links.
    let old_issuer: Option<String> = tx
        .query_row("SELECT issuer FROM oidc_providers WHERE id = ?1", [&p.id], |r| r.get(0))
        .optional()
        .map_err(|e| format!("DB error: {e}"))?;
    if old_issuer
        .as_deref()
        .is_some_and(|old| old.trim_end_matches('/') != p.issuer.trim_end_matches('/'))
    {
        tx.execute("DELETE FROM oidc_links WHERE provider_id = ?1", [&p.id])
            .map_err(|e| format!("DB error: {e}"))?;
    }
    tx.execute(
        "INSERT INTO oidc_providers (id, display_name, issuer, client_id, client_secret_sealed, redirect_uri, scopes, enabled, trusted_admin_two_step, created_at, updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(id) DO UPDATE SET display_name=excluded.display_name, issuer=excluded.issuer,
           client_id=excluded.client_id, client_secret_sealed=excluded.client_secret_sealed,
           redirect_uri=excluded.redirect_uri, scopes=excluded.scopes, enabled=excluded.enabled,
           trusted_admin_two_step=excluded.trusted_admin_two_step, updated_at=excluded.updated_at",
        params![
            p.id, p.display_name, p.issuer, p.client_id, p.client_secret_sealed, p.redirect_uri,
            p.scopes, p.enabled as i64, p.trusted_admin_two_step as i64, p.created_at, p.updated_at
        ],
    )
    .map_err(|e| format!("DB error: {e}"))?;
    tx.commit().map_err(|e| format!("DB error: {e}"))
}

pub fn delete_oidc_provider(c: &Connection, id: &str) -> Result<bool, String> {
    let tx = c.unchecked_transaction().map_err(|e| format!("DB error: {e}"))?;
    tx.execute("DELETE FROM oidc_links WHERE provider_id = ?1", [id]).map_err(|e| format!("DB error: {e}"))?;
    let n = tx.execute("DELETE FROM oidc_providers WHERE id = ?1", [id]).map_err(|e| format!("DB error: {e}"))?;
    tx.commit().map_err(|e| format!("DB error: {e}"))?;
    Ok(n > 0)
}

/// An OIDC subject linked to a Rave account. Keyed on the configured provider,
/// issuer and subject, so one account has at most one link per provider (even
/// when a multi-tenant provider's token issuer varies). `refresh_sealed` is
/// the provider refresh token sealed for mailbox sign-in; a link made before
/// that column existed has `None` until it is linked again. `last_login_at`
/// records when the link last completed an OIDC sign-in (linking alone does
/// not set it).
#[derive(Debug, Clone)]
pub struct OidcLink {
    pub provider_id: String,
    pub issuer: String,
    pub subject: String,
    pub user_hash: String,
    pub login: String,
    pub email: Option<String>,
    pub refresh_sealed: Option<Vec<u8>>,
    pub last_login_at: Option<i64>,
}

const OIDC_LINK_COLUMNS: &str =
    "provider_id, issuer, subject, user_hash, login, email, refresh_sealed, last_login_at";

fn save_oidc_link_tx(tx: &rusqlite::Transaction<'_>, link: &OidcLink, now: i64) -> Result<(), String> {
    // Replacing the same provider identity for the same account (for example
    // when re-linking) keeps its proof of a successful SSO sign-in. A different
    // subject or issuer is another identity and starts unqualified.
    let previous: Option<(Option<i64>, String, String)> = tx
        .query_row(
            "SELECT last_login_at, issuer, subject FROM oidc_links WHERE user_hash = ?1 AND provider_id = ?2",
            params![link.user_hash, link.provider_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("DB error: {e}"))?;
    let previous_last_login = previous.and_then(|(last_login, issuer, subject)| {
        (issuer == link.issuer && subject == link.subject).then_some(last_login).flatten()
    });
    // One link per Rave account and provider: replace an older link (even
    // when the token's issuer differs, as with Entra's common endpoint).
    tx.execute(
        "DELETE FROM oidc_links WHERE user_hash = ?1 AND provider_id = ?2",
        params![link.user_hash, link.provider_id],
    )
    .map_err(|e| format!("DB error: {e}"))?;
    // One Rave account per provider identity: refuse if another account has
    // this issuer and subject.
    let owner: Option<String> = tx
        .query_row(
            "SELECT user_hash FROM oidc_links WHERE provider_id = ?1 AND issuer = ?2 AND subject = ?3",
            params![link.provider_id, link.issuer, link.subject],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("DB error: {e}"))?;
    if owner.as_deref().is_some_and(|h| h != link.user_hash) {
        return Err("that account is linked to another Rave account".into());
    }
    tx.execute(
        "INSERT INTO oidc_links (provider_id, issuer, subject, user_hash, login, email, refresh_sealed, created_at, last_login_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
         ON CONFLICT(provider_id, issuer, subject) DO UPDATE SET user_hash=excluded.user_hash,
           login=excluded.login, email=excluded.email, refresh_sealed=excluded.refresh_sealed,
           created_at=excluded.created_at, last_login_at=excluded.last_login_at",
        params![
            link.provider_id, link.issuer, link.subject, link.user_hash, link.login, link.email,
            link.refresh_sealed, now, link.last_login_at.or(previous_last_login)
        ],
    )
    .map_err(|e| format!("DB error: {e}"))?;
    Ok(())
}

/// Save a link made from an authenticated session.
pub fn save_oidc_link(c: &Connection, link: &OidcLink, now: i64) -> Result<(), String> {
    let tx = c.unchecked_transaction().map_err(|e| format!("DB error: {e}"))?;
    save_oidc_link_tx(&tx, link, now)?;
    tx.commit().map_err(|e| format!("DB error: {e}"))
}

fn row_oidc_link(r: &rusqlite::Row<'_>) -> rusqlite::Result<OidcLink> {
    Ok(OidcLink {
        provider_id: r.get(0)?,
        issuer: r.get(1)?,
        subject: r.get(2)?,
        user_hash: r.get(3)?,
        login: r.get(4)?,
        email: r.get(5)?,
        refresh_sealed: r.get(6)?,
        last_login_at: r.get(7)?,
    })
}

/// The link of one provider identity. The same issuer and subject can be
/// linked through two providers (two clients of one identity provider), so
/// the provider is part of the key.
pub fn find_oidc_link_by_subject(c: &Connection, provider_id: &str, issuer: &str, subject: &str) -> Result<Option<OidcLink>, String> {
    c.query_row(
        &format!("SELECT {OIDC_LINK_COLUMNS} FROM oidc_links WHERE provider_id = ?1 AND issuer = ?2 AND subject = ?3"),
        params![provider_id, issuer, subject],
        row_oidc_link,
    )
    .optional()
    .map_err(|e| format!("DB error: {e}"))
}

pub fn find_oidc_link_by_user(c: &Connection, user_hash: &str, provider_id: &str) -> Result<Option<OidcLink>, String> {
    c.query_row(
        &format!("SELECT {OIDC_LINK_COLUMNS} FROM oidc_links WHERE user_hash = ?1 AND provider_id = ?2"),
        params![user_hash, provider_id],
        row_oidc_link,
    )
    .optional()
    .map_err(|e| format!("DB error: {e}"))
}

/// A sign-in returned a refresh token: keep the new one on the link.
/// Callers serialise writers through the per-link lock; returns false when
/// the link was removed meanwhile.
pub fn update_oidc_link_refresh(c: &Connection, provider_id: &str, issuer: &str, subject: &str, sealed: &[u8]) -> Result<bool, String> {
    let n = c
        .execute(
            "UPDATE oidc_links SET refresh_sealed = ?1 WHERE provider_id = ?2 AND issuer = ?3 AND subject = ?4",
            params![sealed, provider_id, issuer, subject],
        )
        .map_err(|e| format!("DB error: {e}"))?;
    Ok(n > 0)
}

/// A successful OIDC sign-in: store the provider's new refresh token (when
/// one was returned) and prove that this link can sign in.
pub fn record_oidc_link_login(
    c: &Connection,
    provider_id: &str,
    issuer: &str,
    subject: &str,
    sealed: Option<&[u8]>,
    now: i64,
) -> Result<bool, String> {
    let n = match sealed {
        Some(sealed) => c.execute(
            "UPDATE oidc_links SET refresh_sealed = ?1, last_login_at = ?2 WHERE provider_id = ?3 AND issuer = ?4 AND subject = ?5",
            params![sealed, now, provider_id, issuer, subject],
        ),
        None => c.execute(
            "UPDATE oidc_links SET last_login_at = ?1 WHERE provider_id = ?2 AND issuer = ?3 AND subject = ?4",
            params![now, provider_id, issuer, subject],
        ),
    }
    .map_err(|e| format!("DB error: {e}"))?;
    Ok(n > 0)
}

/// A refresh rotated the token: replace only if the stored token is still
/// the one that was refreshed. Never overwrites a newer token written by a
/// concurrent sign-in or another process.
pub fn update_oidc_link_refresh_if_current(
    c: &Connection,
    provider_id: &str,
    issuer: &str,
    subject: &str,
    expected: &[u8],
    sealed: &[u8],
) -> Result<bool, String> {
    let n = c
        .execute(
            "UPDATE oidc_links SET refresh_sealed = ?1 WHERE provider_id = ?2 AND issuer = ?3 AND subject = ?4 AND refresh_sealed = ?5",
            params![sealed, provider_id, issuer, subject, expected],
        )
        .map_err(|e| format!("DB error: {e}"))?;
    Ok(n > 0)
}

/// Every account link (for the SSO-only policy's unlinked-user list and
/// last-administrator guard).
pub fn list_oidc_links(c: &Connection) -> Result<Vec<OidcLink>, String> {
    let mut stmt = c
        .prepare(&format!("SELECT {OIDC_LINK_COLUMNS} FROM oidc_links ORDER BY login COLLATE NOCASE, provider_id"))
        .map_err(|e| format!("DB error: {e}"))?;
    let rows = stmt.query_map([], row_oidc_link).map_err(|e| format!("DB error: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("DB error: {e}"))
}

/// Every link made through a provider (used to revoke their tokens before
/// deleting the provider or changing its issuer).
pub fn list_oidc_links_by_provider(c: &Connection, provider_id: &str) -> Result<Vec<OidcLink>, String> {
    let mut stmt = c
        .prepare(&format!("SELECT {OIDC_LINK_COLUMNS} FROM oidc_links WHERE provider_id = ?1"))
        .map_err(|e| format!("DB error: {e}"))?;
    let rows = stmt
        .query_map([provider_id], row_oidc_link)
        .map_err(|e| format!("DB error: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("DB error: {e}"))
}

/// Every link of a login: made with it (in any case) or naming one of the
/// data directories recorded for it.
pub fn list_oidc_links_by_login(c: &Connection, login: &str) -> Result<Vec<OidcLink>, String> {
    let mut stmt = c
        .prepare(&format!(
            "SELECT {OIDC_LINK_COLUMNS} FROM oidc_links WHERE rave_lower(login) = rave_lower(?1)
               OR user_hash IN (SELECT user_hash FROM users WHERE rave_lower(login) = rave_lower(?1))
             ORDER BY provider_id"
        ))
        .map_err(|e| format!("DB error: {e}"))?;
    let rows = stmt.query_map([login], row_oidc_link).map_err(|e| format!("DB error: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("DB error: {e}"))
}

/// How many links each login has (lower case), for the administrators' list.
pub fn count_oidc_links_by_login(c: &Connection) -> Result<std::collections::HashMap<String, usize>, String> {
    let mut stmt = c
        .prepare("SELECT rave_lower(login), COUNT(*) FROM oidc_links GROUP BY rave_lower(login)")
        .map_err(|e| format!("DB error: {e}"))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(|e| format!("DB error: {e}"))?;
    rows.map(|r| r.map(|(login, n)| (login, usize::try_from(n).unwrap_or(0))))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("DB error: {e}"))
}

pub fn delete_oidc_link(c: &Connection, user_hash: &str, provider_id: &str) -> Result<bool, String> {
    let n = c
        .execute("DELETE FROM oidc_links WHERE user_hash = ?1 AND provider_id = ?2", params![user_hash, provider_id])
        .map_err(|e| format!("DB error: {e}"))?;
    Ok(n > 0)
}

// ---- SSO-only authentication policy ---------------------------------------

/// The stored "Only allow SSO for authentication" setting (ignores the
/// DISABLE_SSO_ONLY startup override; callers decide with `active`).
pub fn sso_only(c: &Connection) -> Result<bool, String> {
    c.query_row("SELECT sso_only FROM auth_settings WHERE id = 1", [], |r| r.get::<_, i64>(0))
        .optional()
        .map(|v| v.unwrap_or(0) != 0)
        .map_err(|e| format!("DB error: {e}"))
}

/// When SSO-only last took effect on enabling (Unix milliseconds): persisted
/// local sessions created at or before this time stay revoked even if the
/// policy is later turned off.
pub const LOCAL_SESSIONS_REVOKED_META: &str = "sso_only_local_sessions_revoked_at";

/// Store the SSO-only setting. `revoke_local_sessions` (enabling while the
/// policy takes effect, not under DISABLE_SSO_ONLY) also moves the local
/// session revocation cutoff to now, as the sessions in memory are signed out.
pub fn set_sso_only(c: &Connection, enabled: bool, revoke_local_sessions: bool, by: &str, now: i64) -> Result<(), String> {
    let tx = c.unchecked_transaction().map_err(|e| format!("DB error: {e}"))?;
    tx.execute(
        "INSERT INTO auth_settings (id, sso_only, updated_at, updated_by) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET sso_only = excluded.sso_only, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        params![enabled as i64, now, by],
    )
    .map_err(|e| format!("DB error: {e}"))?;
    if enabled && revoke_local_sessions {
        tx.execute(
            "INSERT INTO server_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = CASE
               WHEN CAST(server_meta.value AS INTEGER) < CAST(excluded.value AS INTEGER) THEN excluded.value
               ELSE server_meta.value END",
            params![LOCAL_SESSIONS_REVOKED_META, chrono::Utc::now().timestamp_millis().to_string()],
        )
        .map_err(|e| format!("DB error: {e}"))?;
    }
    tx.commit().map_err(|e| format!("DB error: {e}"))
}

pub fn local_sessions_revoked_at(c: &Connection) -> Result<Option<i64>, String> {
    Ok(meta(c, LOCAL_SESSIONS_REVOKED_META)?.and_then(|v| v.parse::<i64>().ok()))
}

// ---- SSO invitations -------------------------------------------------------

/// One invitation to link an SSO account (only the token hash is stored).
#[derive(Debug, Clone, PartialEq)]
pub struct SsoInvitation {
    pub id: String,
    pub token_sha256: String,
    pub login: String,
    pub provider_id: String,
    pub created_by: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_sent_at: Option<i64>,
    pub accepted_at: Option<i64>,
    pub accepted_provider_id: Option<String>,
    pub accepted_subject: Option<String>,
    pub revoked_at: Option<i64>,
    /// Inviting added this login to the directory (it had no account before).
    pub created_user: bool,
}

const INVITATION_COLUMNS: &str =
    "id, token_sha256, login, provider_id, created_by, created_at, expires_at, last_sent_at, accepted_at, accepted_provider_id, accepted_subject, revoked_at, created_user";

fn row_invitation(r: &rusqlite::Row<'_>) -> rusqlite::Result<SsoInvitation> {
    Ok(SsoInvitation {
        id: r.get(0)?,
        token_sha256: r.get(1)?,
        login: r.get(2)?,
        provider_id: r.get(3)?,
        created_by: r.get(4)?,
        created_at: r.get(5)?,
        expires_at: r.get(6)?,
        last_sent_at: r.get(7)?,
        accepted_at: r.get(8)?,
        accepted_provider_id: r.get(9)?,
        accepted_subject: r.get(10)?,
        revoked_at: r.get(11)?,
        created_user: r.get::<_, i64>(12)? != 0,
    })
}

/// The fields of a new invitation (see [`create_sso_invitation`]).
pub struct NewSsoInvitation {
    pub id: String,
    pub token_sha256: String,
    pub login: String,
    pub provider_id: String,
    pub created_by: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub created_user: bool,
}

/// Create an invitation, revoking any still-pending one for the same login.
pub fn create_sso_invitation(c: &Connection, new: NewSsoInvitation) -> Result<(), String> {
    let _ = c.busy_timeout(std::time::Duration::from_secs(2));
    let tx = crate::db::write_tx(c).map_err(|e| format!("DB error: {e}"))?;
    tx.execute(
        "UPDATE sso_invitations SET revoked_at = ?1
         WHERE rave_lower(login) = rave_lower(?2) AND accepted_at IS NULL AND revoked_at IS NULL",
        params![new.created_at, new.login],
    )
    .map_err(|e| format!("DB error: {e}"))?;
    tx.execute(
        "INSERT INTO sso_invitations (id, token_sha256, login, provider_id, created_by, created_at, expires_at, last_sent_at, created_user)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6, ?8)",
        params![
            new.id,
            new.token_sha256,
            new.login,
            new.provider_id,
            new.created_by,
            new.created_at,
            new.expires_at,
            new.created_user as i64
        ],
    )
    .map_err(|e| format!("DB error: {e}"))?;
    tx.commit().map_err(|e| format!("DB error: {e}"))
}

/// Pending invitations (not accepted, not revoked), including expired ones
/// for the administrator to resend or revoke.
pub fn list_sso_invitations(c: &Connection) -> Result<Vec<SsoInvitation>, String> {
    let mut stmt = c
        .prepare(&format!(
            "SELECT {INVITATION_COLUMNS} FROM sso_invitations
             WHERE accepted_at IS NULL AND revoked_at IS NULL ORDER BY created_at DESC"
        ))
        .map_err(|e| format!("DB error: {e}"))?;
    let rows = stmt.query_map([], row_invitation).map_err(|e| format!("DB error: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("DB error: {e}"))
}

pub fn find_sso_invitation_by_token_hash(c: &Connection, token_sha256: &str) -> Result<Option<SsoInvitation>, String> {
    c.query_row(
        &format!("SELECT {INVITATION_COLUMNS} FROM sso_invitations WHERE token_sha256 = ?1"),
        [token_sha256],
        row_invitation,
    )
    .optional()
    .map_err(|e| format!("DB error: {e}"))
}

pub fn find_sso_invitation_by_id(c: &Connection, id: &str) -> Result<Option<SsoInvitation>, String> {
    c.query_row(&format!("SELECT {INVITATION_COLUMNS} FROM sso_invitations WHERE id = ?1"), [id], row_invitation)
        .optional()
        .map_err(|e| format!("DB error: {e}"))
}

pub fn revoke_sso_invitation(c: &Connection, id: &str, now: i64) -> Result<bool, String> {
    let n = c
        .execute(
            "UPDATE sso_invitations SET revoked_at = ?1 WHERE id = ?2 AND accepted_at IS NULL AND revoked_at IS NULL",
            params![now, id],
        )
        .map_err(|e| format!("DB error: {e}"))?;
    Ok(n > 0)
}

pub fn revoke_sso_invitations_for_login(c: &Connection, login: &str, now: i64) -> Result<usize, String> {
    c.execute(
        "UPDATE sso_invitations SET revoked_at = ?1 WHERE rave_lower(login) = rave_lower(?2) AND accepted_at IS NULL AND revoked_at IS NULL",
        params![now, login],
    )
    .map_err(|e| format!("DB error: {e}"))
}

/// A resend: replace the token hash (the previous link stops working) and
/// extend the expiry.
pub fn rotate_sso_invitation_token(
    c: &Connection,
    id: &str,
    token_sha256: &str,
    now: i64,
    expires_at: i64,
) -> Result<bool, String> {
    let n = c
        .execute(
            "UPDATE sso_invitations SET token_sha256 = ?1, last_sent_at = ?2, expires_at = ?3
             WHERE id = ?4 AND accepted_at IS NULL AND revoked_at IS NULL",
            params![token_sha256, now, expires_at, id],
        )
        .map_err(|e| format!("DB error: {e}"))?;
    Ok(n > 0)
}

/// How accepting an invitation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptInvitation {
    /// The invitation was consumed and the link saved.
    Accepted,
    /// Not pending, expired, token rotated, wrong login or provider.
    Invalid,
    /// The account already has a link for this provider (never replaced here).
    AlreadyLinked,
    /// The provider identity is already linked to another Rave account.
    IdentityLinked,
    /// The account signed in to Rave after the invitation was sent:
    /// invitations only link accounts that never have.
    AccountUsed,
}

/// Accept an invitation and save the OIDC link in one transaction. Refuses
/// to replace an existing link for the account or provider identity, and to
/// link an account that has signed in meanwhile (`AccountUsed`). Returns
/// `Invalid` without changing anything when the invitation is no longer usable
/// (already accepted, revoked, expired, token rotated, wrong provider or
/// another login's).
pub fn accept_sso_invitation_with_link(
    c: &Connection,
    invitation_id: &str,
    token_sha256: &str,
    link: &OidcLink,
    now: i64,
) -> Result<AcceptInvitation, String> {
    // Two callbacks may arrive together; wait for the first transaction to
    // commit instead of failing with "database is locked" (the second then
    // reads the accepted invitation and returns Invalid).
    let _ = c.busy_timeout(std::time::Duration::from_secs(5));
    let tx = crate::db::write_tx(c).map_err(|e| format!("DB error: {e}"))?;
    let invitation: Option<SsoInvitation> = tx
        .query_row(
            &format!("SELECT {INVITATION_COLUMNS} FROM sso_invitations WHERE id = ?1"),
            [invitation_id],
            row_invitation,
        )
        .optional()
        .map_err(|e| format!("DB error: {e}"))?;
    let Some(invitation) = invitation else { return Ok(AcceptInvitation::Invalid) };
    if invitation.accepted_at.is_some()
        || invitation.revoked_at.is_some()
        || invitation.expires_at <= now
        || invitation.token_sha256 != token_sha256
        || invitation.provider_id != link.provider_id
        || !invitation.login.eq_ignore_ascii_case(&link.login)
    {
        return Ok(AcceptInvitation::Invalid);
    }
    // Checked when the invitation was created, and again here: a password
    // sign-in while the invitation was pending makes it unusable.
    if login_signed_in(&tx, &invitation.login)? {
        return Ok(AcceptInvitation::AccountUsed);
    }
    let has_link: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM oidc_links WHERE user_hash = ?1 AND provider_id = ?2)",
            params![link.user_hash, link.provider_id],
            |r| r.get(0),
        )
        .map_err(|e| format!("DB error: {e}"))?;
    if has_link {
        return Ok(AcceptInvitation::AlreadyLinked);
    }
    let owner: Option<String> = tx
        .query_row(
            "SELECT user_hash FROM oidc_links WHERE provider_id = ?1 AND issuer = ?2 AND subject = ?3",
            params![link.provider_id, link.issuer, link.subject],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("DB error: {e}"))?;
    if owner.is_some_and(|h| h != link.user_hash) {
        return Ok(AcceptInvitation::IdentityLinked);
    }
    let changed = tx
        .execute(
            "UPDATE sso_invitations SET accepted_at = ?1, accepted_provider_id = ?2, accepted_subject = ?3
             WHERE id = ?4 AND token_sha256 = ?5 AND provider_id = ?6 AND accepted_at IS NULL AND revoked_at IS NULL AND expires_at > ?1",
            params![now, link.provider_id, link.subject, invitation_id, token_sha256, link.provider_id],
        )
        .map_err(|e| format!("DB error: {e}"))?;
    if changed != 1 {
        return Ok(AcceptInvitation::Invalid);
    }
    save_oidc_link_tx(&tx, link, now)?;
    tx.commit().map_err(|e| format!("DB error: {e}"))?;
    Ok(AcceptInvitation::Accepted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn file_database_with_pragmas_and_schema() {
        let tmp = tempfile::tempdir().unwrap();
        let db = ServerDb::open(tmp.path().to_str().unwrap()).unwrap();
        assert!(tmp.path().join("server.sqlite").exists());
        let (journal, sync, fk) = with_server_db(&db, |c| {
            let journal: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).map_err(sql)?;
            let sync: i64 = c.query_row("PRAGMA synchronous", [], |r| r.get(0)).map_err(sql)?;
            let fk: i64 = c.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).map_err(sql)?;
            Ok((journal, sync, fk))
        })
        .await
        .unwrap();
        assert_eq!((journal.to_lowercase().as_str(), sync, fk), ("wal", 2, 1));
        // Opening again runs no migration twice.
        drop(db);
        ServerDb::open(tmp.path().to_str().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn login_is_recorded_once_and_updated() {
        let db = ServerDb::open_in_memory();
        with_server_db(&db, |c| record_login(c, "anna@example.com", "aa11", 100)).await.unwrap();
        with_server_db(&db, |c| record_login(c, "anna@example.com", "aa11", 200)).await.unwrap();
        with_server_db(&db, |c| record_login(c, "bob@example.com", "bb22", 150)).await.unwrap();

        let anna = with_server_db(&db, |c| get_user(c, "anna@example.com")).await.unwrap().unwrap();
        assert_eq!(anna.created_at, Some(100), "kept from the first sign-in");
        assert_eq!(anna.last_login_at, Some(200));
        assert!(!anna.must_change_password && anna.disabled_at.is_none() && anna.created_by.is_none());

        let users = with_server_db(&db, list_users).await.unwrap();
        assert_eq!(users.iter().map(|u| u.login.as_str()).collect::<Vec<_>>(), ["anna@example.com", "bob@example.com"]);
        assert_eq!(with_server_db(&db, |c| logins_for_hash(c, "bb22")).await.unwrap(), ["bob@example.com"]);
        assert!(with_server_db(&db, |c| get_user(c, "carl@example.com")).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn files_quota_per_user() {
        let db = ServerDb::open_in_memory();
        assert_eq!(with_server_db(&db, |c| files_quota_for_hash(c, "aa11")).await.unwrap(), None);
        with_server_db(&db, |c| set_files_quota(c, "Anna@example.com", "aa11", Some(10_240))).await.unwrap();
        assert_eq!(with_server_db(&db, |c| files_quota_for_hash(c, "aa11")).await.unwrap(), Some(10_240));
        assert_eq!(with_server_db(&db, files_quotas).await.unwrap().get("anna@example.com"), Some(&10_240));
        with_server_db(&db, |c| set_files_quota(c, "anna@example.com", "aa11", None)).await.unwrap();
        assert_eq!(with_server_db(&db, |c| files_quota_for_hash(c, "aa11")).await.unwrap(), None);
    }

    #[tokio::test]
    async fn admin_changes_and_forget() {
        let db = ServerDb::open_in_memory();
        with_server_db(&db, |c| {
            add_user(c, "carol@example.com", "cc33", "anna@example.com", 10)?;
            let carol = get_user(c, "carol@example.com")?.unwrap();
            assert_eq!((carol.created_at, carol.created_by.as_deref()), (Some(10), Some("anna@example.com")));
            assert!(carol.must_change_password && carol.last_login_at.is_none());

            record_login(c, "Carol@example.com", "dd44", 20)?;
            assert_eq!(clear_must_change(c, "carol@example.com")?, 2);
            assert!(!get_user(c, "carol@example.com")?.unwrap().must_change_password);
            let mut hashes = hashes_for_login(c, "CAROL@example.com")?;
            hashes.sort();
            assert_eq!(hashes, ["cc33", "dd44"]);

            set_disabled(c, "carol@example.com", "cc33", Some(30))?;
            assert_eq!(get_user(c, "Carol@example.com")?.unwrap().disabled_at, Some(30));
            set_disabled(c, "carol@example.com", "cc33", None)?;
            assert!(get_user(c, "carol@example.com")?.unwrap().disabled_at.is_none());

            // A user never seen gets a row.
            set_must_change(c, "bob@example.com", "bb22", true)?;
            assert!(get_user(c, "bob@example.com")?.unwrap().must_change_password);

            set_meta(c, "ui_language:cc33", "sv")?;
            set_meta(c, "ui_language:bb22", "de")?;
            assert_eq!(forget_user(c, "carol@example.com")?, 2);
            assert!(get_user(c, "carol@example.com")?.is_none());
            assert_eq!((meta(c, "ui_language:cc33")?, meta(c, "ui_language:bb22")?.as_deref()), (None, Some("de")), "the browser language goes too");
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn deletion_mark_restore_and_due() {
        let db = ServerDb::open_in_memory();
        with_server_db(&db, |c| {
            record_login(c, "carol@example.com", "cc33", 1)?;
            mark_deletion(c, "carol@example.com", "cc33", 100)?;
            mark_deletion(c, "dave@example.com", "dd44", 200)?;
            let carol = get_user(c, "carol@example.com")?.unwrap();
            assert_eq!((carol.deletion_pending_at, carol.disabled_at), (Some(100), Some(100)));
            let all: Vec<String> = pending_deletions(c, None)?.into_iter().map(|u| u.login).collect();
            assert_eq!(all, ["carol@example.com", "dave@example.com"]);
            let due: Vec<String> = pending_deletions(c, Some(150))?.into_iter().map(|u| u.login).collect();
            assert_eq!(due, ["carol@example.com"]);

            assert_eq!(deletion_pending(c, "CAROL@example.com")?, Some(100));
            assert_eq!(clear_deletion(c, "CAROL@example.com")?, 1);
            assert_eq!(deletion_pending(c, "carol@example.com")?, None);
            assert_eq!(clear_deletion(c, "carol@example.com")?, 0, "nothing left to restore");
            let carol = get_user(c, "carol@example.com")?.unwrap();
            assert!(carol.deletion_pending_at.is_none() && carol.disabled_at.is_none());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn export_notice_until_dismissed() {
        let db = ServerDb::open_in_memory();
        with_server_db(&db, |c| {
            assert_eq!(export_notice(c, "bob@example.com")?, None);
            set_export_notice(c, "bob@example.com", "bb22", 500)?;
            assert_eq!(export_notice(c, "Bob@example.com")?, Some(500));
            dismiss_export_notice(c, "bob@example.com")?;
            assert_eq!(export_notice(c, "bob@example.com")?, None);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn admin_log_newest_first() {
        let db = ServerDb::open_in_memory();
        for (at, action) in [(1, "add_user"), (2, "reset_password"), (3, "disable")] {
            with_server_db(&db, move |c| log_admin_action(c, at, "anna@example.com", action, Some("bob@example.com"), None))
                .await
                .unwrap();
        }
        let log = with_server_db(&db, |c| list_admin_log(c, 2)).await.unwrap();
        assert_eq!(log.iter().map(|e| e.action.as_str()).collect::<Vec<_>>(), ["disable", "reset_password"]);
        assert_eq!(log[0].target.as_deref(), Some("bob@example.com"));
        assert_eq!(log[0].admin, "anna@example.com");
    }
    #[tokio::test]
    async fn oidc_links_are_keyed_by_provider_issuer_and_subject() {
        let db = ServerDb::open_in_memory();
        let link = OidcLink {
            provider_id: "example".into(),
            issuer: "https://idp-tenant-a.example".into(),
            subject: "shared-subject".into(),
            user_hash: "alice-hash".into(),
            login: "alice@example.com".into(),
            email: Some("alice@example.com".into()),
            refresh_sealed: None,
            last_login_at: None,
        };
        let missing = with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "example")).await.unwrap();
        assert!(missing.is_none(), "an unknown subject has no account");
        with_server_db(&db, { let link = link.clone(); move |c| save_oidc_link(c, &link, 1) }).await.unwrap();
        let found = with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "example")).await.unwrap().unwrap();
        assert_eq!(found.login, "alice@example.com");

        // The same subject from another issuer is a different identity.
        let mut bob = link.clone();
        bob.issuer = "https://idp-tenant-b.example".into();
        bob.user_hash = "bob-hash".into();
        bob.login = "bob@example.com".into();
        with_server_db(&db, { let bob = bob.clone(); move |c| save_oidc_link(c, &bob, 2) }).await.unwrap();
        assert_eq!(with_server_db(&db, |c| list_oidc_links_by_provider(c, "example")).await.unwrap().len(), 2);
        let alice_link = with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "example")).await.unwrap().unwrap();
        let bob_link = with_server_db(&db, |c| find_oidc_link_by_user(c, "bob-hash", "example")).await.unwrap().unwrap();
        assert_eq!(alice_link.issuer, "https://idp-tenant-a.example");
        assert_eq!(bob_link.issuer, "https://idp-tenant-b.example");

        // A second account cannot claim the same provider, issuer and subject.
        let mut impostor = link.clone();
        impostor.user_hash = "carol-hash".into();
        impostor.login = "carol@example.com".into();
        assert!(with_server_db(&db, move |c| save_oidc_link(c, &impostor, 3)).await.is_err(), "one identity cannot open two Rave accounts");

        // A multi-tenant provider can return another issuer for the same
        // account: it still replaces the old link, leaving one per provider.
        let mut changed_issuer = link.clone();
        changed_issuer.issuer = "https://idp-tenant-c.example".into();
        with_server_db(&db, { let changed_issuer = changed_issuer.clone(); move |c| save_oidc_link(c, &changed_issuer, 4) }).await.unwrap();
        let links = with_server_db(&db, |c| list_oidc_links_by_provider(c, "example")).await.unwrap();
        assert_eq!(links.len(), 2, "one link per account and provider");
        let alice_link = with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "example")).await.unwrap().unwrap();
        assert_eq!(alice_link.issuer, "https://idp-tenant-c.example");
        let bob_link = with_server_db(&db, |c| find_oidc_link_by_user(c, "bob-hash", "example")).await.unwrap().unwrap();
        assert_eq!(bob_link.issuer, "https://idp-tenant-b.example");

        assert!(with_server_db(&db, |c| delete_oidc_link(c, "alice-hash", "example")).await.unwrap());
        assert!(with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "example")).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn links_are_listed_and_counted_by_login_in_any_case() {
        let db = ServerDb::open_in_memory();
        let link = |provider: &str, login: &str, hash: &str| OidcLink {
            provider_id: provider.into(),
            issuer: "https://idp.example".into(),
            subject: format!("{provider}-{login}"),
            user_hash: hash.into(),
            login: login.into(),
            email: None,
            refresh_sealed: None,
            last_login_at: None,
        };
        for l in [
            link("first", "Alice@example.com", "alice-hash"),
            link("second", "alice@example.com", "alice-hash"),
            link("first", "bob@example.com", "bob-hash"),
        ] {
            with_server_db(&db, move |c| save_oidc_link(c, &l, 1)).await.unwrap();
        }
        let alice = with_server_db(&db, |c| list_oidc_links_by_login(c, "ALICE@example.com")).await.unwrap();
        assert_eq!(alice.iter().map(|l| l.provider_id.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        let counts = with_server_db(&db, count_oidc_links_by_login).await.unwrap();
        assert_eq!((counts.get("alice@example.com"), counts.get("bob@example.com")), (Some(&2), Some(&1)));
    }

    #[tokio::test]
    async fn subject_lookups_and_refresh_updates_keep_to_their_provider() {
        let db = ServerDb::open_in_memory();
        // Two providers (two clients of one identity provider) with the same
        // issuer and subject, linked to different Rave accounts.
        let alice = OidcLink {
            provider_id: "first".into(),
            issuer: "https://idp.example".into(),
            subject: "shared-subject".into(),
            user_hash: "alice-hash".into(),
            login: "alice@example.com".into(),
            email: None,
            refresh_sealed: Some(b"alice-refresh".to_vec()),
            last_login_at: None,
        };
        let bob = OidcLink {
            provider_id: "second".into(),
            user_hash: "bob-hash".into(),
            login: "bob@example.com".into(),
            refresh_sealed: Some(b"bob-refresh".to_vec()),
            ..alice.clone()
        };
        with_server_db(&db, { let l = alice.clone(); move |c| save_oidc_link(c, &l, 1) }).await.unwrap();
        with_server_db(&db, { let l = bob.clone(); move |c| save_oidc_link(c, &l, 2) }).await.unwrap();
        let found = |provider: &'static str| {
            let db = &db;
            async move {
                with_server_db(db, move |c| find_oidc_link_by_subject(c, provider, "https://idp.example", "shared-subject"))
                    .await
                    .unwrap()
            }
        };
        assert_eq!(found("first").await.unwrap().login, "alice@example.com");
        assert_eq!(found("second").await.unwrap().login, "bob@example.com");
        assert!(found("third").await.is_none());

        assert!(with_server_db(&db, |c| update_oidc_link_refresh(c, "second", "https://idp.example", "shared-subject", b"bob-2")).await.unwrap());
        assert_eq!(found("first").await.unwrap().refresh_sealed.as_deref(), Some(&b"alice-refresh"[..]), "the other provider's link is untouched");
        assert_eq!(found("second").await.unwrap().refresh_sealed.as_deref(), Some(&b"bob-2"[..]));

        assert!(!with_server_db(&db, |c| update_oidc_link_refresh_if_current(c, "first", "https://idp.example", "shared-subject", b"bob-2", b"x")).await.unwrap(),
            "a compare-and-swap does not match another provider's token");
        assert!(with_server_db(&db, |c| update_oidc_link_refresh_if_current(c, "first", "https://idp.example", "shared-subject", b"alice-refresh", b"alice-2")).await.unwrap());
        assert_eq!(found("first").await.unwrap().refresh_sealed.as_deref(), Some(&b"alice-2"[..]));
        assert_eq!(found("second").await.unwrap().refresh_sealed.as_deref(), Some(&b"bob-2"[..]));
        assert!(!with_server_db(&db, |c| update_oidc_link_refresh(c, "third", "https://idp.example", "shared-subject", b"y")).await.unwrap());
    }

    #[tokio::test]
    async fn oidc_provider_create_refuses_duplicate_and_issuer_change_clears_links() {
        let db = ServerDb::open_in_memory();
        let provider = OidcProviderRecord {
            id: "example".into(),
            display_name: "Example".into(),
            issuer: "https://idp.example".into(),
            client_id: "client".into(),
            client_secret_sealed: Some(vec![1, 2, 3]),
            redirect_uri: "https://mail.example.com/api/auth/oidc/example/callback".into(),
            scopes: "openid email".into(),
            enabled: true,
            trusted_admin_two_step: false,
            created_at: 1,
            updated_at: 1,
        };
        let created = with_server_db(&db, { let p = provider.clone(); move |c| create_oidc_provider(c, &p) }).await.unwrap();
        assert!(created);
        let duplicate = OidcProviderRecord { display_name: "Changed".into(), client_secret_sealed: None, ..provider.clone() };
        let created_again = with_server_db(&db, { let p = duplicate; move |c| create_oidc_provider(c, &p) }).await.unwrap();
        assert!(!created_again, "an existing provider is never overwritten by create");
        let kept = with_server_db(&db, |c| get_oidc_provider(c, "example")).await.unwrap().unwrap();
        assert_eq!((kept.display_name.as_str(), kept.client_secret_sealed.clone()), ("Example", Some(vec![1, 2, 3])));

        let link = OidcLink {
            provider_id: "example".into(),
            issuer: "https://idp.example".into(),
            subject: "alice-sub".into(),
            user_hash: "alice-hash".into(),
            login: "alice@example.com".into(),
            email: Some("alice@example.com".into()),
            refresh_sealed: None,
            last_login_at: None,
        };
        with_server_db(&db, { let link = link.clone(); move |c| save_oidc_link(c, &link, 2) }).await.unwrap();
        assert_eq!(with_server_db(&db, |c| list_oidc_links_by_provider(c, "example")).await.unwrap().len(), 1);

        // Saving with the same issuer keeps links.
        let same = OidcProviderRecord { display_name: "Renamed".into(), ..provider.clone() };
        with_server_db(&db, { let p = same; move |c| save_oidc_provider(c, &p) }).await.unwrap();
        assert!(with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "example")).await.unwrap().is_some());

        // Changing the issuer invalidates them.
        let changed = OidcProviderRecord { issuer: "https://idp2.example".into(), updated_at: 3, ..provider };
        with_server_db(&db, { let p = changed; move |c| save_oidc_provider(c, &p) }).await.unwrap();
        assert!(with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "example")).await.unwrap().is_none());
        assert!(with_server_db(&db, |c| list_oidc_links_by_provider(c, "example")).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn move_user_hash_moves_oidc_links() {
        let db = ServerDb::open_in_memory();
        with_server_db(&db, |c| record_login(c, "Alice@example.com", "old-hash", 1)).await.unwrap();
        let link = OidcLink {
            provider_id: "example".into(),
            issuer: "https://idp.example".into(),
            subject: "alice-sub".into(),
            user_hash: "old-hash".into(),
            login: "alice@example.com".into(),
            email: Some("alice@example.com".into()),
            refresh_sealed: None,
            last_login_at: None,
        };
        with_server_db(&db, move |c| save_oidc_link(c, &link, 2)).await.unwrap();
        assert_eq!(with_server_db(&db, |c| move_user_hash(c, "old-hash", "new-hash")).await.unwrap(), 1);
        assert!(with_server_db(&db, |c| find_oidc_link_by_user(c, "old-hash", "example")).await.unwrap().is_none());
        let moved = with_server_db(&db, |c| find_oidc_link_by_user(c, "new-hash", "example")).await.unwrap().unwrap();
        assert_eq!(moved.subject, "alice-sub");
    }

    #[tokio::test]
    async fn an_invitation_cannot_link_an_account_that_signed_in_meanwhile() {
        let db = ServerDb::open_in_memory();
        with_server_db(&db, |c| {
            create_sso_invitation(c, NewSsoInvitation { id: "i1".into(), token_sha256: "h1".into(), login: "bob@example.com".into(), provider_id: "idp".into(), created_by: "admin@example.com".into(), created_at: 100, expires_at: 200, created_user: false })
        })
        .await
        .unwrap();
        assert!(!with_server_db(&db, |c| login_signed_in(c, "bob@example.com")).await.unwrap());
        // Bob signs in with his password (another spelling) while the invitation is pending.
        with_server_db(&db, |c| record_login(c, "Bob@example.com", "bob-hash", 150)).await.unwrap();
        assert!(with_server_db(&db, |c| login_signed_in(c, "bob@example.com")).await.unwrap());
        let link = OidcLink {
            provider_id: "idp".into(),
            issuer: "https://idp.example".into(),
            subject: "sub-bob".into(),
            user_hash: "bob-hash".into(),
            login: "bob@example.com".into(),
            email: Some("bob@example.com".into()),
            refresh_sealed: None,
            last_login_at: None,
        };
        assert_eq!(
            with_server_db(&db, move |c| accept_sso_invitation_with_link(c, "i1", "h1", &link, 160)).await.unwrap(),
            AcceptInvitation::AccountUsed
        );
        assert!(with_server_db(&db, |c| find_oidc_link_by_user(c, "bob-hash", "idp")).await.unwrap().is_none());
        let i = with_server_db(&db, |c| find_sso_invitation_by_id(c, "i1")).await.unwrap().unwrap();
        assert!(i.accepted_at.is_none(), "the invitation is not consumed");
    }

    #[tokio::test]
    async fn sso_invitations_store_only_a_hash_and_are_single_use() {
        let db = ServerDb::open_in_memory();
        // A new invitation revokes a still-pending one for the same login.
        with_server_db(&db, |c| {
            create_sso_invitation(c, NewSsoInvitation { id: "i1".into(), token_sha256: "h1".into(), login: "alice@example.com".into(), provider_id: "idp".into(), created_by: "admin@example.com".into(), created_at: 100, expires_at: 200, created_user: true })
        })
        .await
        .unwrap();
        assert_eq!(with_server_db(&db, list_sso_invitations).await.unwrap().len(), 1);
        let found = with_server_db(&db, |c| find_sso_invitation_by_token_hash(c, "h1")).await.unwrap().unwrap();
        assert_eq!((found.id.as_str(), found.token_sha256.as_str(), found.provider_id.as_str()), ("i1", "h1", "idp"));
        assert!(found.created_user);
        with_server_db(&db, |c| {
            create_sso_invitation(c, NewSsoInvitation { id: "i2".into(), token_sha256: "h2".into(), login: "Alice@example.com".into(), provider_id: "idp".into(), created_by: "admin@example.com".into(), created_at: 101, expires_at: 201, created_user: false })
        })
        .await
        .unwrap();
        let pending = with_server_db(&db, list_sso_invitations).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "i2");
        let old = with_server_db(&db, |c| find_sso_invitation_by_token_hash(c, "h1")).await.unwrap().unwrap();
        assert!(old.revoked_at.is_some());

        let link = OidcLink {
            provider_id: "idp".into(),
            issuer: "https://idp.example".into(),
            subject: "sub-alice".into(),
            user_hash: "alice-hash".into(),
            login: "alice@example.com".into(),
            email: Some("alice@example.com".into()),
            refresh_sealed: Some(vec![9, 8, 7]),
            last_login_at: None,
        };
        // Expired invitations are listed but cannot be accepted.
        let expired_link = link.clone();
        assert_eq!(
            with_server_db(&db, move |c| {
                accept_sso_invitation_with_link(c, "i2", "h2", &expired_link, 201)
            })
            .await
            .unwrap(),
            AcceptInvitation::Invalid
        );

        // An invitation is accepted once with the current token hash and saves the link.
        with_server_db(&db, |c| {
            create_sso_invitation(c, NewSsoInvitation { id: "i3".into(), token_sha256: "h3".into(), login: "alice@example.com".into(), provider_id: "idp".into(), created_by: "admin@example.com".into(), created_at: 300, expires_at: 400, created_user: true })
        })
        .await
        .unwrap();
        let wrong_hash_link = link.clone();
        assert_eq!(
            with_server_db(&db, move |c| {
                accept_sso_invitation_with_link(c, "i3", "wrong", &wrong_hash_link, 350)
            })
            .await
            .unwrap(),
            AcceptInvitation::Invalid
        );
        let mut link2 = link.clone();
        link2.issuer = "https://idp2.example".into();
        assert_eq!(
            with_server_db(&db, move |c| {
                accept_sso_invitation_with_link(c, "i3", "h3", &link2, 350)
            })
            .await
            .unwrap(),
            AcceptInvitation::Accepted
        );
        let link_again = link.clone();
        assert_eq!(
            with_server_db(&db, move |c| {
                accept_sso_invitation_with_link(c, "i3", "h3", &link_again, 350)
            })
            .await
            .unwrap(),
            AcceptInvitation::Invalid
        );
        assert!(with_server_db(&db, list_sso_invitations).await.unwrap().is_empty());
        let saved = with_server_db(&db, |c| find_oidc_link_by_subject(c, "idp", "https://idp2.example", "sub-alice"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.login, "alice@example.com");

        // Revoke and resend rotation.
        with_server_db(&db, |c| {
            create_sso_invitation(c, NewSsoInvitation { id: "i4".into(), token_sha256: "h4".into(), login: "bob@example.com".into(), provider_id: "idp".into(), created_by: "admin@example.com".into(), created_at: 500, expires_at: 600, created_user: true })
        })
        .await
        .unwrap();
        assert!(with_server_db(&db, |c| rotate_sso_invitation_token(c, "i4", "h4b", 510, 610)).await.unwrap());
        assert!(with_server_db(&db, |c| find_sso_invitation_by_token_hash(c, "h4")).await.unwrap().is_none());
        assert!(with_server_db(&db, |c| find_sso_invitation_by_token_hash(c, "h4b")).await.unwrap().is_some());
        assert!(with_server_db(&db, |c| revoke_sso_invitation(c, "i4", 520)).await.unwrap());
        assert!(!with_server_db(&db, |c| revoke_sso_invitation(c, "i4", 521)).await.unwrap());
        assert!(with_server_db(&db, list_sso_invitations).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn sso_invitation_acceptance_never_replaces_an_existing_link() {
        let db = ServerDb::open_in_memory();
        with_server_db(&db, |c| {
            create_sso_invitation(c, NewSsoInvitation { id: "i1".into(), token_sha256: "h1".into(), login: "alice@example.com".into(), provider_id: "idp".into(), created_by: "admin@example.com".into(), created_at: 100, expires_at: 200, created_user: true })
        })
        .await
        .unwrap();
        let link = OidcLink {
            provider_id: "idp".into(),
            issuer: "https://idp.example".into(),
            subject: "sub-one".into(),
            user_hash: "alice-hash".into(),
            login: "alice@example.com".into(),
            email: Some("alice@example.com".into()),
            refresh_sealed: Some(vec![1]),
            last_login_at: None,
        };
        let first = link.clone();
        assert_eq!(
            with_server_db(&db, move |c| accept_sso_invitation_with_link(c, "i1", "h1", &first, 110))
                .await
                .unwrap(),
            AcceptInvitation::Accepted
        );

        // A second invitation for the same account and provider cannot replace the link.
        with_server_db(&db, |c| {
            create_sso_invitation(c, NewSsoInvitation { id: "i2".into(), token_sha256: "h2".into(), login: "alice@example.com".into(), provider_id: "idp".into(), created_by: "admin@example.com".into(), created_at: 120, expires_at: 220, created_user: false })
        })
        .await
        .unwrap();
        let mut replacement = link.clone();
        replacement.subject = "sub-two".into();
        assert_eq!(
            with_server_db(&db, move |c| accept_sso_invitation_with_link(c, "i2", "h2", &replacement, 130))
                .await
                .unwrap(),
            AcceptInvitation::AlreadyLinked
        );
        let pending = with_server_db(&db, list_sso_invitations).await.unwrap();
        assert_eq!(pending.len(), 1, "the invitation stays pending after a refused replacement");
        let saved = with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "idp"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.subject, "sub-one");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_sso_invitation_acceptance_lets_only_one_win() {
        let dir = tempfile::tempdir().unwrap();
        let db = ServerDb::open(dir.path().to_str().unwrap()).unwrap();
        with_server_db(&db, |c| {
            create_sso_invitation(c, NewSsoInvitation { id: "inv".into(), token_sha256: "hash".into(), login: "alice@example.com".into(), provider_id: "idp".into(), created_by: "admin@example.com".into(), created_at: 100, expires_at: 200, created_user: true })
        })
        .await
        .unwrap();
        let link = OidcLink {
            provider_id: "idp".into(),
            issuer: "https://idp.example".into(),
            subject: "sub-alice".into(),
            user_hash: "alice-hash".into(),
            login: "alice@example.com".into(),
            email: Some("alice@example.com".into()),
            refresh_sealed: Some(vec![1, 2, 3]),
            last_login_at: None,
        };
        let (a, b) = (link.clone(), link.clone());
        let (first, second) = tokio::join!(
            with_server_db(&db, move |c| accept_sso_invitation_with_link(c, "inv", "hash", &a, 150)),
            with_server_db(&db, move |c| accept_sso_invitation_with_link(c, "inv", "hash", &b, 150)),
        );
        let outcomes = [first.unwrap(), second.unwrap()];
        assert_eq!(outcomes.iter().filter(|o| **o == AcceptInvitation::Accepted).count(), 1, "{outcomes:?}");
        assert_eq!(outcomes.iter().filter(|o| **o == AcceptInvitation::Invalid).count(), 1, "{outcomes:?}");
        let links = with_server_db(&db, |c| list_oidc_links_by_provider(c, "idp")).await.unwrap();
        assert_eq!(links.len(), 1);
        let inv = with_server_db(&db, |c| find_sso_invitation_by_id(c, "inv")).await.unwrap().unwrap();
        assert!(inv.accepted_at.is_some());
    }

    #[tokio::test]
    async fn relinking_a_new_subject_clears_last_login() {
        let db = ServerDb::open_in_memory();
        let link = OidcLink {
            provider_id: "test".into(),
            issuer: "https://idp.example".into(),
            subject: "sub-one".into(),
            user_hash: "alice-hash".into(),
            login: "alice@example.com".into(),
            email: Some("alice@example.com".into()),
            refresh_sealed: Some(vec![1]),
            last_login_at: None,
        };
        with_server_db(&db, { let link = link.clone(); move |c| save_oidc_link(c, &link, 10) }).await.unwrap();
        with_server_db(&db, |c| record_oidc_link_login(c, "test", "https://idp.example", "sub-one", None, 20))
            .await
            .unwrap();
        let saved = with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "test"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.last_login_at, Some(20));

        // Re-linking the same subject keeps the proof of a successful sign-in.
        let mut same = link.clone();
        same.last_login_at = None;
        with_server_db(&db, { let link = same.clone(); move |c| save_oidc_link(c, &link, 30) }).await.unwrap();
        let saved = with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "test"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.last_login_at, Some(20));

        // A different subject is another identity: it must not inherit the old proof.
        let mut changed = link.clone();
        changed.subject = "sub-two".into();
        changed.last_login_at = None;
        with_server_db(&db, { let link = changed.clone(); move |c| save_oidc_link(c, &link, 40) }).await.unwrap();
        let saved = with_server_db(&db, |c| find_oidc_link_by_user(c, "alice-hash", "test"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.subject, "sub-two");
        assert_eq!(saved.last_login_at, None);
    }
}
