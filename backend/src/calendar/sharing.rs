//! Sharing Rave's own calendars with other users of this server (#170).
//!
//! The events stay in the owner's per-user database; who may see them is
//! only in the server database (`calendar_shares`, `calendar_share_log`,
//! server V022), as Files shares are. Nothing about a share is copied into a
//! member's database, so deleting the row is the whole revocation and a
//! member's database is never proof of access.
//!
//! Every request that touches a shared calendar goes through [`resolve`]
//! (or the batched [`list_events`], [`search`], [`due_reminders`]):
//!
//! 1. the share is looked up by its id **and** the caller as member, now
//!    (never by an owner or calendar the client names; no cached rights);
//! 2. the owner must be active (not disabled, not being deleted) and have a
//!    database (never created here);
//! 3. the owner's database is opened, `calendars.uid` resolved to the
//!    calendar's id, and every query is limited to that calendar (an event
//!    id from the client is checked to be in it);
//! 4. the role is checked for the operation;
//! 5. writes note who made the change, and `CalendarChanged` goes to the
//!    owner and every member at once ([`changed`]).
//!
//! An MCP agent never reaches a calendar shared with its user
//! ([`db::pool::in_agent_task`]): agents see their user's own calendars only.
//!
//! This module is the only place that opens another user's database for a
//! calendar (`with_user_db(owner…)`).

use std::collections::HashMap;
use std::sync::Arc;

use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::calendar::reminders::DueReminder;
use crate::db;
use crate::db::calendar::{CalendarEvent, CreateEvent, UpdateEvent};
use crate::db::calendar_series::Scope;
use crate::db::server::{ServerDb, with_server_db};
use crate::realtime::events::{EventBus, MailEvent};

/// Members of one calendar.
pub const MAX_MEMBERS: i64 = 20;
/// Calendars shared with one user.
pub const MAX_SHARES_PER_MEMBER: i64 = 50;
/// How long the membership log is kept (seconds).
pub const LOG_KEEP_SECS: i64 = 365 * 86400;
/// A share's last access is written at most this often (seconds).
const TOUCH_EVERY: i64 = 3600;
/// Longest reminder a member can set for every event (four weeks, minutes).
pub const MAX_REMINDER: i64 = 28 * 24 * 60;

/// What a member may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Busy times only (#20): when, never what (`calendar::freebusy`).
    Freebusy,
    Read,
    /// Make, change and delete events (not members, the name, or the calendar).
    Write,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Freebusy => "freebusy",
            Role::Read => "read",
            Role::Write => "write",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "freebusy" => Some(Role::Freebusy),
            "read" => Some(Role::Read),
            "write" => Some(Role::Write),
            _ => None,
        }
    }

    /// The roles an owner can give.
    pub fn offered(self) -> bool {
        matches!(self, Role::Freebusy | Role::Read | Role::Write)
    }

    /// Titles, places and notes may be seen (not free/busy).
    pub fn sees_details(self) -> bool {
        matches!(self, Role::Read | Role::Write)
    }
}

/// One calendar shared with one member.
#[derive(Debug, Clone, PartialEq)]
pub struct Share {
    pub id: String,
    pub owner_hash: String,
    pub owner_login: String,
    pub calendar_uid: String,
    pub member_hash: String,
    pub member_login: String,
    pub role: Role,
    pub member_color: Option<String>,
    pub member_reminder: Option<i64>,
    pub created_at: i64,
    pub created_by: String,
    pub last_access_at: Option<i64>,
}

const COLS: &str = "id, owner_hash, owner_login, calendar_uid, member_hash, member_login, role, member_color, member_reminder, \
    created_at, created_by, last_access_at";

fn share_row(r: &rusqlite::Row) -> rusqlite::Result<Share> {
    let role: String = r.get(6)?;
    Ok(Share {
        id: r.get(0)?,
        owner_hash: r.get(1)?,
        owner_login: r.get(2)?,
        calendar_uid: r.get(3)?,
        member_hash: r.get(4)?,
        member_login: r.get(5)?,
        // The CHECK keeps anything else out.
        role: Role::parse(&role).unwrap_or(Role::Freebusy),
        member_color: r.get(7)?,
        member_reminder: r.get(8)?,
        created_at: r.get(9)?,
        created_by: r.get(10)?,
        last_access_at: r.get(11)?,
    })
}

/// Why a sharing request was refused.
#[derive(Debug, PartialEq)]
pub enum ShareError {
    /// No such calendar (for a member: not shared with them, gone, or its
    /// owner unavailable — all answer alike).
    NotFound,
    /// No such event in the calendar.
    EventNotFound,
    /// The member may only read.
    ReadOnly,
    /// Times, guests and deleting an event with guests are its organizer's.
    NotOrganizer,
    /// Not a login one can share with here (unknown, disabled, being deleted).
    UserNotFound,
    /// Too many logins that could not be shared with, for now.
    LookupLimit,
    SelfShare,
    /// [`MAX_MEMBERS`] reached.
    MemberLimit,
    /// The member has [`MAX_SHARES_PER_MEMBER`] calendars shared with them.
    ShareLimit,
    /// The owner's account is bound to another mail server.
    CustomServer,
    Invalid(String),
    Db(String),
}

impl From<String> for ShareError {
    fn from(e: String) -> Self {
        ShareError::Db(e)
    }
}

impl From<rusqlite::Error> for ShareError {
    fn from(e: rusqlite::Error) -> Self {
        ShareError::Db(e.to_string())
    }
}

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

