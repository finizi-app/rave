//! Sending iTIP messages: who sends them, the limits, and the outbox.
//!
//! - **Who**: the organizer of a meeting in one of Rave's own calendars is
//!   the calendar's organizer identity (`calendars.organizer_identity_id`,
//!   Settings in the calendar's dialog), else the default identity, else the
//!   login ([`organizer_for`]). A CalDAV object names its organizer: the
//!   identity with that address sends, else nobody ([`sender_for_address`]).
//!   A shared mailbox's address never organizes (its sending is the
//!   mailbox's, authorised per member at send time).
//! - **Limits**: at most `ITIP_MAX_PER_HOUR` (200) recipients an hour and
//!   `ITIP_MAX_PER_DAY` (1 000) a day per user, counted in `itip_log` (so a
//!   restart does not reset them), and [`super::MAX_GUESTS`] guests an
//!   event. Over a limit nothing of the change is sent (the event is saved;
//!   the app says so).
//! - **Outbox**: one entry per message, due now, from the organizer's
//!   identity, with the `text/calendar` part (`outbox.calendar`, V156); the
//!   outbox worker sends it through the identity's own SMTP (or the login's),
//!   retries, and shows failures in the Outbox. No copy goes to Sent.
//! - **Held**: a phone's meeting changed while Rave keeps no mail login of
//!   the user ([`Mode::Hold`]): the same entries wait in the outbox as
//!   `held` (not sent, not listed) until the user's next sign-in
//!   ([`super::held`]); the limits count them when they are released.
//! - Never in the demo.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::{Message, Settings, MAX_GUESTS};
use crate::auth::session::SessionState;
use crate::db;
use crate::error::codes;

/// The identity a meeting's messages go out as.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sender {
    /// `None`: the login's own address (no identity).
    pub identity_id: Option<i64>,
    pub email: String,
    pub name: String,
}

/// Why nothing was sent.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    Demo,
    /// No identity of the user sends as the organizer's address.
    NoSender,
    TooManyGuests,
    /// The hourly or daily limit would be passed.
    Limit,
    Db(String),
}

impl Refusal {
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Refusal::Demo => Some(codes::CALENDAR_INVITES_DEMO),
            Refusal::NoSender => Some(codes::CALENDAR_INVITES_NO_SENDER),
            Refusal::TooManyGuests => Some(codes::CALENDAR_TOO_MANY_GUESTS),
            Refusal::Limit => Some(codes::CALENDAR_INVITES_LIMIT),
            Refusal::Db(_) => None,
        }
    }
}

impl From<String> for Refusal {
    fn from(e: String) -> Self {
        Refusal::Db(e)
    }
}

impl From<rusqlite::Error> for Refusal {
    fn from(e: rusqlite::Error) -> Self {
        Refusal::Db(e.to_string())
    }
}

/// An identity as a sender, if it may organize: one of the user's own
/// addresses, not a shared mailbox's.
fn identity_sender(conn: &Connection, id: i64) -> Result<Option<Sender>, Refusal> {
    Ok(db::identities::get_identity(conn, id)?
        .filter(|i| i.shared_mailbox_id.is_none())
        .map(|i| Sender { identity_id: Some(i.id), email: i.email.to_lowercase(), name: i.display_name }))
}

/// Who organizes the meetings of one of the user's own calendars, and sends
/// their invitations: its organizer identity, else the default identity, else
/// the login. This is the one "who sends" check: the sharing code (P1) calls
/// it with the member's own database (the member organizes what they invite
/// to), CalDAV PUTs (P2) with the owner's.
pub fn organizer_for(conn: &Connection, calendar_id: i64, login: &str) -> Result<Sender, Refusal> {
    let chosen: Option<i64> = conn
        .query_row("SELECT organizer_identity_id FROM calendars WHERE id = ?1", [calendar_id], |r| r.get(0))
        .optional()?
        .flatten();
    if let Some(id) = chosen
        && let Some(s) = identity_sender(conn, id)?
    {
        return Ok(s);
    }
    if let Some(i) = db::identities::get_default_identity(conn)?.filter(|i| i.shared_mailbox_id.is_none()) {
        return Ok(Sender { identity_id: Some(i.id), email: i.email.to_lowercase(), name: i.display_name });
    }
    Ok(Sender { identity_id: None, email: login.to_lowercase(), name: String::new() })
}

