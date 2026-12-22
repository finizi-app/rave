use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// A sender identity record, mirroring the `identities` table.
#[derive(Debug, Clone, Serialize)]
pub struct Identity {
    pub id: i64,
    pub display_name: String,
    pub email: String,
    pub signature_html: String,
    pub is_default: bool,
    pub created_at: String,
    pub updated_at: String,
    /// The connected account (fetch_accounts) this identity belongs to;
    /// `None`: an address of the user's own mailbox.
    pub account_id: Option<i64>,
    /// Reply-To for mail sent as this identity ('' = none).
    pub reply_to: String,
    /// A shared mailbox's address this member may send as (V154,
    /// `crate::shared_mailbox`): kept by the server, not editable to another
    /// address or deletable here; sending is authorised at send time.
    pub shared_mailbox_id: Option<i64>,
}

/// Fields for creating a new identity.
#[derive(Debug, Deserialize)]
pub struct CreateIdentity {
    #[serde(default)]
    pub display_name: String,
    pub email: String,
    #[serde(default)]
    pub signature_html: String,
    #[serde(default)]
    pub is_default: bool,
}

/// Fields for updating an existing identity. All are optional.
#[derive(Debug, Deserialize)]
pub struct UpdateIdentity {
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub signature_html: Option<String>,
    pub is_default: Option<bool>,
    pub reply_to: Option<String>,
}

/// Map a rusqlite row to an Identity struct.
fn row_to_identity(row: &rusqlite::Row<'_>) -> rusqlite::Result<Identity> {
    let is_default_int: i32 = row.get(4)?;
    Ok(Identity {
        id: row.get(0)?,
        display_name: row.get(1)?,
        email: row.get(2)?,
        signature_html: row.get(3)?,
        is_default: is_default_int != 0,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
        account_id: row.get(7)?,
        reply_to: row.get(8)?,
        shared_mailbox_id: row.get(9)?,
    })
}

const IDENTITY_SELECT_COLS: &str =
    "id, display_name, email, signature_html, is_default, created_at, updated_at, account_id, reply_to, shared_mailbox_id";

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// List all identities, ordered by is_default DESC, then email ASC.
pub fn list_identities(conn: &Connection) -> Result<Vec<Identity>, String> {
    let sql = format!(
        "SELECT {IDENTITY_SELECT_COLS} FROM identities ORDER BY is_default DESC, email ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Failed to prepare list_identities: {e}"))?;
    let rows = stmt
        .query_map([], row_to_identity)
        .map_err(|e| format!("Failed to query identities: {e}"))?;

    let mut identities = Vec::new();
    for row in rows {
        identities.push(row.map_err(|e| format!("Failed to read identity row: {e}"))?);
    }
    Ok(identities)
}