/// A new share id: 16 random bytes, hex.
pub fn new_id() -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Whether `id` can be one ([`new_id`]'s shape): anything else is refused
/// before a database is asked.
pub fn id_shape_ok(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A member's id for an event of a shared calendar: `share:<share>:<event>`.
pub fn event_id(share: &str, event: &str) -> String {
    format!("share:{share}:{event}")
}

/// The share and the owner's event id of a member's event id.
pub fn parse_event_id(id: &str) -> Option<(&str, &str)> {
    let (share, event) = id.strip_prefix("share:")?.split_once(':')?;
    (id_shape_ok(share) && !event.is_empty() && !event.contains(':')).then_some((share, event))
}

/// The quick-list key of a calendar shared with the user.
pub fn quick_key(share: &str) -> String {
    format!("share:{share}")
}

// ---------------------------------------------------------------------------
// The server database
// ---------------------------------------------------------------------------

/// What [`add`] did.
#[derive(Debug, PartialEq)]
pub enum Added {
    New(Share),
    /// Already a member: the share there is (the role unchanged).
    Exists(Share),
    MemberLimit,
    ShareLimit,
}

/// Share a calendar with a member (once per calendar and member), within
/// [`MAX_MEMBERS`] and [`MAX_SHARES_PER_MEMBER`]; logged.
pub fn add(conn: &Connection, s: &Share) -> Result<Added, String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    if let Some(old) = tx
        .query_row(
            &format!("SELECT {COLS} FROM calendar_shares WHERE owner_hash = ?1 AND calendar_uid = ?2 AND member_hash = ?3"),
            params![s.owner_hash, s.calendar_uid, s.member_hash],
            share_row,
        )
        .optional()
        .map_err(sql)?
    {
        return Ok(Added::Exists(old));
    }
    let members: i64 = tx
        .query_row("SELECT COUNT(*) FROM calendar_shares WHERE owner_hash = ?1 AND calendar_uid = ?2", params![s.owner_hash, s.calendar_uid], |r| r.get(0))
        .map_err(sql)?;
    if members >= MAX_MEMBERS {
        return Ok(Added::MemberLimit);
    }
    let theirs: i64 = tx.query_row("SELECT COUNT(*) FROM calendar_shares WHERE member_hash = ?1", [&s.member_hash], |r| r.get(0)).map_err(sql)?;
    if theirs >= MAX_SHARES_PER_MEMBER {
        return Ok(Added::ShareLimit);
    }
    tx.execute(
        &format!("INSERT INTO calendar_shares ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL)"),
        params![
            s.id,
            s.owner_hash,
            s.owner_login,
            s.calendar_uid,
            s.member_hash,
            s.member_login,
            s.role.as_str(),
            s.member_color,
            s.member_reminder,
            s.created_at,
            s.created_by
        ],
    )
    .map_err(sql)?;
    log(&tx, &s.owner_hash, &s.calendar_uid, &s.created_by, "added", Some(&format!("member={} role={}", s.member_login, s.role.as_str())), s.created_at);
    tx.commit().map_err(sql)?;
    Ok(Added::New(s.clone()))
}

/// The members of one of the owner's calendars, oldest first.
pub fn members_of(conn: &Connection, owner_hash: &str, calendar_uid: &str) -> Result<Vec<Share>, String> {
    let mut st = conn
        .prepare(&format!("SELECT {COLS} FROM calendar_shares WHERE owner_hash = ?1 AND calendar_uid = ?2 ORDER BY created_at, id"))
        .map_err(sql)?;
    let rows = st.query_map(params![owner_hash, calendar_uid], share_row).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// Every share the owner made.
pub fn shares_of_owner(conn: &Connection, owner_hash: &str) -> Result<Vec<Share>, String> {
    let mut st = conn.prepare(&format!("SELECT {COLS} FROM calendar_shares WHERE owner_hash = ?1 ORDER BY created_at, id")).map_err(sql)?;
    let rows = st.query_map([owner_hash], share_row).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// Every calendar shared with the member, oldest first.
pub fn shares_for(conn: &Connection, member_hash: &str) -> Result<Vec<Share>, String> {
    let mut st = conn.prepare(&format!("SELECT {COLS} FROM calendar_shares WHERE member_hash = ?1 ORDER BY created_at, id")).map_err(sql)?;
    let rows = st.query_map([member_hash], share_row).map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// A share by id, only for its member.
pub fn share_for_member(conn: &Connection, id: &str, member_hash: &str) -> Result<Option<Share>, String> {
    conn.query_row(&format!("SELECT {COLS} FROM calendar_shares WHERE id = ?1 AND member_hash = ?2"), params![id, member_hash], share_row)
        .optional()
        .map_err(sql)
}

/// A share by id, only for its owner and calendar.
pub fn share_of_owner(conn: &Connection, id: &str, owner_hash: &str, calendar_uid: &str) -> Result<Option<Share>, String> {
    conn.query_row(
        &format!("SELECT {COLS} FROM calendar_shares WHERE id = ?1 AND owner_hash = ?2 AND calendar_uid = ?3"),
        params![id, owner_hash, calendar_uid],
        share_row,
    )
    .optional()
    .map_err(sql)
}

/// The owner gives a member another role; logged. The share as it was.
pub fn set_role(conn: &Connection, owner_hash: &str, calendar_uid: &str, id: &str, role: Role, actor: &str, now: i64) -> Result<Option<Share>, String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    let Some(old) = share_of_owner(&tx, id, owner_hash, calendar_uid)? else { return Ok(None) };
    if old.role != role {
        tx.execute("UPDATE calendar_shares SET role = ?2 WHERE id = ?1", params![id, role.as_str()]).map_err(sql)?;
        log(&tx, owner_hash, calendar_uid, actor, "role_changed", Some(&format!("member={} from={} to={}", old.member_login, old.role.as_str(), role.as_str())), now);
    }
    tx.commit().map_err(sql)?;
    Ok(Some(old))
}

/// The owner removes a member; logged. The share, when it was there.
pub fn remove_member(conn: &Connection, owner_hash: &str, calendar_uid: &str, id: &str, actor: &str, now: i64) -> Result<Option<Share>, String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    let Some(old) = share_of_owner(&tx, id, owner_hash, calendar_uid)? else { return Ok(None) };
    tx.execute("DELETE FROM calendar_shares WHERE id = ?1", [id]).map_err(sql)?;
    log(&tx, owner_hash, calendar_uid, actor, "removed", Some(&format!("member={}", old.member_login)), now);
    tx.commit().map_err(sql)?;
    Ok(Some(old))
}

/// The member takes a calendar off their list; logged for its owner.
pub fn leave(conn: &Connection, id: &str, member_hash: &str, now: i64) -> Result<Option<Share>, String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    let Some(old) = share_for_member(&tx, id, member_hash)? else { return Ok(None) };
    tx.execute("DELETE FROM calendar_shares WHERE id = ?1", [id]).map_err(sql)?;
    log(&tx, &old.owner_hash, &old.calendar_uid, &old.member_login, "left", None, now);
    tx.commit().map_err(sql)?;
    Ok(Some(old))
}

/// The member's own colour and reminders for a calendar shared with them
/// (`None`: unchanged; `Some(None)`: back to as it is).
pub fn set_view(conn: &Connection, id: &str, member_hash: &str, color: Option<Option<String>>, reminder: Option<Option<i64>>) -> Result<Option<Share>, String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    if share_for_member(&tx, id, member_hash)?.is_none() {
        return Ok(None);
    }
    if let Some(c) = color {
        tx.execute("UPDATE calendar_shares SET member_color = ?2 WHERE id = ?1", params![id, c]).map_err(sql)?;
    }
    if let Some(r) = reminder {
        tx.execute("UPDATE calendar_shares SET member_reminder = ?2 WHERE id = ?1", params![id, r]).map_err(sql)?;
    }
    let s = share_for_member(&tx, id, member_hash)?;
    tx.commit().map_err(sql)?;
    Ok(s)
}

/// The owner deletes a calendar: its members go first; logged. The shares
/// that went.
pub fn remove_calendar(conn: &Connection, owner_hash: &str, calendar_uid: &str, actor: &str, now: i64) -> Result<Vec<Share>, String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    let gone = members_of(&tx, owner_hash, calendar_uid)?;
    if !gone.is_empty() {
        tx.execute("DELETE FROM calendar_shares WHERE owner_hash = ?1 AND calendar_uid = ?2", params![owner_hash, calendar_uid]).map_err(sql)?;
        log(&tx, owner_hash, calendar_uid, actor, "calendar_deleted", Some(&format!("members={}", gone.len())), now);
    }
    tx.commit().map_err(sql)?;
    Ok(gone)
}

/// Last access by its member, written at most every [`TOUCH_EVERY`].
pub fn touch(conn: &Connection, id: &str, now: i64) -> Result<(), String> {
    conn.execute(
        "UPDATE calendar_shares SET last_access_at = ?2 WHERE id = ?1 AND (last_access_at IS NULL OR last_access_at <= ?3)",
        params![id, now, now - TOUCH_EVERY],
    )
    .map(|_| ())
    .map_err(sql)
}

/// One entry of a calendar's membership log.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LogEntry {
    pub at: i64,
    pub actor: String,
    pub event: String,
    pub detail: Option<String>,
}

/// Writes one entry of the owner's membership log (and drops entries older
/// than [`LOG_KEEP_SECS`] of that owner).
pub fn log(conn: &Connection, owner_hash: &str, calendar_uid: &str, actor: &str, event: &str, detail: Option<&str>, now: i64) {
    let r = conn
        .execute(
            "INSERT INTO calendar_share_log (at, owner_hash, calendar_uid, actor_login, event, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now, owner_hash, calendar_uid, actor, event, detail],
        )
        .and_then(|_| conn.execute("DELETE FROM calendar_share_log WHERE owner_hash = ?1 AND at < ?2", params![owner_hash, now - LOG_KEEP_SECS]));
    if let Err(e) = r {
        tracing::warn!(error = %e, "Calendar sharing: could not write the membership log");
    }
}

