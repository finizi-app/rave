//! Invitations held for the user's next sign-in.
//!
//! A phone (CalDAV) creates, changes or deletes a meeting with guests; Rave
//! advertises `calendar-auto-schedule`, so the phone sends nothing and Rave
//! must. Sending needs the user's mail login, which Rave keeps only while the
//! web app was used recently (`McpState::kept_session`). Without it the
//! messages are **held** (`caldav_server::sched`, [`super::deliver::Mode::Hold`]):
//!
//! - **Storage** (no migration): an outbox entry in state `held` (the whole
//!   message: recipients, subject, text, `text/calendar` part with its
//!   SEQUENCE, the sending identity) that the outbox worker and the Outbox
//!   list never see, plus its `itip_log` row with outcome `held` (method,
//!   UID, RECURRENCE-ID, SEQUENCE, recipients, the event as `target`;
//!   `share:<share>:<event>` for a meeting in a calendar shared with the
//!   user). Held rows do not count against the limits.
//! - **Coalescing** ([`hold`]): a newer message for the same event takes its
//!   recipients out of the older held ones (a whole-event message out of all
//!   of them, an occurrence's CANCEL out of that occurrence's), so each guest
//!   gets only the latest state; an entry left without recipients is
//!   `superseded`. A CANCEL for an event nothing was ever sent for is not
//!   kept at all: a new meeting made and deleted on the phone while waiting
//!   sends nothing.
//! - **Delivery** ([`settle`]): at the user's next sign-in (`GET
//!   /api/auth/session`, which the app calls right after signing in and on
//!   every start), when the calendar is opened (`POST
//!   /api/calendar/scheduling/held`, which also feeds the app's notice), and
//!   before the next phone change made while a login is kept. In order, each
//!   entry within the hourly and daily limits is released into the outbox
//!   (outcome `released`, counted from then on); the first that does not fit
//!   stops the rest until the next time. A meeting of a shared calendar is
//!   released only while the user may still change that calendar, else it
//!   is `dropped`.
//! - **Expiry**: after [`EXPIRY_SECS`] (14 days) an entry is `expired` and
//!   never sent.
//! - **SCHEDULE-STATUS** on the guests of the stored object (RFC 6638
//!   §3.2.9): [`PENDING`] 1.0 while held, then [`SENT`] 1.1 once released into
//!   the outbox (as for a message sent at once: Rave does not learn when it is
//!   delivered), [`NOT_SENT`] 5.1 expired or failed, [`NO_PRIVILEGE`] 3.8
//!   dropped because the share no longer allows it.
//! - Each step is in the user's activity log (waiting, sent, expired,
//!   dropped). Never in the demo.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::deliver::{self, Refusal, Sender};
use super::{Message, Method, Object, Settings};
use crate::auth::session::SessionState;
use crate::db;

/// How long a held message waits for a sign-in.
pub const EXPIRY_SECS: i64 = 14 * 86_400;
/// RFC 6638 §3.2.9 "The scheduling message is pending" (held).
pub const PENDING: &str = "1.0";
/// "Sent successfully, but delivery status unknown" (in the outbox).
pub const SENT: &str = "1.1";
/// "Could not be delivered" (refused, failed, expired).
pub const NOT_SENT: &str = "5.1";
/// "No scheduling privileges for the calendar user" (the share no longer allows it).
pub const NO_PRIVILEGE: &str = "3.8";
/// The notice counts what was released or expired this long ago at most.
pub const NOTICE_SECS: i64 = 3600;

/// A held message as the log has it.
struct HeldRow {
    log_id: i64,
    outbox_id: String,
    method: String,
    recurrence_id: String,
    to: Vec<String>,
}

