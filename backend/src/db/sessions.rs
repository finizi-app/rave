//! Where a mailbox is signed in (Settings → Security → Sessions). The session
//! itself lives in [`crate::auth::session::SessionStore`]; a row here only
//! describes it, keyed by an opaque hash of the token. See V061.

use rusqlite::{Connection, params};
#[cfg(test)]
use rusqlite::OptionalExtension;

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    /// Opaque id (a hash of the session token), safe to show to the browser.
    pub id: String,
    /// The b4b-api session this session was opened from by SSO, if any:
    /// revoking that one (routes/internal.rs) signs this session out.
    pub sid: Option<String>,
    /// Name of the persisted session file, when sessions are persisted.
    pub file: Option<String>,
    pub user_agent: String,
    pub ip: String,
    /// Unix seconds; None for sessions signed in before this was recorded.
    pub created_at: Option<i64>,
    pub last_active: i64,
}

fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: r.get(0)?,
        sid: r.get(1)?,
        file: r.get(2)?,
        user_agent: r.get(3)?,
        ip: r.get(4)?,
        created_at: r.get(5)?,
        last_active: r.get(6)?,
    })
}

/// A new sign-in: record it (replacing a row with the same id).
pub fn insert(conn: &Connection, row: &SessionRow) -> Result<(), String> {
    conn.execute(
        "INSERT OR REPLACE INTO sessions (id, sid, file, user_agent, ip, created_at, last_active)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![row.id, row.sid, row.file, row.user_agent, row.ip, row.created_at, row.last_active],
    )
    .map(|_| ())
    .map_err(|e| format!("Failed to record session: {e}"))
}

/// The browser of a session opened the app: note its user agent, address and
/// the time. A session without a row (signed in before rows were kept) gets
/// one, without a sign-in time. `sid` is the b4b-api session it is bound to.
pub fn seen(
    conn: &Connection,
    id: &str,
    sid: Option<&str>,
    file: Option<&str>,
    user_agent: &str,
    ip: &str,
    now: i64,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO sessions (id, sid, file, user_agent, ip, created_at, last_active)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)
         ON CONFLICT(id) DO UPDATE SET user_agent = excluded.user_agent, ip = excluded.ip,
             last_active = excluded.last_active, file = COALESCE(sessions.file, excluded.file)",
        params![id, sid, file, user_agent, ip, now],
    )
    .map(|_| ())
    .map_err(|e| format!("Failed to record session: {e}"))
}

pub fn list(conn: &Connection) -> Result<Vec<SessionRow>, String> {
    let mut stmt = conn
        .prepare("SELECT id, sid, file, user_agent, ip, created_at, last_active FROM sessions ORDER BY last_active DESC")
        .map_err(|e| format!("Failed to read sessions: {e}"))?;
    stmt.query_map([], from_row)
        .and_then(|rows| rows.collect())
        .map_err(|e| format!("Failed to read sessions: {e}"))
}

#[cfg(test)]
pub fn get(conn: &Connection, id: &str) -> Result<Option<SessionRow>, String> {
    conn.query_row(
        "SELECT id, sid, file, user_agent, ip, created_at, last_active FROM sessions WHERE id = ?1",
        params![id],
        from_row,
    )
    .optional()
    .map_err(|e| format!("Failed to read session: {e}"))
}

pub fn delete(conn: &Connection, ids: &[String]) -> Result<(), String> {
    for id in ids {
        conn.execute("DELETE FROM sessions WHERE id = ?1", params![id])
            .map_err(|e| format!("Failed to delete session: {e}"))?;
    }
    Ok(())
}

/// Rebind a session's row to another b4b-api session (SSO re-entry rebinds
/// the live session, routes/sso.rs). `None` records a direct password sign-in.
pub fn set_sid(conn: &Connection, id: &str, sid: Option<&str>) -> Result<(), String> {
    conn.execute("UPDATE sessions SET sid = ?2 WHERE id = ?1", params![id, sid])
        .map(|_| ())
        .map_err(|e| format!("Failed to record the session's b4b session: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::pool::open_test_db;

    fn row(id: &str, last_active: i64) -> SessionRow {
        SessionRow {
            id: id.into(),
            sid: None,
            file: Some(format!("file-{id}")),
            user_agent: "UA".into(),
            ip: "203.0.113.1".into(),
            created_at: Some(100),
            last_active,
        }
    }

    #[test]
    fn insert_list_and_delete() {
        let conn = open_test_db();
        insert(&conn, &row("a", 10)).unwrap();
        insert(&conn, &row("b", 20)).unwrap();
        let ids: Vec<String> = list(&conn).unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["b", "a"]);
        delete(&conn, &["b".to_string()]).unwrap();
        assert_eq!(list(&conn).unwrap(), vec![row("a", 10)]);
    }

    #[test]
    fn seen_adds_a_row_without_sign_in_time_and_updates_an_existing_one() {
        let conn = open_test_db();
        seen(&conn, "old", None, Some("f"), "Firefox", "198.51.100.2", 50).unwrap();
        let r = get(&conn, "old").unwrap().unwrap();
        assert_eq!(r.created_at, None);
        assert_eq!(r.user_agent, "Firefox");

        insert(&conn, &row("a", 10)).unwrap();
        seen(&conn, "a", None, None, "Chrome", "198.51.100.3", 60).unwrap();
        let r = get(&conn, "a").unwrap().unwrap();
        assert_eq!((r.created_at, r.last_active, r.ip.as_str(), r.file.as_deref()), (Some(100), 60, "198.51.100.3", Some("file-a")));
    }

    #[test]
    fn sid_is_recorded_and_rebound() {
        let conn = open_test_db();
        let mut bound = row("a", 10);
        bound.sid = Some("b4b-session".into());
        insert(&conn, &bound).unwrap();
        assert_eq!(list(&conn).unwrap()[0].sid.as_deref(), Some("b4b-session"));

        // Re-entry through a second b4b session rebinds the row.
        set_sid(&conn, "a", Some("b4b-session-2")).unwrap();
        assert_eq!(get(&conn, "a").unwrap().unwrap().sid.as_deref(), Some("b4b-session-2"));
        set_sid(&conn, "a", None).unwrap();
        assert_eq!(get(&conn, "a").unwrap().unwrap().sid, None);
    }
}