/// A calendar's membership log, newest first.
pub fn log_of(conn: &Connection, owner_hash: &str, calendar_uid: &str, limit: usize) -> Result<Vec<LogEntry>, String> {
    let mut st = conn
        .prepare("SELECT at, actor_login, event, detail FROM calendar_share_log WHERE owner_hash = ?1 AND calendar_uid = ?2 ORDER BY at DESC, id DESC LIMIT ?3")
        .map_err(sql)?;
    let rows = st
        .query_map(params![owner_hash, calendar_uid, limit as i64], |r| Ok(LogEntry { at: r.get(0)?, actor: r.get(1)?, event: r.get(2)?, detail: r.get(3)? }))
        .map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// Someone a calendar can be shared with: a login Rave knows (any
/// spelling), not disabled or being deleted. Their `(user_hash, login)`.
/// Accounts on another mail server may be members (calendars need no mail).
pub fn member_candidate(conn: &Connection, login: &str) -> Result<Option<(String, String)>, String> {
    conn.query_row(
        "SELECT user_hash, login FROM users
         WHERE rave_lower(login) = rave_lower(?1) AND disabled_at IS NULL AND deletion_pending_at IS NULL
         ORDER BY last_login_at DESC LIMIT 1",
        [login.trim()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(sql)
}

/// The user's data was deleted (`users::shutdown::delete_user_data`): the
/// calendars they shared go for their members (P5 may hand a calendar to a
/// member first), and the calendars shared with them leave their owners'
/// lists (logged there). Never on a sign-out, reset or disable. The shares
/// the user had made (their members are told).
pub fn forget_user(conn: &Connection, user_hash: &str, now: i64) -> Result<Vec<Share>, String> {
    let tx = db::write_tx(conn).map_err(sql)?;
    for s in shares_for(&tx, user_hash)? {
        log(&tx, &s.owner_hash, &s.calendar_uid, &s.member_login, "user_deleted", Some(&format!("member={}", s.member_login)), now);
    }
    let owned = shares_of_owner(&tx, user_hash)?;
    tx.execute("DELETE FROM calendar_shares WHERE owner_hash = ?1 OR member_hash = ?1", [user_hash]).map_err(sql)?;
    tx.execute("DELETE FROM calendar_share_log WHERE owner_hash = ?1", [user_hash]).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(owned)
}

/// The data directory `from` became `to` (LOGIN_CASE): the rows follow.
pub fn move_user(conn: &Connection, from: &str, to: &str) -> Result<(), String> {
    for q in [
        "UPDATE calendar_shares SET owner_hash = ?2 WHERE owner_hash = ?1",
        "UPDATE calendar_shares SET member_hash = ?2 WHERE member_hash = ?1",
        "UPDATE calendar_share_log SET owner_hash = ?2 WHERE owner_hash = ?1",
    ] {
        conn.execute(q, params![from, to]).map_err(sql)?;
    }
    Ok(())
}

/// A member's memberships, for their export's manifest (never the events:
/// those are the owner's data).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Membership {
    pub owner: String,
    pub calendar_uid: String,
    pub role: Role,
}

pub fn memberships(conn: &Connection, member_hash: &str) -> Result<Vec<Membership>, String> {
    Ok(shares_for(conn, member_hash)?
        .into_iter()
        .map(|s| Membership { owner: s.owner_login, calendar_uid: s.calendar_uid, role: s.role })
        .collect())
}

// ---------------------------------------------------------------------------
// Reaching the owner's calendar
// ---------------------------------------------------------------------------

/// What sharing needs: the server database and the users' databases.
#[derive(Clone)]
pub struct Env {
    pub server_db: Arc<ServerDb>,
    pub pool: Arc<db::pool::DbPoolManager>,
}

impl Env {
    pub fn of(s: &crate::routes::AppServices) -> Env {
        Env { server_db: s.server_db.clone(), pool: s.db_pool_manager.clone() }
    }
}

async fn server<T: Send + 'static>(env: &Env, f: impl FnOnce(&Connection) -> Result<T, String> + Send + 'static) -> Result<T, ShareError> {
    with_server_db(&env.server_db, f).await.map_err(ShareError::Db)
}

/// Whether the owner's calendars can be reached: active (not disabled, not
/// being deleted) and with a database (never made here).
pub(crate) async fn owner_usable(env: &Env, owner_hash: &str) -> bool {
    if env.pool.gate().is_deleted(owner_hash) || !env.pool.has_user_db(owner_hash) {
        return false;
    }
    let owner = owner_hash.to_string();
    server(env, move |c| crate::files::sharing::owner_active(c, &owner)).await.unwrap_or(false)
}

/// A calendar shared with the caller, reached: the share as it is now and
/// the calendar in the owner's database.
#[derive(Debug, Clone)]
pub struct Shared {
    pub share: Share,
    /// `calendars.id` in the owner's database: every query is limited to it.
    pub calendar_id: i64,
    /// The owner's name for it ('' for an unnamed default).
    pub name: String,
    pub calendar_color: String,
    /// The owner's display name (their default identity's), else the login.
    pub owner_name: String,
    /// Who may organize its events now (the owner, its `write` members).
    pub organizers: Organizers,
}

/// Colour of a free/busy calendar the member did not colour themselves (the
/// owner's colour is not shown to them).
const FREEBUSY_COLOR: &str = "blue";

impl Shared {
    /// The colour the member sees it in (their own, else the calendar's;
    /// a free/busy member never sees the owner's).
    pub fn color(&self) -> String {
        match &self.share.member_color {
            Some(c) => c.clone(),
            None if self.share.role.sees_details() => self.calendar_color.clone(),
            None => FREEBUSY_COLOR.to_string(),
        }
    }

    /// The owner's name for it as the member sees it: nothing for free/busy
    /// (the app calls it the owner's availability).
    pub fn shown_name(&self) -> String {
        if self.share.role.sees_details() { self.name.clone() } else { String::new() }
    }
}

/// How an event of a shared calendar looks to a member (`CalendarEvent.shared`).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SharedInfo {
    pub share: String,
    /// The owner's login and display name.
    pub owner: String,
    pub owner_name: String,
    pub role: Role,
    /// The member may change it.
    pub can_edit: bool,
    /// Times, guests and deleting are its organizer's (an event with guests
    /// someone else made): only the title, place and notes can change.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub times_locked: bool,
    /// Who organizes it (a login), for an event with guests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organizer: Option<String>,
    /// The member made it, so organizes it once it has guests: Rave mails
    /// them from the member's own account (`calendar::scheduling::shared`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mails_guests: bool,
}

/// The guests of an event (its attendees' addresses).
fn guests(attendees: &str) -> Vec<String> {
    let mut v: Vec<String> = serde_json::from_str::<Vec<String>>(attendees)
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.trim().to_lowercase())
        .filter(|a| a.contains('@'))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Who may organize the events of one calendar: its owner and the members
/// who may change it now (`write`). A meeting made by someone no longer
/// among them (a member removed, lowered to read, gone) is the owner's.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Organizers {
    /// The owner's login.
    pub owner: String,
    /// The logins of the calendar's current `write` members.
    pub members: Vec<String>,
}

impl Organizers {
    /// Only the owner (a calendar shared with nobody who may write).
    pub fn owner_only(owner: &str) -> Organizers {
        Organizers { owner: owner.to_string(), members: Vec::new() }
    }

    /// Who organizes an event made by `created_by` (through Rave): that
    /// login while it is the owner or a current `write` member, else the owner.
    pub fn organizer(&self, created_by: Option<&str>) -> String {
        match created_by.map(str::trim).filter(|c| !c.is_empty()) {
            Some(by) if by.eq_ignore_ascii_case(&self.owner) || self.members.iter().any(|m| m.eq_ignore_ascii_case(by)) => by.to_string(),
            _ => self.owner.clone(),
        }
    }
}

/// The current `write` members of each of an owner's calendars (by
/// calendar UID), from the server database.
pub fn writers_in(conn: &Connection, owner_hash: &str) -> Result<HashMap<String, Vec<String>>, String> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for s in shares_of_owner(conn, owner_hash)? {
        if s.role == Role::Write {
            out.entry(s.calendar_uid).or_default().push(s.member_login);
        }
    }
    Ok(out)
}

/// [`writers_in`] through the environment.
pub async fn writers_of(env: &Env, owner_hash: &str) -> Result<HashMap<String, Vec<String>>, ShareError> {
    let owner = owner_hash.to_string();
    server(env, move |c| writers_in(c, &owner)).await
}