fn held_rows_of(conn: &Connection, uid: &str) -> Result<Vec<HeldRow>, Refusal> {
    let mut st = conn.prepare(
        "SELECT l.id, l.message_id, l.method, l.recurrence_id, o.to_addrs FROM itip_log l JOIN outbox o ON o.id = l.message_id
         WHERE l.direction = 'out' AND l.outcome = 'held' AND l.ical_uid = ?1 AND o.state = 'held' ORDER BY l.id",
    )?;
    let rows = st.query_map([uid], |r| {
        let to: String = r.get(4)?;
        Ok(HeldRow { log_id: r.get(0)?, outbox_id: r.get(1)?, method: r.get(2)?, recurrence_id: r.get(3)?, to: serde_json::from_str(&to).unwrap_or_default() })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Invitations to the whole event still held for its UID are brought up
/// to the event as it is now (`current`: its REQUEST to every guest): the
/// calendar part, subject and text, and only guests it still has.
fn refresh(tx: &Connection, current: &Message) -> Result<(), Refusal> {
    for r in held_rows_of(tx, &current.uid)? {
        if r.method != Method::Request.as_str() || !r.recurrence_id.is_empty() {
            continue;
        }
        let left: Vec<String> = r.to.iter().filter(|a| current.to.contains(a)).cloned().collect();
        if left.is_empty() {
            tx.execute("DELETE FROM outbox WHERE id = ?1 AND state = 'held'", [&r.outbox_id])?;
            tx.execute("UPDATE itip_log SET outcome = 'superseded' WHERE id = ?1", [r.log_id])?;
            continue;
        }
        let json = serde_json::to_string(&left).unwrap_or_default();
        tx.execute(
            "UPDATE outbox SET to_addrs = ?2, subject = ?3, text_body = ?4, calendar = ?5 WHERE id = ?1 AND state = 'held'",
            params![r.outbox_id, json, current.subject, current.text, current.ics],
        )?;
        tx.execute(
            "UPDATE itip_log SET recipients = ?2, peer = ?3, sequence = ?4 WHERE id = ?1",
            params![r.log_id, left.len() as i64, left[0], current.sequence],
        )?;
    }
    Ok(())
}

/// Hold a change's messages for the user's next sign-in, coalesced with
/// those already held for the same event (module docs); `current`: the
/// whole event as an invitation now, which held invitations to the whole
/// event are brought up to (a later change that removed an occurrence or a
/// guest, or added one, is in what they get). Returns the recipients now
/// held for this change.
pub fn hold(conn: &Connection, sender: &Sender, messages: &[Message], target: &str, now: i64, current: Option<&Message>) -> Result<usize, Refusal> {
    deliver::plain_recipients(messages)?;
    db::write_atomic_typed(conn, |tx| {
        let due = stamp(now);
        let mut held = 0;
        for m in messages {
            let to: Vec<String> = m.to.iter().filter(|a| **a != sender.email).cloned().collect();
            if to.is_empty() {
                continue;
            }
            // The guests' older held messages: this one is newer.
            for r in held_rows_of(tx, &m.uid)? {
                if !(m.recurrence_id.is_empty() || r.recurrence_id == m.recurrence_id) {
                    continue;
                }
                let left: Vec<String> = r.to.iter().filter(|a| !to.contains(a)).cloned().collect();
                if left.len() == r.to.len() {
                    continue;
                }
                if left.is_empty() {
                    tx.execute("DELETE FROM outbox WHERE id = ?1 AND state = 'held'", [&r.outbox_id])?;
                    tx.execute("UPDATE itip_log SET outcome = 'superseded' WHERE id = ?1", [r.log_id])?;
                } else {
                    let json = serde_json::to_string(&left).unwrap_or_default();
                    tx.execute("UPDATE outbox SET to_addrs = ?2 WHERE id = ?1", params![r.outbox_id, json])?;
                    tx.execute("UPDATE itip_log SET recipients = ?2, peer = ?3 WHERE id = ?1", params![r.log_id, left.len() as i64, left[0]])?;
                }
            }
            // Nobody was ever told of this event: nobody needs telling it is off.
            if m.method == Method::Cancel && !deliver::ever_sent(tx, &m.uid)? {
                continue;
            }
            let id = uuid::Uuid::new_v4().to_string();
            db::outbox::enqueue(
                tx,
                &db::outbox::NewOutboxEntry {
                    id: &id,
                    draft_id: None,
                    to_addrs: &to,
                    cc_addrs: &[],
                    bcc_addrs: &[],
                    subject: &m.subject,
                    text_body: &m.text,
                    html_body: None,
                    in_reply_to: None,
                    references_hdr: None,
                    from_identity_id: sender.identity_id,
                    pgp_json: None,
                    send_after: &due,
                    scheduled: false,
                    calendar: Some(&m.ics),
                },
            )?;
            tx.execute("UPDATE outbox SET state = 'held' WHERE id = ?1", [&id])?;
            tx.execute(
                "INSERT INTO itip_log (at, direction, method, ical_uid, recurrence_id, sequence, message_id, peer, recipients, target, outcome)
                 VALUES (?1, 'out', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'held')",
                params![now, m.method.as_str(), m.uid, m.recurrence_id, m.sequence, id, to[0], to.len() as i64, target],
            )?;
            held += to.len();
        }
        if let Some(c) = current {
            refresh(tx, c)?;
        }
        Ok(held)
    })
}

fn stamp(now: i64) -> String {
    chrono::DateTime::from_timestamp(now, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Recipients of the messages waiting.
pub fn waiting(conn: &Connection) -> Result<i64, String> {
    conn.query_row("SELECT COALESCE(SUM(recipients), 0) FROM itip_log WHERE direction = 'out' AND outcome = 'held'", [], |r| r.get(0))
        .map_err(|e| e.to_string())
}

/// May a held meeting of a shared calendar still be sent (checked before
/// each delivery, by `itip_log` id)?
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Access {
    Allowed,
    Revoked,
}

/// One message as the activity log tells it.
#[derive(Debug, Clone)]
pub struct Item {
    pub method: String,
    pub guests: usize,
    pub title: String,
}

impl From<&Message> for Item {
    fn from(m: &Message) -> Self {
        Item { method: m.method.as_str().to_string(), guests: m.to.len(), title: m.summary.clone() }
    }
}

/// What one delivery round did.
#[derive(Debug, Default)]
pub struct Round {
    /// Outbox entries released (due now).
    pub released: Vec<String>,
    pub sent: Vec<Item>,
    pub expired: Vec<Item>,
    pub dropped: Vec<Item>,
    /// Recipients still waiting (over a limit, or not checked yet).
    pub waiting: usize,
    /// The SCHEDULE-STATUS each event's stored object gets now (events with
    /// messages still waiting keep theirs).
    pub statuses: BTreeMap<String, &'static str>,
}

/// A held message with its outbox entry (`state` `None`: gone).
struct Waiting {
    id: i64,
    at: i64,
    outbox_id: String,
    method: String,
    recipients: i64,
    target: String,
    state: Option<String>,
    calendar: Option<String>,
}

/// One round over the held messages, in order: expired ones are dropped,
/// those of revoked shares too; with `send`, the others are released into
/// the outbox while the limits allow (the first that does not fit stops the
/// rest). A shared calendar's meeting not in `access` waits.
pub fn release(conn: &Connection, now: i64, s: &Settings, send: bool, access: &HashMap<i64, Access>) -> Result<Round, Refusal> {
    db::write_atomic_typed(conn, |tx| {
        let rows: Vec<Waiting> = {
            let mut st = tx.prepare(
                "SELECT l.id, l.at, l.message_id, l.method, l.recipients, l.target, o.state, o.calendar
                 FROM itip_log l LEFT JOIN outbox o ON o.id = l.message_id
                 WHERE l.direction = 'out' AND l.outcome = 'held' ORDER BY l.id",
            )?;
            let it = st.query_map([], |r| {
                Ok(Waiting {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    outbox_id: r.get(2)?,
                    method: r.get(3)?,
                    recipients: r.get(4)?,
                    target: r.get(5)?,
                    state: r.get(6)?,
                    calendar: r.get(7)?,
                })
            })?;
            it.collect::<Result<_, _>>()?
        };
        let due = stamp(now);
        let mut round = Round::default();
        let mut stopped = !send;
        let mut waits: Vec<String> = Vec::new();
        for Waiting { id, at, outbox_id, method, recipients, target, state, calendar } in rows {
            let item = Item {
                method,
                guests: recipients.max(0) as usize,
                title: calendar.as_deref().and_then(|c| Object::parse(c, None)).map(|o| o.summary()).unwrap_or_default(),
            };
            let shared = target.starts_with("share:");
            let end = |tx: &Connection, outcome: &str| -> Result<(), Refusal> {
                tx.execute("DELETE FROM outbox WHERE id = ?1 AND state = 'held'", [&outbox_id])?;
                tx.execute("UPDATE itip_log SET outcome = ?2, at = ?3 WHERE id = ?1", params![id, outcome, now])?;
                Ok(())
            };
            if state.as_deref() != Some("held") {
                // The entry is gone (its identity was removed): nothing to send.
                end(tx, "failed")?;
                round.statuses.insert(target, NOT_SENT);
                round.expired.push(item);
            } else if now - at > EXPIRY_SECS {
                end(tx, "expired")?;
                round.statuses.insert(target, NOT_SENT);
                round.expired.push(item);
            } else if shared && access.get(&id) == Some(&Access::Revoked) {
                end(tx, "dropped")?;
                round.statuses.insert(target, NO_PRIVILEGE);
                round.dropped.push(item);
            } else if stopped || (shared && !access.contains_key(&id)) {
                round.waiting += item.guests;
                waits.push(target);
            } else if let Err(r) = deliver::check_limits(tx, now, item.guests, s) {
                if r != Refusal::Limit {
                    return Err(r);
                }
                stopped = true;
                round.waiting += item.guests;
                waits.push(target);
            } else {
                tx.execute("UPDATE outbox SET state = 'scheduled', send_after = ?2 WHERE id = ?1 AND state = 'held'", params![outbox_id, due])?;
                tx.execute("UPDATE itip_log SET outcome = 'released', at = ?2 WHERE id = ?1", params![id, now])?;
                round.statuses.insert(target, SENT);
                round.released.push(outbox_id);
                round.sent.push(item);
            }
        }
        for t in waits {
            round.statuses.remove(&t);
        }
        Ok(round)
    })
}

/// What the app's notice says (`POST /api/calendar/scheduling/held`):
/// recipients waiting, and those released or expired in the last
/// [`NOTICE_SECS`], with the time of the latest (so it is told once).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Notice {
    pub waiting: i64,
    pub sent: i64,
    pub expired: i64,
    pub at: i64,
}

pub fn notice(conn: &Connection, now: i64) -> Result<Notice, String> {
    let recent = |outcomes: &str| -> Result<(i64, i64), String> {
        conn.query_row(
            &format!("SELECT COALESCE(SUM(recipients), 0), COALESCE(MAX(at), 0) FROM itip_log WHERE direction = 'out' AND at >= ?1 AND outcome IN ({outcomes})"),
            [now - NOTICE_SECS],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())
    };
    let (sent, a) = recent("'released'")?;
    let (expired, b) = recent("'expired', 'failed', 'dropped'")?;
    Ok(Notice { waiting: waiting(conn)?, sent, expired, at: a.max(b) })
}

/// What [`settle`] did, for the caller.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settled {
    pub sent: usize,
    pub waiting: usize,
    pub expired: usize,
    pub dropped: usize,
}

/// Deliver what waits for the user (`user_hash`): with `session` (one that
/// can send: a sign-in, or the kept login) release it into the outbox;
/// without, only expire what waited too long. Writes the stored objects'
/// SCHEDULE-STATUS and the activity log.
pub async fn settle(services: &crate::routes::AppServices, user_hash: &str, session: Option<&SessionState>) -> Settled {
    if services.config.demo.mode {
        return Settled::default();
    }
    let pool = &services.db_pool_manager;
    let targets = db::pool::with_user_db(pool, user_hash, |c| {
        let mut st = c
            .prepare("SELECT id, target FROM itip_log WHERE direction = 'out' AND outcome = 'held' ORDER BY id")
            .map_err(|e| e.to_string())?;
        let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    })
    .await;
    let targets = match targets {
        Ok(t) if !t.is_empty() => t,
        Ok(_) => return Settled::default(),
        Err(e) => {
            tracing::warn!(error = %e, "Calendar: reading held invitations failed");
            return Settled::default();
        }
    };
    // Shared calendars: may the user still change the calendar the event is in?
    let mut access: HashMap<i64, Access> = HashMap::new();
    let mut owners: HashMap<String, String> = HashMap::new();
    if session.is_some() {
        let env = crate::calendar::sharing::Env::of(services);
        for (id, target) in &targets {
            let Some((share, event)) = crate::calendar::sharing::parse_event_id(target) else { continue };
            if let Some(a) = share_access(&env, user_hash, share, event, &mut owners, target).await {
                access.insert(*id, a);
            }
        }
    }
    let (settings, now, send) = (super::settings(), chrono::Utc::now().timestamp(), session.is_some());
    let round = match db::pool::with_user_db(pool, user_hash, move |c| release(c, now, &settings, send, &access).map_err(|e| format!("{e:?}"))).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "Calendar: delivering held invitations failed");
            return Settled::default();
        }
    };
    for (target, status) in &round.statuses {
        let (hash, id, own) = match crate::calendar::sharing::parse_event_id(target) {
            Some((_, event)) => match owners.get(target) {
                Some(owner) => (owner.clone(), event.to_string(), false),
                None => continue,
            },
            None => (user_hash.to_string(), target.clone(), true),
        };
        let status = *status;
        let written = db::pool::with_user_db(pool, &hash, move |c| crate::caldav_server::sched::record_status(c, &id, status, own && status == SENT)).await;
        if let Err(e) = written {
            tracing::warn!(error = %e, "Calendar: writing SCHEDULE-STATUS failed");
        }
    }
    if let Some(session) = session
        && !round.released.is_empty()
    {
        services.outbox_worker_manager.ensure_worker(crate::routes::send::SendCredentials::for_session(session)).notify_one();
        for id in &round.released {
            services
                .event_bus
                .publish(
                    user_hash,
                    crate::realtime::events::MailEvent::OutboxStateChanged { id: id.clone(), state: "scheduled".to_string(), fail_reason: None },
                )
                .await;
        }
    }
    let count = |v: &[Item]| v.iter().map(|i| i.guests).sum::<usize>();
    let done = Settled { sent: count(&round.sent), waiting: round.waiting, expired: count(&round.expired), dropped: count(&round.dropped) };
    for (items, logged) in [(&round.sent, Logged::Released), (&round.expired, Logged::Expired), (&round.dropped, Logged::Dropped)] {
        if !items.is_empty() {
            record_items(services, user_hash, items, logged).await;
        }
    }
    done
}