/// Get a single identity by ID.
pub fn get_identity(conn: &Connection, id: i64) -> Result<Option<Identity>, String> {
    let sql = format!(
        "SELECT {IDENTITY_SELECT_COLS} FROM identities WHERE id = ?1"
    );
    match conn.query_row(&sql, params![id], row_to_identity) {
        Ok(identity) => Ok(Some(identity)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(format!("Failed to get identity: {e}")),
    }
}

/// Get the default identity. Returns the first one if multiple defaults exist.
#[allow(dead_code)]
pub fn get_default_identity(conn: &Connection) -> Result<Option<Identity>, String> {
    let sql = format!(
        "SELECT {IDENTITY_SELECT_COLS} FROM identities WHERE is_default = 1 LIMIT 1"
    );
    match conn.query_row(&sql, [], row_to_identity) {
        Ok(identity) => Ok(Some(identity)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(format!("Failed to get default identity: {e}")),
    }
}

/// Create a new identity. If `is_default` is true, clears the default flag
/// on all other identities first.
pub fn create_identity(
    conn: &Connection,
    data: &CreateIdentity,
) -> Result<Identity, String> {
    create_identity_with(conn, data, None, "")
}

/// Create an identity that may belong to a connected account, with a Reply-To.
pub fn create_identity_with(
    conn: &Connection,
    data: &CreateIdentity,
    account_id: Option<i64>,
    reply_to: &str,
) -> Result<Identity, String> {
    if data.is_default {
        clear_default(conn)?;
    }

    conn.execute(
        "INSERT INTO identities (display_name, email, signature_html, is_default, account_id, reply_to)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            data.display_name,
            data.email,
            crate::signature::sanitize(&data.signature_html),
            data.is_default as i32,
            account_id,
            reply_to.trim(),
        ],
    )
    .map_err(|e| format!("Failed to create identity: {e}"))?;

    let id = conn.last_insert_rowid();
    get_identity(conn, id)?
        .ok_or_else(|| "Failed to read back created identity".to_string())
}

/// Update an existing identity. Only provided fields are changed.
/// If `is_default` is set to true, clears the default flag on all others first.
pub fn update_identity(
    conn: &Connection,
    id: i64,
    data: &UpdateIdentity,
) -> Result<Option<Identity>, String> {
    // Check it exists.
    if get_identity(conn, id)?.is_none() {
        return Ok(None);
    }

    if data.is_default == Some(true) {
        clear_default(conn)?;
    }

    let mut sets = Vec::new();
    let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let mut idx = 1;

    if let Some(ref display_name) = data.display_name {
        sets.push(format!("display_name = ?{idx}"));
        values.push(Box::new(display_name.clone()));
        idx += 1;
    }
    if let Some(ref email) = data.email {
        sets.push(format!("email = ?{idx}"));
        values.push(Box::new(email.clone()));
        idx += 1;
    }
    if let Some(ref signature_html) = data.signature_html {
        sets.push(format!("signature_html = ?{idx}"));
        values.push(Box::new(crate::signature::sanitize(signature_html)));
        idx += 1;
    }
    if let Some(ref reply_to) = data.reply_to {
        sets.push(format!("reply_to = ?{idx}"));
        values.push(Box::new(reply_to.trim().to_string()));
        idx += 1;
    }
    if let Some(is_default) = data.is_default {
        sets.push(format!("is_default = ?{idx}"));
        values.push(Box::new(is_default as i32));
        idx += 1;
    }

    if sets.is_empty() {
        return get_identity(conn, id);
    }

    sets.push("updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')".to_string());
    let set_clause = sets.join(", ");
    let sql = format!("UPDATE identities SET {set_clause} WHERE id = ?{idx}");
    values.push(Box::new(id));

    let params_refs: Vec<&dyn rusqlite::types::ToSql> = values.iter().map(|v| v.as_ref()).collect();

    conn.execute(&sql, params_refs.as_slice())
        .map_err(|e| format!("Failed to update identity: {e}"))?;

    get_identity(conn, id)
}

/// Where an identity's mail arrives: a connected account, or `None` for the mailbox.
pub fn set_account(conn: &Connection, id: i64, account_id: Option<i64>) -> Result<(), String> {
    conn.execute(
        "UPDATE identities SET account_id = ?2, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE id = ?1",
        params![id, account_id],
    )
    .map_err(|e| format!("Failed to move identity: {e}"))?;
    Ok(())
}

/// The shared mailbox an identity sends as, if it is one (`crate::shared_mailbox`).
pub fn shared_mailbox_of(conn: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    Ok(conn
        .query_row("SELECT shared_mailbox_id FROM identities WHERE id = ?1", [id], |r| r.get::<_, Option<i64>>(0))
        .optional()?
        .flatten())
}

/// The member's identities of shared mailboxes: (id, mailbox id, address).
pub fn shared_identities(conn: &Connection) -> rusqlite::Result<Vec<(i64, i64, String)>> {
    let mut stmt = conn.prepare("SELECT id, shared_mailbox_id, email FROM identities WHERE shared_mailbox_id IS NOT NULL ORDER BY id")?;
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
}

/// Keep an identity for sending as `email` of shared mailbox `mailbox_id`:
/// the one there is (its name and signature are the member's), else a new
/// row of its own. A personal identity with the same address (the member
/// connected that account themselves too) is never taken over: it stays
/// theirs, with its own server, and removing the membership leaves it.
pub fn ensure_shared_identity(conn: &Connection, mailbox_id: i64, email: &str, display_name: &str) -> rusqlite::Result<i64> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM identities WHERE lower(email) = lower(?1) AND shared_mailbox_id = ?2 ORDER BY id LIMIT 1",
            params![email, mailbox_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO identities (display_name, email, signature_html, is_default, shared_mailbox_id) VALUES (?1, ?2, '', 0, ?3)",
        params![display_name.trim(), email.trim(), mailbox_id],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Remove the identities of shared mailbox `mailbox_id` whose address is not
/// in `keep` (all of them with an empty `keep`), and the unsent mail in the
/// outbox that would go out as them. The removed identities' ids.
pub fn remove_shared_identities(conn: &Connection, mailbox_id: i64, keep: &[String]) -> rusqlite::Result<Vec<i64>> {
    let gone: Vec<i64> = shared_identities(conn)?
        .into_iter()
        .filter(|(_, m, email)| *m == mailbox_id && !keep.iter().any(|k| k.eq_ignore_ascii_case(email)))
        .map(|(id, _, _)| id)
        .collect();
    for id in &gone {
        conn.execute("DELETE FROM outbox WHERE from_identity_id = ?1 AND state IN ('scheduled', 'failed', 'held')", [id])?;
        conn.execute("DELETE FROM identity_smtp WHERE identity_id = ?1", [id])?;
        conn.execute("DELETE FROM identities WHERE id = ?1", [id])?;
    }
    Ok(gone)
}

/// Delete an identity by ID. Returns true if a row was deleted.
pub fn delete_identity(conn: &Connection, id: i64) -> Result<bool, String> {
    let deleted = conn
        .execute("DELETE FROM identities WHERE id = ?1", params![id])
        .map_err(|e| format!("Failed to delete identity: {e}"))?;
    Ok(deleted > 0)
}

/// Whether this identity is a connected account's own address (the account's
/// login, linked to it): it goes with the account, never on its own.
pub fn is_account_own_address(conn: &Connection, id: i64) -> Result<bool, String> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM identities i JOIN fetch_accounts f ON f.id = i.account_id
                       WHERE i.id = ?1 AND lower(f.username) = lower(i.email))",
        params![id],
        |r| r.get(0),
    )
    .map_err(|e| format!("Failed to check identity: {e}"))
}

