//! Meetings in shared calendars (calendar sharing, P1): the event is the
//! owner's (their database), and its organizer is who made it through Rave
//! (`created_by`) while they may still change the calendar, else the owner
//! (`calendar::sharing::organizer_of`).
//!
//! - **Out**: a member who organizes a meeting in a calendar shared with
//!   them mails its guests from their own account (the identity with their
//!   login's address, else the login; their outbox, their limits). The
//!   SEQUENCE, the guests' answers and the `itip_log` of the event stay with
//!   the event in the owner's database. Nobody else mails for it: not the
//!   owner, not another member ([`super::own::prepare`] checks the author).
//!   A member's change to a meeting the owner organizes is not mailed.
//! - **In**: an answer comes to the organizer's mailbox. When it names no
//!   event of the member's own calendars, [`reply_in_shared`] looks in the
//!   calendars shared with them for the meeting with that UID they
//!   organize, and records the answer there (the same checks as
//!   [`super::incoming::apply`]: the right sender, DMARC, SEQUENCE, DTSTAMP).

use std::sync::OnceLock;

use super::deliver::{self, Outcome};
use super::incoming::{Applied, OwnedMail};
use super::own::{self, Change, OwnEvent};
use super::{method_of, Object};
use crate::calendar::sharing::{self, Env, Shared};
use crate::db;

static ENV: OnceLock<Env> = OnceLock::new();

/// Set at start (`main`): the mail sync reaches shared calendars through it.
pub fn set_env(env: Env) {
    let _ = ENV.set(env);
}

pub fn env() -> Option<Env> {
    ENV.get().cloned()
}

/// The meeting a member is about to change in a calendar shared with them
/// (`share:<sid>:<eid>`), as it is now in the owner's database.
pub async fn before_member_change(env: &Env, member_hash: &str, id: &str) -> Option<OwnEvent> {
    let (share, event) = sharing::parse_event_id(id)?;
    let s = sharing::resolve(env, member_hash, share).await.ok()?;
    // Only a member who may change it is about to (read and free/busy
    // members are refused right after; nothing is read for them).
    if s.share.role != sharing::Role::Write {
        return None;
    }
    let (event, cal) = (event.to_string(), s.calendar_id);
    db::pool::with_user_db(&env.pool, &s.share.owner_hash, move |c| {
        if db::calendars::calendar_of(c, &event).map_err(|e| e.to_string())? != Some(cal) {
            return Ok(None);
        }
        own::load_by_id(c, &event)
    })
    .await
    .ok()
    .flatten()
}

/// The owner's id of an event as a member sees it (`share:<sid>:<eid>`).
pub fn owner_id(id: &str) -> Option<String> {
    sharing::parse_event_id(id).map(|(_, e)| e.to_string())
}

/// After a member wrote an event of a calendar shared with them: its guests
/// are told when the member organizes it, from the member's own account.
/// `after`: the owner's master ids of the event now (none when deleted);
/// `mode`: [`deliver::Mode::Skip`] when the user chose not to tell the
/// guests, [`deliver::Mode::Hold`] for a phone's change without a mail login.
pub async fn schedule_member(
    services: &crate::routes::AppServices,
    session: &crate::auth::session::SessionState,
    shared: &Shared,
    before: Option<OwnEvent>,
    after: &[String],
    me: &[String],
    mode: &deliver::Mode,
) -> Option<Outcome> {
    let login = session.email.clone();
    let sender = db::pool::with_user_db(&services.db_pool_manager, &session.user_hash, move |c| {
        Ok(deliver::sender_for_address(c, &login, &login).ok())
    })
    .await
    .ok()
    .flatten()?;
    let change = Change { before, after: after.to_vec(), me: me.to_vec(), quiet: false };
    own::run(services, session, (&shared.share.owner_hash, &shared.share.owner_login), change, Some(sender), mode).await
}

/// An answer (REPLY) that named no event of the member's own calendars:
/// recorded on the meeting with its UID the member organizes in a calendar
/// shared with them, in the owner's database. `me`: the member's addresses.
pub async fn reply_in_shared(env: &Env, member_hash: &str, member_login: &str, me: Vec<String>, mail: OwnedMail) -> Option<Applied> {
    if method_of(&mail.ics).as_deref() != Some("REPLY") || mail.ics.len() > super::MAX_INCOMING_BYTES {
        return None;
    }
    let uid = Object::parse(&mail.ics, None)?.uid;
    let member = member_hash.to_string();
    let shares = db::server::with_server_db(&env.server_db, move |c| sharing::shares_for(c, &member)).await.ok()?;
    let now = chrono::Utc::now().timestamp();
    // Only through a share that may still write there (a member lowered to
    // read or free/busy no longer changes the owner's calendar).
    for s in shares.into_iter().filter(|s| s.role == sharing::Role::Write) {
        if !sharing::owner_usable(env, &s.owner_hash).await {
            continue;
        }
        let (uid, cal_uid, login, me, mail) = (uid.clone(), s.calendar_uid.clone(), member_login.to_string(), me.clone(), mail.clone());
        let applied = db::pool::with_user_db(&env.pool, &s.owner_hash, move |c| {
            let master: Option<String> = c
                .query_row(
                    "SELECT e.id FROM calendar_events e JOIN calendars k ON k.id = e.calendar_id
                     WHERE k.uid = ?1 AND e.uid = ?2 AND e.series_id IS NULL AND e.i_organize = 1 AND lower(e.created_by) = lower(?3)
                     ORDER BY e.created_at LIMIT 1",
                    rusqlite::params![cal_uid, uid, login],
                    |r| r.get(0),
                )
                .map(Some)
                .or_else(|e| if matches!(e, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(e.to_string()) })?;
            match master {
                Some(id) => super::incoming::apply_to(c, &mail.mail(), &me, &id, now),
                None => Ok(None),
            }
        })
        .await;
        match applied {
            Ok(Some(a)) => return Some(a),
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "Calendar: applying an answer to a shared calendar's meeting failed"),
        }
    }
    None
}