/// The sender for a meeting whose ORGANIZER is `address` (an object on a
/// CalDAV server): the identity with that address, or the login itself.
pub fn sender_for_address(conn: &Connection, address: &str, login: &str) -> Result<Sender, Refusal> {
    let address = address.trim().to_lowercase();
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM identities WHERE lower(email) = ?1 AND shared_mailbox_id IS NULL ORDER BY is_default DESC LIMIT 1",
            [&address],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = id
        && let Some(s) = identity_sender(conn, id)?
    {
        return Ok(s);
    }
    if address == login.trim().to_lowercase() {
        return Ok(Sender { identity_id: None, email: address, name: String::new() });
    }
    Err(Refusal::NoSender)
}

/// Recipients of messages sent since `since` (unix seconds): put into the
/// outbox (`queued`), or released there after waiting (`released`, at the
/// time of release). Held, superseded, expired and dropped ones never went.
pub fn sent_since(conn: &Connection, since: i64) -> Result<i64, Refusal> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(recipients), 0) FROM itip_log WHERE direction = 'out' AND at >= ?1 AND outcome IN ('queued', 'released')",
        [since],
        |r| r.get(0),
    )?)
}

/// Whether anything for this UID ever went to the outbox (queued, or
/// released after waiting).
pub(super) fn ever_sent(conn: &Connection, uid: &str) -> Result<bool, Refusal> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM itip_log WHERE direction = 'out' AND ical_uid = ?1 AND outcome IN ('queued', 'released'))",
        [uid],
        |r| r.get(0),
    )?)
}

/// The messages without cancellations of events nothing was ever sent for:
/// nobody was told of them, so nobody needs telling they are off.
pub(super) fn without_unsent_cancels(conn: &Connection, messages: Vec<Message>) -> Result<Vec<Message>, Refusal> {
    let mut out = Vec::with_capacity(messages.len());
    for m in messages {
        if m.method == super::Method::Cancel && !ever_sent(conn, &m.uid)? {
            continue;
        }
        out.push(m);
    }
    Ok(out)
}

/// Whether `adding` more recipients stays within the limits.
pub fn check_limits(conn: &Connection, now: i64, adding: usize, s: &Settings) -> Result<(), Refusal> {
    let adding = adding as i64;
    if sent_since(conn, now - 3600)? + adding > s.per_hour || sent_since(conn, now - 86_400)? + adding > s.per_day {
        return Err(Refusal::Limit);
    }
    Ok(())
}

/// Addresses as compose takes them.
pub(super) fn plain_recipients(messages: &[Message]) -> Result<(), Refusal> {
    match messages.iter().find(|m| m.to.iter().any(|a| !super::plain_address(a))) {
        Some(m) => Err(Refusal::Db(format!("Not an address among {:?}", m.to))),
        None => Ok(()),
    }
}

/// Put the messages into the outbox (due now), all or none, and log them.
/// Returns the outbox entries' ids.
pub fn queue(conn: &Connection, sender: &Sender, messages: &[Message], target: &str, now: i64, s: &Settings) -> Result<Vec<String>, Refusal> {
    let recipients: usize = messages.iter().map(|m| m.to.len()).sum();
    if recipients == 0 {
        return Ok(Vec::new());
    }
    plain_recipients(messages)?;
    db::write_atomic_typed(conn, |tx| {
        check_limits(tx, now, recipients, s)?;
        let due = chrono::DateTime::from_timestamp(now, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let mut ids = Vec::new();
        for m in messages {
            let id = uuid::Uuid::new_v4().to_string();
            let to: Vec<String> = m.to.iter().filter(|a| **a != sender.email).cloned().collect();
            if to.is_empty() {
                continue;
            }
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
            tx.execute(
                "INSERT INTO itip_log (at, direction, method, ical_uid, recurrence_id, sequence, message_id, peer, recipients, target, outcome)
                 VALUES (?1, 'out', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'queued')",
                params![now, m.method.as_str(), m.uid, m.recurrence_id, m.sequence, id, to[0], to.len() as i64, target],
            )?;
            ids.push(id);
        }
        Ok(ids)
    })
}

/// What became of a change's invitations: in the API answer of the change
/// (`invitations`), so the app can say "Invitations to 3 guests are in the
/// outbox" or why none went.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Outcome {
    /// `queued` (in the outbox), `held` (waiting for the user's next
    /// sign-in, [`Mode::Hold`]), `refused` (`code` says why), `failed`.
    pub status: &'static str,
    /// Guests mailed (recipients of all messages).
    pub guests: usize,
    /// REQUEST or CANCEL (the first message's), for the app's wording.
    pub method: Option<&'static str>,
    /// The organizer address the mail goes out from.
    pub from: Option<String>,
    pub code: Option<&'static str>,
}