/// The identity of a connected account's address: an identity with that
/// address that belongs to no other account is linked to it, else one is
/// created (named `name`). Returns its id.
pub fn ensure_account_identity(conn: &Connection, account_id: i64, email: &str, name: &str) -> Result<i64, String> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM identities WHERE lower(email) = lower(?1) AND (account_id IS NULL OR account_id = ?2)
             ORDER BY (account_id = ?2) DESC, id LIMIT 1",
            params![email, account_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to find identity: {e}"))?;
    if let Some(id) = existing {
        conn.execute("UPDATE identities SET account_id = ?2 WHERE id = ?1", params![id, account_id])
            .map_err(|e| format!("Failed to link identity: {e}"))?;
        return Ok(id);
    }
    let data = CreateIdentity { display_name: name.trim().to_string(), email: email.to_string(), signature_html: String::new(), is_default: false };
    Ok(create_identity_with(conn, &data, Some(account_id), "")?.id)
}

/// How an identity sends, for the account Send switch: `None` when it has no
/// route of its own (the default server), else (mode, account it goes
/// through, host).
pub type Route = Option<(String, Option<i64>, String)>;

/// The identities that belong to a connected account, with their address and route.
pub fn account_identity_routes(conn: &Connection, account_id: i64) -> Result<Vec<(i64, String, Route)>, String> {
    let fail = |e: rusqlite::Error| format!("Failed to list account identities: {e}");
    let mut stmt = conn
        .prepare(
            "SELECT i.id, i.email, s.mode, s.account_id, s.host FROM identities i
             LEFT JOIN identity_smtp s ON s.identity_id = i.id
             WHERE i.account_id = ?1 ORDER BY i.id",
        )
        .map_err(fail)?;
    let rows = stmt
        .query_map([account_id], |r| {
            let mode: Option<String> = r.get(2)?;
            let via: Option<i64> = r.get(3)?;
            let host: Option<String> = r.get(4)?;
            Ok((r.get(0)?, r.get(1)?, mode.map(|m| (m, via, host.unwrap_or_default()))))
        })
        .map_err(fail)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(fail)
}

