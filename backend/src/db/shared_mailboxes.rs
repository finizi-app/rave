//! Shared mailboxes in the server database (V019, see `crate::shared_mailbox`):
//! the mailboxes, and who may read or send as each.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

/// At most this many members per mailbox: bounds the rights written per
/// folder and the copies of its index (one per member).
pub const MAX_MEMBERS: usize = 20;

#[derive(Debug)]
pub enum SharedDbError {
    Sql(rusqlite::Error),
    /// The server database could not be reached.
    Unavailable(String),
    /// A mailbox with this login exists.
    Exists,
    /// The mailbox already has [`MAX_MEMBERS`] members.
    MemberLimit,
}

impl std::fmt::Display for SharedDbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SharedDbError::Sql(e) => write!(f, "shared mailboxes: {e}"),
            SharedDbError::Unavailable(e) => write!(f, "shared mailboxes: {e}"),
            SharedDbError::Exists => write!(f, "a shared mailbox with this address exists"),
            SharedDbError::MemberLimit => write!(f, "a shared mailbox has at most {MAX_MEMBERS} members"),
        }
    }
}

impl From<rusqlite::Error> for SharedDbError {
    fn from(e: rusqlite::Error) -> Self {
        SharedDbError::Sql(e)
    }
}

impl From<super::server::ServerDbUnavailable> for SharedDbError {
    fn from(e: super::server::ServerDbUnavailable) -> Self {
        SharedDbError::Unavailable(e.0)
    }
}

type Result<T> = std::result::Result<T, SharedDbError>;