impl Outcome {
    fn refused(r: &Refusal, from: Option<String>) -> Outcome {
        let status = if matches!(r, Refusal::Db(_)) { "failed" } else { "refused" };
        Outcome { status, guests: 0, method: None, from, code: r.code() }
    }
}

/// When a change's messages go out.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Mode {
    /// Into the outbox now: the session can send.
    #[default]
    Now,
    /// Held until the user's next sign-in (a CalDAV client changed a meeting
    /// and Rave keeps no mail login of the user, [`super::held`]). `share`:
    /// the calendar shared with the user the event was written through, so
    /// delivery can check the user may still change it.
    Hold { share: Option<String> },
    /// Not at all: the user chose not to tell the guests this time (the
    /// `quiet` of a change); the event's scheduling state is still kept.
    Skip,
}

impl Mode {
    /// [`Mode::Skip`] for a quiet change, else [`Mode::Now`].
    pub fn unless_quiet(quiet: bool) -> Mode {
        if quiet { Mode::Skip } else { Mode::Now }
    }
}

/// Who a change's messages go out as.
#[derive(Debug, Clone)]
pub enum SendAs {
    /// One of Rave's own calendars: its organizer ([`organizer_for`]).
    Calendar(i64),
    /// The ORGANIZER of a CalDAV object ([`sender_for_address`]).
    Address(String),
}

/// Queue a change's messages and start the outbox. `guests`: how many the
/// event has or had (over [`MAX_GUESTS`] nothing is sent); `target`: the
/// event's id for the log. A cancellation of an event nothing was ever sent
/// for is left out. With [`Mode::Hold`] the messages wait for the user's
/// next sign-in instead (outcome `held`; the session only names the user);
/// `current`: the whole event as an invitation now, which what already
/// waits for it is brought up to ([`super::held::hold`]).
pub async fn send(
    services: &crate::routes::AppServices,
    session: &SessionState,
    from: SendAs,
    (messages, current): (Vec<Message>, Option<Message>),
    guests: usize,
    target: &str,
    mode: &Mode,
) -> Outcome {
    if guests > MAX_GUESTS {
        return Outcome::refused(&Refusal::TooManyGuests, None);
    }
    if services.config.demo.mode {
        return Outcome::refused(&Refusal::Demo, None);
    }
    if messages.is_empty() {
        return Outcome { status: "none", guests: 0, method: None, from: None, code: None };
    }
    match mode {
        Mode::Hold { share } => return hold(services, session, from, messages, target, share.as_deref(), current).await,
        Mode::Skip => return Outcome { status: "skipped", guests: 0, method: None, from: None, code: None },
        Mode::Now => {}
    }
    let settings = super::settings();
    let login = session.email.clone();
    let target = target.to_string();
    let now = chrono::Utc::now().timestamp();
    let msgs = messages;
    let result = db::pool::with_user_db(&services.db_pool_manager, &session.user_hash, move |conn| {
        let sender = match from {
            SendAs::Calendar(id) => organizer_for(conn, id, &login),
            SendAs::Address(a) => sender_for_address(conn, &a, &login),
        };
        let sender = match sender {
            Ok(s) => s,
            Err(r) => return Ok(Err((r, None, msgs))),
        };
        let msgs = match without_unsent_cancels(conn, msgs) {
            Ok(m) => m,
            Err(r) => return Ok(Err((r, Some(sender.email), Vec::new()))),
        };
        Ok(match queue(conn, &sender, &msgs, &target, now, &settings) {
            Ok(ids) => Ok((sender, ids, msgs)),
            Err(r) => Err((r, Some(sender.email), msgs)),
        })
    })
    .await;
    let (sender, ids, messages) = match result {
        Ok(Ok(done)) => done,
        Ok(Err((r, from, messages))) => {
            if let Refusal::Db(e) = &r {
                tracing::warn!(error = %e, "Queueing calendar invitations failed");
            }
            record_activity(services, session, &messages, Some(&r)).await;
            return Outcome::refused(&r, from);
        }
        Err(e) => {
            tracing::warn!(error = %e, "Queueing calendar invitations failed");
            return Outcome::refused(&Refusal::Db(e), None);
        }
    };
    if messages.is_empty() {
        return Outcome { status: "none", guests: 0, method: None, from: None, code: None };
    }
    if !ids.is_empty() {
        services.outbox_worker_manager.ensure_worker(crate::routes::send::SendCredentials::for_session(session)).notify_one();
        for id in &ids {
            services
                .event_bus
                .publish(
                    &session.user_hash,
                    crate::realtime::events::MailEvent::OutboxStateChanged { id: id.clone(), state: "scheduled".to_string(), fail_reason: None },
                )
                .await;
        }
    }
    record_activity(services, session, &messages, None).await;
    Outcome {
        status: "queued",
        guests: messages.iter().map(|m| m.to.len()).sum(),
        method: messages.first().map(|m| m.method.as_str()),
        from: Some(sender.email),
        code: None,
    }
}