/// An identity that sends through a connected account.
#[derive(Debug, Clone)]
pub struct Routed {
    pub email: String,
    /// The connected account the address belongs to (None: the mailbox).
    pub owner: Option<i64>,
    pub is_default: bool,
}

/// The identities that send through a connected account (its own and any
/// other address routed through it).
pub fn routed_through(conn: &Connection, account_id: i64) -> Result<Vec<Routed>, String> {
    let fail = |e: rusqlite::Error| format!("Failed to list routed identities: {e}");
    let mut stmt = conn
        .prepare(
            "SELECT i.id, i.email, i.account_id, i.is_default FROM identities i
             JOIN identity_smtp s ON s.identity_id = i.id
             WHERE s.mode = 'account' AND s.account_id = ?1 ORDER BY i.id",
        )
        .map_err(fail)?;
    let rows = stmt
        .query_map([account_id], |r| Ok(Routed { email: r.get(1)?, owner: r.get(2)?, is_default: r.get(3)? }))
        .map_err(fail)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(fail)
}

/// Another identity with this address (case-insensitive), other than `except`.
pub fn email_taken(conn: &Connection, email: &str, except: Option<i64>) -> Result<bool, String> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM identities WHERE lower(email) = lower(?1) AND id != ?2)",
        params![email.trim(), except.unwrap_or(-1)],
        |r| r.get(0),
    )
    .map_err(|e| format!("Failed to check identity: {e}"))
}

/// Check if any identities exist.
pub fn has_identities(conn: &Connection) -> Result<bool, String> {
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM identities", [], |row| row.get(0))
        .map_err(|e| format!("Failed to count identities: {e}"))?;
    Ok(count > 0)
}