/// What a member may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Read, and mark read or unread (the read state is the mailbox's).
    Read,
    /// Also flag, tag, move, delete, file, and send as the mailbox.
    Send,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Read => "read",
            Role::Send => "send",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "read" => Some(Role::Read),
            "send" => Some(Role::Send),
            _ => None,
        }
    }

    pub fn may_send(self) -> bool {
        self == Role::Send
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SharedMailbox {
    pub id: i64,
    pub login: String,
    pub user_hash: String,
    pub name: String,
    pub password_enc: Vec<u8>,
    pub created_at: i64,
    pub created_by: String,
    pub disabled_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Member {
    pub mailbox_id: i64,
    pub login: String,
    pub role: Role,
    /// Being removed: rights still to be taken away in Dovecot.
    pub revoking: bool,
    pub added_at: i64,
    pub added_by: String,
}

const MAILBOX_COLS: &str = "id, login, user_hash, name, password_enc, created_at, created_by, disabled_at";

fn mailbox(r: &rusqlite::Row<'_>) -> rusqlite::Result<SharedMailbox> {
    Ok(SharedMailbox {
        id: r.get(0)?,
        login: r.get(1)?,
        user_hash: r.get(2)?,
        name: r.get(3)?,
        password_enc: r.get(4)?,
        created_at: r.get(5)?,
        created_by: r.get(6)?,
        disabled_at: r.get(7)?,
    })
}

const MEMBER_COLS: &str = "mailbox_id, login, role, state, added_at, added_by";

fn member(r: &rusqlite::Row<'_>) -> rusqlite::Result<Member> {
    let role: String = r.get(2)?;
    let state: String = r.get(3)?;
    Ok(Member {
        mailbox_id: r.get(0)?,
        login: r.get(1)?,
        // An unknown role (a later version's) is the least: read.
        role: Role::parse(&role).unwrap_or(Role::Read),
        revoking: state != "active",
        added_at: r.get(4)?,
        added_by: r.get(5)?,
    })
}

/// A new mailbox; its id.
pub fn create(
    c: &Connection,
    login: &str,
    user_hash: &str,
    name: &str,
    password_enc: &[u8],
    now: i64,
    by: &str,
) -> Result<i64> {
    let done = c.execute(
        "INSERT INTO shared_mailboxes (login, user_hash, name, password_enc, created_at, created_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(login) DO NOTHING",
        params![login, user_hash, name, password_enc, now, by],
    )?;
    if done == 0 {
        return Err(SharedDbError::Exists);
    }
    Ok(c.last_insert_rowid())
}

/// Every mailbox, deleted ones too, by name.
pub fn list(c: &Connection) -> Result<Vec<SharedMailbox>> {
    let mut stmt = c.prepare(&format!("SELECT {MAILBOX_COLS} FROM shared_mailboxes ORDER BY name COLLATE NOCASE, id"))?;
    let rows = stmt.query_map([], mailbox)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub fn get(c: &Connection, id: i64) -> Result<Option<SharedMailbox>> {
    Ok(c.query_row(&format!("SELECT {MAILBOX_COLS} FROM shared_mailboxes WHERE id = ?1"), [id], mailbox).optional()?)
}

pub fn rename(c: &Connection, id: i64, name: &str) -> Result<bool> {
    Ok(c.execute("UPDATE shared_mailboxes SET name = ?2 WHERE id = ?1", params![id, name])? > 0)
}

/// Deleted: no member is served or may send from now on.
pub fn disable(c: &Connection, id: i64, now: i64) -> Result<()> {
    c.execute("UPDATE shared_mailboxes SET disabled_at = ?2 WHERE id = ?1 AND disabled_at IS NULL", params![id, now])?;
    Ok(())
}

/// Gone for good (after the owner's purge): the mailbox and its members.
pub fn delete_by_login(c: &Connection, login: &str) -> Result<bool> {
    let tx = c.unchecked_transaction()?;
    tx.execute("DELETE FROM shared_members WHERE mailbox_id IN (SELECT id FROM shared_mailboxes WHERE login = lower(?1))", [login])?;
    let n = tx.execute("DELETE FROM shared_mailboxes WHERE login = lower(?1)", [login])?;
    tx.commit()?;
    Ok(n > 0)
}

/// The mailbox's members, revoking ones included.
pub fn members(c: &Connection, mailbox_id: i64) -> Result<Vec<Member>> {
    let mut stmt =
        c.prepare(&format!("SELECT {MEMBER_COLS} FROM shared_members WHERE mailbox_id = ?1 ORDER BY login"))?;
    let rows = stmt.query_map([mailbox_id], member)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Every member row of every mailbox.
pub fn all_members(c: &Connection) -> Result<Vec<Member>> {
    let mut stmt = c.prepare(&format!("SELECT {MEMBER_COLS} FROM shared_members ORDER BY mailbox_id, login"))?;
    let rows = stmt.query_map([], member)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The mailboxes `login` is an active member of (not deleted ones), with the role.
pub fn memberships(c: &Connection, login: &str) -> Result<Vec<(SharedMailbox, Role)>> {
    let cols = MAILBOX_COLS.split(", ").map(|col| format!("b.{col}")).collect::<Vec<_>>().join(", ");
    let mut stmt = c.prepare(&format!(
        "SELECT {cols}, m.role FROM shared_members m JOIN shared_mailboxes b ON b.id = m.mailbox_id
         WHERE m.login = lower(?1) AND m.state = 'active' AND b.disabled_at IS NULL ORDER BY b.name COLLATE NOCASE, b.id"
    ))?;
    let rows = stmt
        .query_map([login], |r| {
            let role: String = r.get(8)?;
            Ok((mailbox(r)?, Role::parse(&role).unwrap_or(Role::Read)))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The role `login` has in the mailbox right now: an active member of a
/// mailbox that is not deleted. What sending is authorised against.
pub fn role_now(c: &Connection, mailbox_id: i64, login: &str) -> Result<Option<Role>> {
    let role: Option<String> = c
        .query_row(
            "SELECT m.role FROM shared_members m JOIN shared_mailboxes b ON b.id = m.mailbox_id
             WHERE m.mailbox_id = ?1 AND m.login = lower(?2) AND m.state = 'active' AND b.disabled_at IS NULL",
            params![mailbox_id, login],
            |r| r.get(0),
        )
        .optional()?;
    Ok(role.as_deref().and_then(Role::parse))
}

/// Add a member or change their role (active again if they were being removed).
/// Refused past [`MAX_MEMBERS`].
pub fn set_member(c: &Connection, mailbox_id: i64, login: &str, role: Role, now: i64, by: &str) -> Result<()> {
    let tx = c.unchecked_transaction()?;
    let others: i64 = tx.query_row(
        "SELECT COUNT(*) FROM shared_members WHERE mailbox_id = ?1 AND login <> lower(?2)",
        params![mailbox_id, login],
        |r| r.get(0),
    )?;
    if others as usize >= MAX_MEMBERS {
        return Err(SharedDbError::MemberLimit);
    }
    tx.execute(
        "INSERT INTO shared_members (mailbox_id, login, role, state, added_at, added_by)
         VALUES (?1, lower(?2), ?3, 'active', ?4, ?5)
         ON CONFLICT(mailbox_id, login) DO UPDATE SET role = ?3, state = 'active'",
        params![mailbox_id, login, role.as_str(), now, by],
    )?;
    tx.commit()?;
    Ok(())
}

/// The first step of a removal: from now on no member (nothing is served or
/// sent for them); the row stays until the rights are gone in Dovecot.
/// Whether they were a member.
pub fn mark_revoking(c: &Connection, mailbox_id: i64, login: &str) -> Result<bool> {
    Ok(c.execute(
        "UPDATE shared_members SET state = 'revoking' WHERE mailbox_id = ?1 AND login = lower(?2)",
        params![mailbox_id, login],
    )? > 0)
}

/// The last step of a removal: the row goes, unless they were added again meanwhile.
pub fn forget_revoked(c: &Connection, mailbox_id: i64, login: &str) -> Result<()> {
    c.execute(
        "DELETE FROM shared_members WHERE mailbox_id = ?1 AND login = lower(?2) AND state = 'revoking'",
        params![mailbox_id, login],
    )?;
    Ok(())
}

/// Whether `login` is a shared mailbox's owner (who cannot sign in).
pub fn is_owner(c: &Connection, login: &str) -> Result<bool> {
    Ok(c.query_row("SELECT 1 FROM shared_mailboxes WHERE login = lower(?1)", [login], |_| Ok(()))
        .optional()?
        .is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        super::super::server::run_migrations_for_tests(&mut c);
        c
    }

    #[test]
    fn mailboxes_and_members() {
        let c = db();
        let id = create(&c, "team@example.com", "h1", "Team", b"sealed", 100, "admin@example.com").unwrap();
        assert!(matches!(create(&c, "team@example.com", "h1", "Again", b"x", 101, "a"), Err(SharedDbError::Exists)));
        assert!(is_owner(&c, "Team@Example.com").unwrap());
        assert!(is_owner(&c, "team@example.com").unwrap());
        assert!(!is_owner(&c, "alice@example.com").unwrap());

        set_member(&c, id, "Alice@example.com", Role::Send, 110, "admin@example.com").unwrap();
        set_member(&c, id, "bob@example.com", Role::Read, 111, "admin@example.com").unwrap();
        assert_eq!(role_now(&c, id, "alice@example.com").unwrap(), Some(Role::Send));
        assert_eq!(role_now(&c, id, "bob@example.com").unwrap(), Some(Role::Read));
        assert_eq!(role_now(&c, id, "carol@example.com").unwrap(), None);
        let mine = memberships(&c, "alice@example.com").unwrap();
        assert_eq!((mine.len(), mine[0].0.login.as_str(), mine[0].1), (1, "team@example.com", Role::Send));

        // A role change keeps the row.
        set_member(&c, id, "alice@example.com", Role::Read, 120, "admin@example.com").unwrap();
        assert_eq!(members(&c, id).unwrap()[0].added_at, 110);
        assert_eq!(role_now(&c, id, "alice@example.com").unwrap(), Some(Role::Read));

        // Removal: no member from the first step on; the row until the last.
        assert!(mark_revoking(&c, id, "bob@example.com").unwrap());
        assert_eq!(role_now(&c, id, "bob@example.com").unwrap(), None);
        assert!(memberships(&c, "bob@example.com").unwrap().is_empty());
        assert!(members(&c, id).unwrap().iter().any(|m| m.login == "bob@example.com" && m.revoking));
        forget_revoked(&c, id, "bob@example.com").unwrap();
        assert_eq!(members(&c, id).unwrap().len(), 1);

        // A deleted mailbox has no members that count.
        disable(&c, id, 200).unwrap();
        assert_eq!(role_now(&c, id, "alice@example.com").unwrap(), None);
        assert!(memberships(&c, "alice@example.com").unwrap().is_empty());
        assert!(delete_by_login(&c, "team@example.com").unwrap());
        assert!(all_members(&c).unwrap().is_empty());
        assert!(list(&c).unwrap().is_empty());
    }

    #[test]
    fn readding_a_member_being_removed_keeps_them() {
        let c = db();
        let id = create(&c, "team@example.com", "h1", "Team", b"s", 1, "a").unwrap();
        set_member(&c, id, "alice@example.com", Role::Send, 2, "a").unwrap();
        mark_revoking(&c, id, "alice@example.com").unwrap();
        set_member(&c, id, "alice@example.com", Role::Read, 3, "a").unwrap();
        forget_revoked(&c, id, "alice@example.com").unwrap();
        assert_eq!(role_now(&c, id, "alice@example.com").unwrap(), Some(Role::Read));
    }

    #[test]
    fn at_most_twenty_members() {
        let c = db();
        let id = create(&c, "team@example.com", "h1", "Team", b"s", 1, "a").unwrap();
        for i in 0..MAX_MEMBERS {
            set_member(&c, id, &format!("user{i}@example.com"), Role::Read, 2, "a").unwrap();
        }
        assert!(matches!(set_member(&c, id, "one-more@example.com", Role::Read, 3, "a"), Err(SharedDbError::MemberLimit)));
        // Changing an existing member's role is not adding one.
        set_member(&c, id, "user0@example.com", Role::Send, 3, "a").unwrap();
    }
}