/// Whether the user may still send a held meeting of the calendar shared
/// with them as `share` (the event `event` there): [`Access::Revoked`] only
/// when that is known (the share is gone or no longer `write`, the
/// calendar is gone, the event left it); `None` when it could not be told
/// now (the owner's account unavailable for a while, a database error):
/// the message waits, until it expires.
async fn share_access(
    env: &crate::calendar::sharing::Env,
    user_hash: &str,
    share: &str,
    event: &str,
    owners: &mut HashMap<String, String>,
    target: &str,
) -> Option<Access> {
    use crate::calendar::sharing::{self, Role, ShareError};
    // Shared calendars are never reached from an agent's task: nothing to tell.
    if db::pool::in_agent_task() {
        return None;
    }
    match sharing::resolve(env, user_hash, share).await {
        Ok(s) => {
            owners.insert(target.to_string(), s.share.owner_hash.clone());
            if s.share.role != Role::Write {
                return Some(Access::Revoked);
            }
            let (event, cal) = (event.to_string(), s.calendar_id);
            // Still in that calendar (a CANCEL's event is gone: fine).
            match db::pool::with_user_db(&env.pool, &s.share.owner_hash, move |c| db::calendars::calendar_of(c, &event).map_err(|e| e.to_string())).await {
                Ok(in_cal) => Some(if in_cal.is_none_or(|k| k == cal) { Access::Allowed } else { Access::Revoked }),
                Err(e) => {
                    tracing::warn!(error = %e, "Calendar: checking a held invitation's shared calendar failed");
                    None
                }
            }
        }
        Err(ShareError::NotFound) => {
            // Not found answers alike for a share that is gone, a calendar
            // that is gone and an owner unavailable for now: tell them apart.
            let (id, me) = (share.to_string(), user_hash.to_string());
            match db::server::with_server_db(&env.server_db, move |c| sharing::share_for_member(c, &id, &me)).await {
                Ok(None) => Some(Access::Revoked),
                Ok(Some(row)) if row.role != Role::Write => Some(Access::Revoked),
                Ok(Some(row)) if sharing::owner_usable(env, &row.owner_hash).await => Some(Access::Revoked),
                Ok(Some(_)) => None,
                Err(e) => {
                    tracing::warn!(error = %e, "Calendar: checking a held invitation's share failed");
                    None
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = ?e, "Calendar: checking a held invitation's share failed");
            None
        }
    }
}

/// [`settle`] in the background, after a sign-in (`GET /api/auth/session`):
/// nothing to do for most users, one indexed query to find that out.
pub fn settle_soon(services: &crate::routes::AppServices, session: &SessionState) {
    if services.config.demo.mode {
        return;
    }
    let (services, session) = (services.clone(), session.clone());
    tokio::spawn(async move {
        let any = db::pool::with_user_db(&services.db_pool_manager, &session.user_hash, |c| {
            c.query_row("SELECT 1 FROM itip_log WHERE direction = 'out' AND outcome = 'held' LIMIT 1", [], |r| r.get::<_, i64>(0))
                .optional()
                .map_err(|e| e.to_string())
        })
        .await;
        if matches!(any, Ok(Some(_))) {
            settle(&services, &session.user_hash, Some(&session)).await;
        }
    });
}

/// What an activity log entry about held messages tells.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Logged {
    /// Waiting for the next sign-in.
    Held,
    /// Released into the outbox.
    Released,
    /// Not sent within [`EXPIRY_SECS`] (or the entry was gone).
    Expired,
    /// The shared calendar may no longer be changed by the user.
    Dropped,
}