/// Clear the is_default flag on all identities.
fn clear_default(conn: &Connection) -> Result<(), String> {
    conn.execute(
        "UPDATE identities SET is_default = 0, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE is_default = 1",
        [],
    )
    .map_err(|e| format!("Failed to clear default identity: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::pool::open_test_db;

    #[test]
    fn test_create_and_list_identities() {
        let conn = open_test_db();

        let identity = create_identity(
            &conn,
            &CreateIdentity {
                display_name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
                signature_html: "<p>Best,<br>Alice</p>".to_string(),
                is_default: true,
            },
        )
        .unwrap();

        assert_eq!(identity.display_name, "Alice");
        assert_eq!(identity.email, "alice@example.com");
        assert!(identity.is_default);

        let all = list_identities(&conn).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].email, "alice@example.com");
    }

    #[test]
    fn test_only_one_default() {
        let conn = open_test_db();

        let first = create_identity(
            &conn,
            &CreateIdentity {
                display_name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
                signature_html: String::new(),
                is_default: true,
            },
        )
        .unwrap();

        let second = create_identity(
            &conn,
            &CreateIdentity {
                display_name: "Bob".to_string(),
                email: "bob@example.com".to_string(),
                signature_html: String::new(),
                is_default: true,
            },
        )
        .unwrap();

        // Second should be default, first should not.
        assert!(second.is_default);
        let refreshed_first = get_identity(&conn, first.id).unwrap().unwrap();
        assert!(!refreshed_first.is_default);
    }

    #[test]
    fn test_update_identity() {
        let conn = open_test_db();

        let identity = create_identity(
            &conn,
            &CreateIdentity {
                display_name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
                signature_html: String::new(),
                is_default: false,
            },
        )
        .unwrap();

        let updated = update_identity(
            &conn,
            identity.id,
            &UpdateIdentity {
                display_name: Some("Alice Smith".to_string()),
                email: None,
                signature_html: None,
                is_default: None,
                reply_to: None,
            },
        )
        .unwrap()
        .unwrap();

        assert_eq!(updated.display_name, "Alice Smith");
        assert_eq!(updated.email, "alice@example.com");
    }

    #[test]
    fn test_delete_identity() {
        let conn = open_test_db();

        let identity = create_identity(
            &conn,
            &CreateIdentity {
                display_name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
                signature_html: String::new(),
                is_default: false,
            },
        )
        .unwrap();

        assert!(delete_identity(&conn, identity.id).unwrap());
        assert!(get_identity(&conn, identity.id).unwrap().is_none());
        assert!(!delete_identity(&conn, identity.id).unwrap());
    }

    #[test]
    fn test_has_identities() {
        let conn = open_test_db();
        assert!(!has_identities(&conn).unwrap());

        create_identity(
            &conn,
            &CreateIdentity {
                display_name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
                signature_html: String::new(),
                is_default: true,
            },
        )
        .unwrap();

        assert!(has_identities(&conn).unwrap());
    }

    #[test]
    fn test_signature_is_cleaned_when_saved() {
        let conn = open_test_db();
        let identity = create_identity(
            &conn,
            &CreateIdentity {
                display_name: "Alice".to_string(),
                email: "alice@example.com".to_string(),
                signature_html: r#"<table><tr><td style="padding: 4px; position: fixed">Alice</td></tr></table><script>alert(1)</script>"#.to_string(),
                is_default: true,
            },
        )
        .unwrap();
        assert!(identity.signature_html.contains(r#"<td style="padding: 4px">Alice</td>"#), "{}", identity.signature_html);
        assert!(!identity.signature_html.contains("script"));

        let update = UpdateIdentity {
            display_name: None,
            email: None,
            signature_html: Some(r#"<p onclick="alert(1)">Bye</p>"#.to_string()),
            is_default: None,
            reply_to: None,
        };
        let updated = update_identity(&conn, identity.id, &update).unwrap().unwrap();
        assert_eq!(updated.signature_html, "<p>Bye</p>");
    }
    #[test]
    fn a_shared_mailbox_never_takes_over_a_personal_identity() {
        let conn = open_test_db();
        // The member also connected the team account personally.
        let own = create_identity(
            &conn,
            &CreateIdentity { display_name: "Team".into(), email: "team@example.com".into(), signature_html: String::new(), is_default: false },
        )
        .unwrap()
        .id;
        conn.execute(
            "INSERT INTO identity_smtp (identity_id, mode, host, port, security, updated_at) VALUES (?1, 'custom', 'smtp.example.com', 465, 'tls', 0)",
            [own],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO outbox (id, to_addrs, from_identity_id, send_after, scheduled) VALUES ('o1', '[]', ?1, '2030-01-01T00:00:00Z', 1)",
            [own],
        )
        .unwrap();

        let shared = ensure_shared_identity(&conn, 3, "TEAM@example.com", "Team").unwrap();
        assert_ne!(shared, own);
        assert_eq!(ensure_shared_identity(&conn, 3, "team@example.com", "Team").unwrap(), shared);
        assert_eq!(shared_mailbox_of(&conn, own).unwrap(), None);
        assert_eq!(shared_mailbox_of(&conn, shared).unwrap(), Some(3));

        // Demotion keeps nothing of the mailbox's; removal the same.
        assert_eq!(remove_shared_identities(&conn, 3, &[]).unwrap(), vec![shared]);
        assert_eq!(list_identities(&conn).unwrap().iter().map(|i| i.id).collect::<Vec<_>>(), vec![own]);
        let smtp: i64 = conn.query_row("SELECT COUNT(*) FROM identity_smtp WHERE identity_id = ?1", [own], |r| r.get(0)).unwrap();
        let queued: i64 = conn.query_row("SELECT COUNT(*) FROM outbox WHERE from_identity_id = ?1", [own], |r| r.get(0)).unwrap();
        assert_eq!((smtp, queued), (1, 1));
    }
}