/// The organizers of the owner's calendar with this `calendars.id` (read
/// from the owner's database `conn`), given [`writers_of`].
pub fn organizers_of_calendar(conn: &Connection, calendar_id: Option<i64>, owner_login: &str, writers: &HashMap<String, Vec<String>>) -> Organizers {
    let uid: Option<String> = calendar_id.and_then(|id| conn.query_row("SELECT uid FROM calendars WHERE id = ?1", [id], |r| r.get(0)).optional().ok().flatten());
    Organizers { owner: owner_login.to_string(), members: uid.and_then(|u| writers.get(&u).cloned()).unwrap_or_default() }
}

/// Who organizes an event with guests in a calendar: who made it through
/// Rave while they may still change the calendar, else the calendar's
/// owner ([`Organizers::organizer`]). `None` without guests.
pub fn organizer_of(e: &CalendarEvent, who: &Organizers) -> Option<String> {
    if guests(&e.attendees).is_empty() {
        return None;
    }
    Some(who.organizer(e.created_by.as_deref()))
}

fn same_time(a: &str, b: &str) -> bool {
    match (db::calendar::parse_stored_time(a), db::calendar::parse_stored_time(b)) {
        (Some((x, _)), Some((y, _))) => x == y,
        _ => a == b,
    }
}

/// Refuses a change to an event with guests by someone other than its
/// organizer when it moves the times, changes the guests or the repetition
/// (`change` `None`: deleting it, or moving it out of the calendar). Every
/// writer is held to it, the owner too, except that the owner may always
/// delete an event of their calendar or move it out.
pub fn check_organizer(current: &CalendarEvent, change: Option<&UpdateEvent>, actor: &str, who: &Organizers) -> Result<(), ShareError> {
    let Some(organizer) = organizer_of(current, who) else { return Ok(()) };
    if organizer.eq_ignore_ascii_case(actor) {
        return Ok(());
    }
    // The owner may always take an event out of their own calendar.
    if change.is_none() && who.owner.eq_ignore_ascii_case(actor) {
        return Ok(());
    }
    let Some(ch) = change else { return Err(ShareError::NotOrganizer) };
    let moved = ch.start_time.as_deref().is_some_and(|t| !same_time(t, &current.start_time))
        || ch.end_time.as_deref().is_some_and(|t| !same_time(t, &current.end_time))
        || ch.all_day.is_some_and(|a| a != current.all_day)
        || ch.attendees.as_deref().is_some_and(|a| guests(a) != guests(&current.attendees))
        || ch.recurrence_rule.as_deref().is_some_and(|r| !db::calendar_series::same_rule(r, current.recurrence_rule.as_deref().unwrap_or("")));
    if moved { Err(ShareError::NotOrganizer) } else { Ok(()) }
}

impl Shared {
    fn info(&self, e: &CalendarEvent) -> SharedInfo {
        let organizer = organizer_of(e, &self.organizers);
        let can_edit = self.share.role == Role::Write;
        SharedInfo {
            share: self.share.id.clone(),
            owner: self.share.owner_login.clone(),
            owner_name: self.owner_name.clone(),
            role: self.share.role,
            can_edit,
            times_locked: can_edit && organizer.as_deref().is_some_and(|o| !o.eq_ignore_ascii_case(&self.share.member_login)),
            organizer,
            mails_guests: can_edit && self.organizers.organizer(e.created_by.as_deref()).eq_ignore_ascii_case(&self.share.member_login),
        }
    }

    /// A busy block of a free/busy calendar as the member sees it. Built
    /// field by field from the block's times (never from an owner's event),
    /// so nothing else can come along: no title, notes, place, guests,
    /// organizer, colour, UID, event id, zone, rule or change times. Its id
    /// (`share:<share>:busy-<hash of the times>`) names no event: reading,
    /// changing or deleting it answers as for any event the member cannot
    /// reach. The app shows it as *Busy* / *Tentative*.
    fn busy_event(&self, p: &crate::calendar::freebusy::Period) -> CalendarEvent {
        use sha2::{Digest, Sha256};
        let (start, end) = match p.days {
            Some((first, after)) => {
                let last = after.pred_opt().unwrap_or(first).max(first);
                (format!("{}T00:00:00", first.format("%Y-%m-%d")), format!("{}T23:59:59", last.format("%Y-%m-%d")))
            }
            None => (p.start.format("%Y-%m-%dT%H:%M:%SZ").to_string(), p.end.format("%Y-%m-%dT%H:%M:%SZ").to_string()),
        };
        let tentative = p.kind == crate::calendar::freebusy::Kind::Tentative;
        let mut h = Sha256::new();
        h.update(format!("{}|{start}|{end}|{tentative}", self.share.id).as_bytes());
        let hash: String = h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
        CalendarEvent {
            id: event_id(&self.share.id, &format!("busy-{hash}")),
            title: String::new(),
            description: String::new(),
            location: String::new(),
            start_time: start,
            end_time: end,
            all_day: p.days.is_some(),
            recurrence_rule: None,
            attendees: "[]".to_string(),
            organizer: String::new(),
            status: if tentative { "tentative" } else { "confirmed" }.to_string(),
            source: "shared-freebusy".to_string(),
            source_uid: None,
            source_message_uid: None,
            source_message_folder: None,
            meeting_url: None,
            color: self.share.member_color.clone(),
            reminder_minutes: None,
            time_zone: None,
            created_at: String::new(),
            updated_at: String::new(),
            series_id: None,
            recurrence_id: None,
            guest_copy: false,
            exdates: None,
            my_response: None,
            calendar_id: None,
            uid: None,
            calendars: vec![quick_key(&self.share.id)],
            guests: Vec::new(),
            created_by: None,
            updated_by: None,
            shared: Some(SharedInfo {
                share: self.share.id.clone(),
                owner: self.share.owner_login.clone(),
                owner_name: self.owner_name.clone(),
                role: Role::Freebusy,
                can_edit: false,
                times_locked: false,
                organizer: None,
                mails_guests: false,
            }),
        }
    }

    /// An owner's event as the member sees it: the member's ids, colour and
    /// reminder, nothing pointing into the owner's mailbox.
    fn project(&self, mut e: CalendarEvent) -> CalendarEvent {
        let info = self.info(&e);
        e.id = event_id(&self.share.id, &e.id);
        e.series_id = e.series_id.map(|s| event_id(&self.share.id, &s));
        e.source_message_uid = None;
        e.source_message_folder = None;
        e.source = if info.can_edit { "shared" } else { "shared-readonly" }.to_string();
        e.color = Some(self.color());
        e.reminder_minutes = match self.share.member_reminder {
            None => e.reminder_minutes,
            Some(n) if n < 0 => None,
            Some(n) => Some(n),
        };
        e.calendar_id = None;
        e.calendars = vec![quick_key(&self.share.id)];
        e.shared = Some(info);
        e
    }
}