/// [`send`] with [`Mode::Hold`]: the messages wait (coalesced with what
/// already waits for the event, [`super::held::hold`]).
async fn hold(
    services: &crate::routes::AppServices,
    session: &SessionState,
    from: SendAs,
    messages: Vec<Message>,
    target: &str,
    share: Option<&str>,
    current: Option<Message>,
) -> Outcome {
    let login = session.email.clone();
    let target = match share {
        Some(s) => format!("share:{s}:{target}"),
        None => target.to_string(),
    };
    let now = chrono::Utc::now().timestamp();
    let msgs = messages.clone();
    let result = db::pool::with_user_db(&services.db_pool_manager, &session.user_hash, move |conn| {
        let sender = match from {
            SendAs::Calendar(id) => organizer_for(conn, id, &login),
            SendAs::Address(a) => sender_for_address(conn, &a, &login),
        };
        let sender = match sender {
            Ok(s) => s,
            Err(r) => return Ok(Err((r, None))),
        };
        Ok(match super::held::hold(conn, &sender, &msgs, &target, now, current.as_ref()) {
            Ok(n) => Ok((sender, n)),
            Err(r) => Err((r, Some(sender.email))),
        })
    })
    .await;
    match result {
        Ok(Ok((sender, guests))) => {
            if guests > 0 {
                super::held::record(services, &session.user_hash, &messages, super::held::Logged::Held).await;
            }
            Outcome { status: "held", guests, method: messages.first().map(|m| m.method.as_str()), from: Some(sender.email), code: None }
        }
        Ok(Err((r, from))) => {
            if let Refusal::Db(e) = &r {
                tracing::warn!(error = %e, "Holding calendar invitations failed");
            }
            record_activity(services, session, &messages, Some(&r)).await;
            Outcome::refused(&r, from)
        }
        Err(e) => {
            tracing::warn!(error = %e, "Holding calendar invitations failed");
            Outcome::refused(&Refusal::Db(e), None)
        }
    }
}

/// "Invitations sent" in the user's activity log (no event contents but its title).
async fn record_activity(services: &crate::routes::AppServices, session: &SessionState, messages: &[Message], refused: Option<&Refusal>) {
    let Some(first) = messages.first() else { return };
    let guests: usize = messages.iter().map(|m| m.to.len()).sum();
    let entry = db::activity_log::NewEntry {
        source: crate::activity_log::source::CALENDAR.to_string(),
        // One source for the calendar (not one per event in the filter); the
        // event's title where a fetch names its folder.
        source_id: String::new(),
        source_name: "Calendar".to_string(),
        folder: Some(first.summary.chars().take(200).collect()),
        kind: crate::activity_log::kind::INVITATIONS.to_string(),
        trigger: crate::activity_log::trigger::MANUAL.to_string(),
        outcome: if refused.is_some() { crate::activity_log::outcome::BLOCKED } else { crate::activity_log::outcome::OK }.to_string(),
        summary: format!("{} to {guests} guests", messages.iter().map(|m| m.method.as_str()).collect::<Vec<_>>().join(", ")),
        changes: guests as u32,
        error_code: refused.and_then(Refusal::code).map(str::to_string),
        details: serde_json::json!({
            "counts": { "guests": guests },
            "itip": { "method": first.method.as_str() },
        }),
        ..Default::default()
    };
    crate::activity_log::record(&services.db_pool_manager, &session.user_hash, entry).await;
}