/// The activity log entry of messages held (from [`deliver::send`]).
pub async fn record(services: &crate::routes::AppServices, user_hash: &str, messages: &[Message], logged: Logged) {
    let items: Vec<Item> = messages.iter().map(Item::from).collect();
    record_items(services, user_hash, &items, logged).await;
}

async fn record_items(services: &crate::routes::AppServices, user_hash: &str, items: &[Item], logged: Logged) {
    use crate::activity_log::{kind, outcome, source, trigger};
    let Some(first) = items.first() else { return };
    let guests: usize = items.iter().map(|i| i.guests).sum();
    let mut methods: Vec<&str> = items.iter().map(|i| i.method.as_str()).collect();
    methods.dedup();
    let what = format!("{} to {guests} guests", methods.join(", "));
    let (result, summary, code, trig) = match logged {
        Logged::Held => (outcome::WAITING, format!("{what} from your phone, waiting for your next sign-in"), None, trigger::AUTO),
        Logged::Released => (outcome::OK, format!("{what} from your phone, sent after sign-in"), None, trigger::RESUME),
        Logged::Expired => (
            outcome::FAILED,
            format!("{what} from your phone, not sent: no sign-in within {} days", EXPIRY_SECS / 86_400),
            Some(crate::error::codes::CALENDAR_INVITES_EXPIRED),
            trigger::AUTO,
        ),
        Logged::Dropped => (outcome::BLOCKED, format!("{what} from your phone, not sent: you may no longer change the shared calendar"), None, trigger::AUTO),
    };
    let entry = db::activity_log::NewEntry {
        source: source::CALENDAR.to_string(),
        source_id: String::new(),
        source_name: "Calendar".to_string(),
        folder: Some(first.title.chars().take(200).collect()),
        kind: kind::INVITATIONS.to_string(),
        trigger: trig.to_string(),
        outcome: result.to_string(),
        summary,
        changes: guests as u32,
        error_code: code.map(str::to_string),
        details: serde_json::json!({
            "counts": { "guests": guests },
            "itip": { "method": first.method, "held": true },
        }),
        ..Default::default()
    };
    crate::activity_log::record(&services.db_pool_manager, user_hash, entry).await;
}

#[cfg(test)]
#[path = "held_tests.rs"]
mod tests;