/// One owner's calendars as their shares name them, read in one go from the
/// owner's database: each share reached, or `None` (its calendar gone).
async fn open_owner(env: &Env, owner_hash: &str, shares: Vec<Share>) -> Result<Vec<(Share, Option<Shared>)>, ShareError> {
    let writers = writers_of(env, owner_hash).await?;
    let uids: Vec<String> = shares.iter().map(|s| s.calendar_uid.clone()).collect();
    let (cals, owner_name) = db::pool::with_user_db(&env.pool, owner_hash, move |c| {
        let mut out = HashMap::new();
        for uid in uids {
            let found: Option<(i64, String, String)> = c
                .query_row("SELECT id, name, color FROM calendars WHERE uid = ?1", [&uid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()
                .map_err(sql)?;
            if let Some(f) = found {
                out.insert(uid, f);
            }
        }
        let name: Option<String> = c
            .query_row("SELECT display_name FROM identities WHERE account_id IS NULL ORDER BY is_default DESC, id LIMIT 1", [], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        Ok((out, name.filter(|n| !n.trim().is_empty())))
    })
    .await?;
    Ok(shares
        .into_iter()
        .map(|s| {
            let shared = cals.get(&s.calendar_uid).map(|(id, name, color)| Shared {
                calendar_id: *id,
                name: name.clone(),
                calendar_color: color.clone(),
                owner_name: owner_name.clone().unwrap_or_else(|| s.owner_login.clone()),
                organizers: Organizers { owner: s.owner_login.clone(), members: writers.get(&s.calendar_uid).cloned().unwrap_or_default() },
                share: s.clone(),
            });
            (s, shared)
        })
        .collect())
}

/// The caller's share `share_id`, reached ([`ShareError::NotFound`] when it
/// is not theirs, the calendar is gone or its owner is unavailable).
pub async fn resolve(env: &Env, member_hash: &str, share_id: &str) -> Result<Shared, ShareError> {
    if db::pool::in_agent_task() || !id_shape_ok(share_id) {
        return Err(ShareError::NotFound);
    }
    let (id, me) = (share_id.to_string(), member_hash.to_string());
    let share = server(env, move |c| share_for_member(c, &id, &me)).await?.ok_or(ShareError::NotFound)?;
    if !owner_usable(env, &share.owner_hash).await {
        return Err(ShareError::NotFound);
    }
    let owner = share.owner_hash.clone();
    open_owner(env, &owner, vec![share]).await?.pop().and_then(|(_, s)| s).ok_or(ShareError::NotFound)
}

/// Every calendar shared with the member, reached per owner (one read of
/// each owner's database): those reached, and those whose owner is
/// unavailable. Shares whose calendar is gone are left out. Nothing for an
/// agent.
async fn reach_all(env: &Env, member_hash: &str, details_only: bool) -> Result<(Vec<Shared>, Vec<Share>), ShareError> {
    if db::pool::in_agent_task() {
        return Ok((Vec::new(), Vec::new()));
    }
    let me = member_hash.to_string();
    let shares = server(env, move |c| shares_for(c, &me)).await?;
    let mut by_owner: HashMap<String, Vec<Share>> = HashMap::new();
    for s in shares.into_iter().filter(|s| !details_only || s.role.sees_details()) {
        by_owner.entry(s.owner_hash.clone()).or_default().push(s);
    }
    let (mut reached, mut unavailable) = (Vec::new(), Vec::new());
    for (owner, shares) in by_owner {
        if !owner_usable(env, &owner).await {
            unavailable.extend(shares);
            continue;
        }
        match open_owner(env, &owner, shares).await {
            Ok(found) => reached.extend(found.into_iter().filter_map(|(_, s)| s)),
            Err(e) => tracing::warn!(error = ?e, "Calendar sharing: an owner's calendars could not be read"),
        }
    }
    Ok((reached, unavailable))
}

/// Runs `f` on the owner's database for one reached share.
async fn on_owner<T: Send + 'static>(
    env: &Env,
    s: &Shared,
    f: impl FnOnce(&Connection) -> Result<Result<T, ShareError>, String> + Send + 'static,
) -> Result<T, ShareError> {
    db::pool::with_user_db(&env.pool, &s.share.owner_hash, f).await.map_err(ShareError::Db)?
}

/// A calendar shared with the caller, for the CalDAV server
/// (`crate::caldav_server`): the share is read again now (member, owner
/// usable, calendar there; never cached, so a removed member or a lowered
/// role counts at the next request) and `f` runs on the owner's database
/// with the calendar as reached. Free/busy shares are not served there.
/// `f` must limit itself to `Shared::calendar_id`. The only way the DAV
/// server reaches another user's database.
pub async fn on_shared_calendar<T: Send + 'static>(
    env: &Env,
    member_hash: &str,
    share_id: &str,
    f: impl FnOnce(&Connection, &Shared) -> Result<T, String> + Send + 'static,
) -> Result<(Shared, T), ShareError> {
    let s = resolve(env, member_hash, share_id).await?;
    if !s.share.role.sees_details() {
        return Err(ShareError::NotFound);
    }
    let shared = s.clone();
    let out = on_owner(env, &s, move |c| f(c, &shared).map(Ok)).await?;
    Ok((s, out))
}

/// The calendars shared with the member that the CalDAV server lists
/// (read and write shares of available owners), oldest first.
pub async fn shared_for_dav(env: &Env, member_hash: &str) -> Result<Vec<Shared>, ShareError> {
    let (mut reached, _) = reach_all(env, member_hash, true).await?;
    reached.sort_by(|a, b| a.share.created_at.cmp(&b.share.created_at).then_with(|| a.share.id.cmp(&b.share.id)));
    Ok(reached)
}

/// Busy time of a calendar shared with the member (any role: free/busy is
/// the least a share gives), for CalDAV's free-busy-query and the schedule
/// outbox. Only [`freebusy::Period`]s leave the owner's database.
///
/// [`freebusy::Period`]: crate::calendar::freebusy::Period
pub async fn busy_of_share(
    env: &Env,
    member_hash: &str,
    share_id: &str,
    from: chrono::DateTime<chrono::Utc>,
    to: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<crate::calendar::freebusy::Period>, ShareError> {
    let s = resolve(env, member_hash, share_id).await?;
    let cal = s.calendar_id;
    on_owner(env, &s, move |c| crate::calendar::freebusy::busy_in(c, &[cal], from, to).map(Ok)).await
}

/// Busy time of `owner_login` as the member may see it: every calendar that
/// login shares with the member (any role), merged. `None` when they share
/// nothing with the member (or are unavailable): answered as an unknown
/// address, so no one learns who has an account here.
pub async fn busy_of_owner(
    env: &Env,
    member_hash: &str,
    owner_login: &str,
    from: chrono::DateTime<chrono::Utc>,
    to: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Vec<crate::calendar::freebusy::Period>>, ShareError> {
    if db::pool::in_agent_task() {
        return Ok(None);
    }
    let me = member_hash.to_string();
    let theirs: Vec<Share> = server(env, move |c| shares_for(c, &me))
        .await?
        .into_iter()
        .filter(|s| s.owner_login.trim().eq_ignore_ascii_case(owner_login.trim()))
        .collect();
    let mut all = Vec::new();
    let mut reached = false;
    for s in theirs {
        match busy_of_share(env, member_hash, &s.id, from, to).await {
            Ok(p) => {
                reached = true;
                all.extend(p);
            }
            Err(ShareError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(reached.then(|| crate::calendar::freebusy::merge(all)))
}

// ---------------------------------------------------------------------------
// What a member sees and does
// ---------------------------------------------------------------------------

/// A calendar shared with the user, as `GET /api/calendar/calendars` lists it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SharedCalendar {
    pub share: String,
    pub owner_login: String,
    pub owner_name: String,
    /// The owner's name for it ('' for their unnamed default).
    pub name: String,
    /// The colour the member sees it in (their own, else the calendar's).
    pub color: String,
    /// The member's own colour, when they chose one.
    pub member_color: Option<String>,
    pub role: Role,
    /// The member's reminders: `None` as each event says, -1 off, n minutes.
    pub reminder: Option<i64>,
    /// False while the owner is disabled or being deleted: no events.
    pub available: bool,
}

/// The calendars shared with the member (available or not).
pub async fn shared_with_me(env: &Env, member_hash: &str) -> Result<Vec<SharedCalendar>, ShareError> {
    let (reached, unavailable) = reach_all(env, member_hash, false).await?;
    let mut out: Vec<(i64, SharedCalendar)> = Vec::new();
    for s in &reached {
        out.push((
            s.share.created_at,
            SharedCalendar {
                share: s.share.id.clone(),
                owner_login: s.share.owner_login.clone(),
                owner_name: s.owner_name.clone(),
                name: s.shown_name(),
                color: s.color(),
                member_color: s.share.member_color.clone(),
                role: s.share.role,
                reminder: s.share.member_reminder,
                available: true,
            },
        ));
    }
    for s in unavailable {
        out.push((
            s.created_at,
            SharedCalendar {
                share: s.id.clone(),
                owner_login: s.owner_login.clone(),
                owner_name: s.owner_login.clone(),
                name: String::new(),
                color: s.member_color.clone().unwrap_or_else(|| "blue".to_string()),
                member_color: s.member_color.clone(),
                role: s.role,
                reminder: s.member_reminder,
                available: false,
            },
        ));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.share.cmp(&b.1.share)));
    let ids: Vec<String> = reached.iter().map(|s| s.share.id.clone()).collect();
    let now = chrono::Utc::now().timestamp();
    let _ = server(env, move |c| {
        for id in ids {
            touch(c, &id, now)?;
        }
        Ok(())
    })
    .await;
    Ok(out.into_iter().map(|(_, c)| c).collect())
}

/// The listing's range as instants (a day wider either side: the bounds
/// are the browser's local times).
fn list_range(start: &str, end: &str) -> Option<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)> {
    let read = |t: &str| crate::mcp::free_time::parse_time(t, chrono_tz::UTC);
    let (from, to) = (read(start)? - chrono::Duration::days(1), read(end)? + chrono::Duration::days(1));
    crate::calendar::freebusy::clamp_range(from, to)
}

/// Events of the calendars shared with the member in a time range (one read
/// of each owner's database, limited to the shared calendars). Free/busy
/// calendars give busy blocks only ([`Shared::busy_event`]).
pub async fn list_events(env: &Env, member_hash: &str, start: &str, end: &str) -> Result<Vec<CalendarEvent>, ShareError> {
    let (reached, _) = reach_all(env, member_hash, false).await?;
    let mut by_owner: HashMap<String, Vec<Shared>> = HashMap::new();
    for s in reached {
        by_owner.entry(s.share.owner_hash.clone()).or_default().push(s);
    }
    let range = list_range(start, end);
    let mut out = Vec::new();
    for (owner, shares) in by_owner {
        let (start, end) = (start.to_string(), end.to_string());
        let found = db::pool::with_user_db(&env.pool, &owner, move |c| {
            let (detailed, busy): (Vec<Shared>, Vec<Shared>) = shares.into_iter().partition(|s| s.share.role.sees_details());
            let mut out = Vec::new();
            if !detailed.is_empty() {
                let ids: Vec<i64> = detailed.iter().map(|s| s.calendar_id).collect();
                let events = db::calendar::list_events_in(c, &start, &end, Some(&ids))?;
                out.extend(events.into_iter().filter_map(|e| {
                    let s = detailed.iter().find(|s| Some(s.calendar_id) == e.calendar_id)?;
                    Some(s.project(e))
                }));
            }
            if let Some((from, to)) = range {
                for s in &busy {
                    for p in crate::calendar::freebusy::busy_in(c, &[s.calendar_id], from, to)? {
                        out.push(s.busy_event(&p));
                    }
                }
            }
            Ok(out)
        })
        .await;
        match found {
            Ok(events) => out.extend(events),
            Err(e) => tracing::warn!(error = %e, "Calendar sharing: a shared calendar's events could not be read"),
        }
    }
    Ok(out)
}

/// Events of the calendars shared with the member with every word of `q`
/// (not free/busy shares).
pub async fn search(env: &Env, member_hash: &str, q: &str, limit: usize) -> Result<Vec<CalendarEvent>, ShareError> {
    let (reached, _) = reach_all(env, member_hash, true).await?;
    let mut by_owner: HashMap<String, Vec<Shared>> = HashMap::new();
    for s in reached {
        by_owner.entry(s.share.owner_hash.clone()).or_default().push(s);
    }
    let mut out = Vec::new();
    for (owner, shares) in by_owner {
        let q = q.to_string();
        let found = db::pool::with_user_db(&env.pool, &owner, move |c| {
            let ids: Vec<i64> = shares.iter().map(|s| s.calendar_id).collect();
            let events = db::calendar::search_events_in(c, &q, limit, Some(&ids))?;
            Ok(events
                .into_iter()
                .filter_map(|e| {
                    let s = shares.iter().find(|s| Some(s.calendar_id) == e.calendar_id)?;
                    Some(s.project(e))
                })
                .collect::<Vec<_>>())
        })
        .await;
        match found {
            Ok(events) => out.extend(events),
            Err(e) => tracing::warn!(error = %e, "Calendar sharing: a shared calendar could not be searched"),
        }
    }
    Ok(out)
}

/// Reminders of the calendars shared with the member firing in `(from, to]`,
/// by the member's own choice per calendar (as each event says, off, or the
/// same for every timed event). Read every minute, so a removed member gets
/// none after.
pub async fn due_reminders(env: &Env, member_hash: &str, from: i64, to: i64) -> Vec<DueReminder> {
    let Ok((reached, _)) = reach_all(env, member_hash, true).await else { return Vec::new() };
    let mut by_owner: HashMap<String, Vec<Shared>> = HashMap::new();
    for s in reached.into_iter().filter(|s| s.share.member_reminder.is_none_or(|m| m >= 0)) {
        by_owner.entry(s.share.owner_hash.clone()).or_default().push(s);
    }
    let mut out = Vec::new();
    for (owner, shares) in by_owner {
        let found = db::pool::with_user_db(&env.pool, &owner, move |c| {
            let mut all = Vec::new();
            for s in &shares {
                let every = s.share.member_reminder.map(|m| m.min(MAX_REMINDER));
                for mut r in crate::calendar::reminders::due_local_reminders_in(c, from, to, Some(&[s.calendar_id]), every)? {
                    r.id = event_id(&s.share.id, &r.id);
                    all.push(r);
                }
            }
            Ok(all)
        })
        .await;
        match found {
            Ok(r) => out.extend(r),
            Err(e) => tracing::warn!(error = %e, "Calendar sharing: a shared calendar's reminders could not be read"),
        }
    }
    out
}

/// One event of a calendar shared with the member (`share:<share>:<event>`).
pub async fn get_event(env: &Env, member_hash: &str, id: &str) -> Result<CalendarEvent, ShareError> {
    let (share, event) = parse_event_id(id).ok_or(ShareError::EventNotFound)?;
    let s = resolve(env, member_hash, share).await?;
    if !s.share.role.sees_details() {
        return Err(ShareError::EventNotFound);
    }
    let (event, cal, shared) = (event.to_string(), s.calendar_id, s.clone());
    on_owner(env, &s, move |c| {
        if db::calendars::calendar_of(c, &event).map_err(|e| e.to_string())? != Some(cal) {
            return Ok(Err(ShareError::EventNotFound));
        }
        Ok(db::calendar::get_event(c, &event)?.map(|e| shared.project(e)).ok_or(ShareError::EventNotFound))
    })
    .await
}

/// What a member's change did: the event as they see it and the calendar.
pub struct Written {
    pub event: Option<CalendarEvent>,
    pub shared: Shared,
}

fn writable(s: &Shared) -> Result<(), ShareError> {
    if s.share.role == Role::Write { Ok(()) } else { Err(ShareError::ReadOnly) }
}

/// A member makes an event in a calendar shared with them (`write`). The
/// event is the owner's; the member is noted as who made it (its organizer
/// once it has guests). Colour and reminders stay each viewer's own.
pub async fn create_event(env: &Env, member_hash: &str, member_login: &str, share_id: &str, mut body: CreateEvent) -> Result<Written, ShareError> {
    let s = resolve(env, member_hash, share_id).await?;
    writable(&s)?;
    // Nothing that points into the owner's mailbox, nor the owner's own look.
    body.source = "manual".to_string();
    body.source_uid = None;
    body.source_message_uid = None;
    body.source_message_folder = None;
    body.color = None;
    body.reminder_minutes = None;
    let (cal, login, shared) = (s.calendar_id, member_login.to_string(), s.clone());
    let event = on_owner(env, &s, move |c| {
        let tx = db::write_tx(c).map_err(sql)?;
        let e = db::calendar::create_event_in(&tx, &body, Some(cal))?;
        db::calendar::mark_created(&tx, &e.id, &login)?;
        let e = db::calendar::get_event(&tx, &e.id)?;
        tx.commit().map_err(sql)?;
        Ok(Ok(e.map(|e| shared.project(e))))
    })
    .await?;
    Ok(Written { event, shared: s })
}

/// A member changes an event of a calendar shared with them (`write`):
/// within that calendar only; an event with guests keeps its times, guests
/// and repetition unless the member organizes it. The event's colour and
/// reminder are not the member's to change.
pub async fn update_event(env: &Env, member_hash: &str, member_login: &str, id: &str, mut body: UpdateEvent, scope: Scope) -> Result<Written, ShareError> {
    let (share, event) = parse_event_id(id).ok_or(ShareError::EventNotFound)?;
    let s = resolve(env, member_hash, share).await?;
    writable(&s)?;
    body.color = None;
    body.reminder_minutes = None;
    let (event, cal, login, who, shared) = (event.to_string(), s.calendar_id, member_login.to_string(), s.organizers.clone(), s.clone());
    let updated = on_owner(env, &s, move |c| {
        let tx = db::write_tx(c).map_err(sql)?;
        if db::calendars::calendar_of(&tx, &event).map_err(|e| e.to_string())? != Some(cal) {
            return Ok(Err(ShareError::EventNotFound));
        }
        let Some(current) = db::calendar::get_event(&tx, &event)? else { return Ok(Err(ShareError::EventNotFound)) };
        if let Err(e) = check_organizer(&current, Some(&body), &login, &who) {
            return Ok(Err(e));
        }
        let Some(updated) = db::calendar_series::update_scoped(&tx, &event, &body, scope)? else { return Ok(Err(ShareError::EventNotFound)) };
        db::calendar::mark_updated(&tx, &updated.id, &login)?;
        let updated = db::calendar::get_event(&tx, &updated.id)?;
        tx.commit().map_err(sql)?;
        Ok(Ok(updated.map(|e| shared.project(e))))
    })
    .await?;
    Ok(Written { event: updated, shared: s })
}

/// A member deletes an event (or occurrences) of a calendar shared with
/// them (`write`); not an event with guests someone else organizes.
pub async fn delete_event(env: &Env, member_hash: &str, member_login: &str, id: &str, scope: Scope) -> Result<Shared, ShareError> {
    let (share, event) = parse_event_id(id).ok_or(ShareError::EventNotFound)?;
    let s = resolve(env, member_hash, share).await?;
    writable(&s)?;
    let (event, cal, login, who) = (event.to_string(), s.calendar_id, member_login.to_string(), s.organizers.clone());
    on_owner(env, &s, move |c| {
        let tx = db::write_tx(c).map_err(sql)?;
        if db::calendars::calendar_of(&tx, &event).map_err(|e| e.to_string())? != Some(cal) {
            return Ok(Err(ShareError::EventNotFound));
        }
        let Some(current) = db::calendar::get_event(&tx, &event)? else { return Ok(Err(ShareError::EventNotFound)) };
        if let Err(e) = check_organizer(&current, None, &login, &who) {
            return Ok(Err(e));
        }
        if !db::calendar_series::delete_scoped(&tx, &event, scope)? {
            return Ok(Err(ShareError::EventNotFound));
        }
        tx.commit().map_err(sql)?;
        Ok(Ok(()))
    })
    .await?;
    Ok(s)
}

/// What a member may set on a calendar shared with them.
#[derive(Debug, Default, Deserialize)]
pub struct ViewChange {
    /// A palette colour; `null` back to the calendar's.
    #[serde(default, deserialize_with = "some_value")]
    pub color: Option<Option<String>>,
    /// `null` as each event says, -1 off, n minutes before every timed event.
    #[serde(default, deserialize_with = "some_value")]
    pub reminder: Option<Option<i64>>,
}

/// A field given as `null` is `Some(None)`, one not given `None`.
fn some_value<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// The member's colour and reminders for a calendar shared with them.
pub async fn set_member_view(env: &Env, member_hash: &str, share_id: &str, change: ViewChange) -> Result<Shared, ShareError> {
    if let Some(Some(c)) = &change.color
        && !crate::calendar::store::PALETTE.iter().any(|(n, _)| *n == c.as_str())
    {
        return Err(ShareError::Invalid("Not a calendar colour".to_string()));
    }
    if let Some(Some(r)) = change.reminder
        && r != -1
        && !(0..=MAX_REMINDER).contains(&r)
    {
        return Err(ShareError::Invalid("Not a reminder".to_string()));
    }
    // Reached first: an unavailable owner's calendar answers as missing.
    resolve(env, member_hash, share_id).await?;
    let (id, me) = (share_id.to_string(), member_hash.to_string());
    server(env, move |c| set_view(c, &id, &me, change.color, change.reminder)).await?.ok_or(ShareError::NotFound)?;
    resolve(env, member_hash, share_id).await
}

/// The member leaves a calendar shared with them (also when its owner is
/// unavailable). Its owner's open Rave is told.
pub async fn leave_calendar(env: &Env, bus: &EventBus, member_hash: &str, share_id: &str) -> Result<Share, ShareError> {
    if db::pool::in_agent_task() || !id_shape_ok(share_id) {
        return Err(ShareError::NotFound);
    }
    let (id, me, now) = (share_id.to_string(), member_hash.to_string(), chrono::Utc::now().timestamp());
    let gone = server(env, move |c| leave(c, &id, &me, now)).await?.ok_or(ShareError::NotFound)?;
    bus.publish(member_hash, MailEvent::CalendarChanged { calendars: Vec::new(), removed: vec![quick_key(&gone.id)] }).await;
    tell_owner(env, bus, &gone).await;
    Ok(gone)
}

/// The owner's open Rave learns that a calendar's members changed.
async fn tell_owner(env: &Env, bus: &EventBus, s: &Share) {
    let (owner, uid) = (s.owner_hash.clone(), s.calendar_uid.clone());
    let id: Option<i64> = db::pool::with_user_db(&env.pool, &s.owner_hash, move |c| {
        c.query_row("SELECT id FROM calendars WHERE uid = ?1", [uid], |r| r.get(0)).optional().map_err(sql)
    })
    .await
    .ok()
    .flatten();
    if let Some(id) = id {
        bus.publish(&owner, MailEvent::CalendarChanged { calendars: vec![format!("rave:{id}")], removed: Vec::new() }).await;
    }
}

// ---------------------------------------------------------------------------
// What the owner does
// ---------------------------------------------------------------------------

/// One of the owner's own calendars by id: its uid.
async fn own_uid(env: &Env, owner_hash: &str, calendar_id: i64) -> Result<String, ShareError> {
    db::pool::with_user_db(&env.pool, owner_hash, move |c| {
        c.query_row("SELECT uid FROM calendars WHERE id = ?1", [calendar_id], |r| r.get::<_, String>(0)).optional().map_err(sql)
    })
    .await?
    .ok_or(ShareError::NotFound)
}

/// A member as the owner sees them.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Member {
    pub share: String,
    pub login: String,
    pub role: Role,
    pub created_at: i64,
    pub last_access_at: Option<i64>,
}

fn member(s: &Share) -> Member {
    Member { share: s.id.clone(), login: s.member_login.clone(), role: s.role, created_at: s.created_at, last_access_at: s.last_access_at }
}

/// The members of one of the owner's calendars.
pub async fn members(env: &Env, owner_hash: &str, calendar_id: i64) -> Result<Vec<Member>, ShareError> {
    let uid = own_uid(env, owner_hash, calendar_id).await?;
    let owner = owner_hash.to_string();
    Ok(server(env, move |c| members_of(c, &owner, &uid)).await?.iter().map(member).collect())
}

/// How many members each of the owner's calendars has (by uid).
pub async fn member_counts(env: &Env, owner_hash: &str) -> Result<HashMap<String, i64>, ShareError> {
    let owner = owner_hash.to_string();
    let shares = server(env, move |c| shares_of_owner(c, &owner)).await?;
    let mut out = HashMap::new();
    for s in shares {
        *out.entry(s.calendar_uid).or_insert(0) += 1;
    }
    Ok(out)
}

/// The owner shares a calendar with a user of this server. A login that
/// cannot be shared with answers as one that does not exist, and such
/// misses are limited (the route is no way to list the server's users).
pub async fn add_member(env: &Env, bus: &EventBus, owner_hash: &str, owner_login: &str, calendar_id: i64, login: &str, role: Role) -> Result<Member, ShareError> {
    use crate::routes::files_share::lookup_misses;
    if !role.offered() {
        return Err(ShareError::Invalid("Not a role that can be given".to_string()));
    }
    let owner = owner_hash.to_string();
    if server(env, move |c| crate::files::sharing::on_custom_server(c, &owner)).await? {
        return Err(ShareError::CustomServer);
    }
    let uid = own_uid(env, owner_hash, calendar_id).await?;
    if !lookup_misses::allowed(owner_hash) {
        return Err(ShareError::LookupLimit);
    }
    let login = login.trim().to_string();
    if login.is_empty() || login.len() > 320 {
        lookup_misses::note(owner_hash);
        return Err(ShareError::UserNotFound);
    }
    let found = server(env, move |c| member_candidate(c, &login)).await?;
    let Some((member_hash, member_login)) = found else {
        lookup_misses::note(owner_hash);
        return Err(ShareError::UserNotFound);
    };
    if member_hash == owner_hash {
        return Err(ShareError::SelfShare);
    }
    let s = Share {
        id: new_id(),
        owner_hash: owner_hash.to_string(),
        owner_login: owner_login.to_string(),
        calendar_uid: uid,
        member_hash: member_hash.clone(),
        member_login,
        role,
        member_color: None,
        member_reminder: None,
        created_at: chrono::Utc::now().timestamp(),
        created_by: owner_login.to_string(),
        last_access_at: None,
    };
    let made = server(env, move |c| add(c, &s)).await?;
    let s = match made {
        Added::New(s) => {
            bus.publish(&member_hash, MailEvent::CalendarChanged { calendars: vec![quick_key(&s.id)], removed: Vec::new() }).await;
            bus.publish(owner_hash, MailEvent::CalendarChanged { calendars: vec![format!("rave:{calendar_id}")], removed: Vec::new() }).await;
            tracing::info!(share = %s.id, "Calendar shared with a user");
            s
        }
        Added::Exists(s) => s,
        Added::MemberLimit => return Err(ShareError::MemberLimit),
        Added::ShareLimit => return Err(ShareError::ShareLimit),
    };
    Ok(member(&s))
}

/// The owner gives a member another role. Lowering it takes effect at the
/// member's next request (every request reads the role); their open Rave
/// reloads the calendar at once.
pub async fn set_member_role(env: &Env, bus: &EventBus, owner_hash: &str, owner_login: &str, calendar_id: i64, share_id: &str, role: Role) -> Result<Member, ShareError> {
    if !role.offered() {
        return Err(ShareError::Invalid("Not a role that can be given".to_string()));
    }
    if !id_shape_ok(share_id) {
        return Err(ShareError::NotFound);
    }
    let uid = own_uid(env, owner_hash, calendar_id).await?;
    let (owner, id, actor, now) = (owner_hash.to_string(), share_id.to_string(), owner_login.to_string(), chrono::Utc::now().timestamp());
    let old = server(env, move |c| set_role(c, &owner, &uid, &id, role, &actor, now)).await?.ok_or(ShareError::NotFound)?;
    bus.publish(&old.member_hash, MailEvent::CalendarChanged { calendars: vec![quick_key(&old.id)], removed: Vec::new() }).await;
    bus.publish(owner_hash, MailEvent::CalendarChanged { calendars: vec![format!("rave:{calendar_id}")], removed: Vec::new() }).await;
    Ok(Member { role, ..member(&old) })
}

/// The owner removes a member. Revocation order: (1) the row goes, with the
/// log entry, in one transaction — access ends here, as every request,
/// reminder tick and listing reads the share again; (2) nothing in memory
/// holds the share (no cached rights; reminders already pushed cannot be
/// recalled); (3) the member's open Rave drops the calendar at once
/// (`CalendarChanged.removed`); (4) the member's database holds nothing but
/// a hidden-calendar key in the quick list, which is ignored.
pub async fn remove_member_of(env: &Env, bus: &EventBus, owner_hash: &str, owner_login: &str, calendar_id: i64, share_id: &str) -> Result<Member, ShareError> {
    if !id_shape_ok(share_id) {
        return Err(ShareError::NotFound);
    }
    let uid = own_uid(env, owner_hash, calendar_id).await?;
    let (owner, id, actor, now) = (owner_hash.to_string(), share_id.to_string(), owner_login.to_string(), chrono::Utc::now().timestamp());
    let gone = server(env, move |c| remove_member(c, &owner, &uid, &id, &actor, now)).await?.ok_or(ShareError::NotFound)?;
    bus.publish(&gone.member_hash, MailEvent::CalendarChanged { calendars: Vec::new(), removed: vec![quick_key(&gone.id)] }).await;
    bus.publish(owner_hash, MailEvent::CalendarChanged { calendars: vec![format!("rave:{calendar_id}")], removed: Vec::new() }).await;
    Ok(member(&gone))
}

/// A calendar the owner is deleting: its members go first (as
/// [`remove_member_of`]), before its events. Called with the calendar
/// still there.
pub async fn calendar_deleted(env: &Env, bus: &EventBus, owner_hash: &str, owner_login: &str, calendar_id: i64) -> Result<usize, ShareError> {
    let uid = match own_uid(env, owner_hash, calendar_id).await {
        Ok(u) => u,
        Err(ShareError::NotFound) => return Ok(0),
        Err(e) => return Err(e),
    };
    let (owner, actor, now) = (owner_hash.to_string(), owner_login.to_string(), chrono::Utc::now().timestamp());
    let gone = server(env, move |c| remove_calendar(c, &owner, &uid, &actor, now)).await?;
    for s in &gone {
        bus.publish(&s.member_hash, MailEvent::CalendarChanged { calendars: Vec::new(), removed: vec![quick_key(&s.id)] }).await;
    }
    Ok(gone.len())
}

/// The membership log of one of the owner's calendars.
pub async fn calendar_log(env: &Env, owner_hash: &str, calendar_id: i64) -> Result<Vec<LogEntry>, ShareError> {
    let uid = own_uid(env, owner_hash, calendar_id).await?;
    let owner = owner_hash.to_string();
    server(env, move |c| log_of(c, &owner, &uid, 200)).await
}

/// Events of the owner's calendars changed (by anyone: the owner, an agent,
/// a member, an invitation): the owner's open Rave and every member's of
/// those calendars reload them at once. `removed`: own calendars that went.
pub async fn changed(env: &Env, bus: &EventBus, owner_hash: &str, calendars: &[i64], removed: &[i64]) {
    let keys: Vec<String> = calendars.iter().map(|c| format!("rave:{c}")).collect();
    let gone: Vec<String> = removed.iter().map(|c| format!("rave:{c}")).collect();
    if keys.is_empty() && gone.is_empty() {
        return;
    }
    bus.publish(owner_hash, MailEvent::CalendarChanged { calendars: keys, removed: gone }).await;
    if calendars.is_empty() {
        return;
    }
    let owner = owner_hash.to_string();
    let shares = server(env, move |c| shares_of_owner(c, &owner)).await.unwrap_or_default();
    if shares.is_empty() {
        return;
    }
    let ids = calendars.to_vec();
    let uids: Vec<String> = db::pool::with_user_db(&env.pool, owner_hash, move |c| {
        let mut out = Vec::new();
        for id in ids {
            if let Some(u) = c.query_row("SELECT uid FROM calendars WHERE id = ?1", [id], |r| r.get::<_, String>(0)).optional().map_err(sql)? {
                out.push(u);
            }
        }
        Ok(out)
    })
    .await
    .unwrap_or_default();
    for s in shares.iter().filter(|s| uids.contains(&s.calendar_uid)) {
        bus.publish(&s.member_hash, MailEvent::CalendarChanged { calendars: vec![quick_key(&s.id)], removed: Vec::new() }).await;
    }
}

#[cfg(test)]
#[path = "sharing_tests.rs"]
mod tests;
