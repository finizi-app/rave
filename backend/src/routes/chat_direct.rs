//! `POST /api/chat/direct` (feature `matrix`) `{user_id, room, create?}` →
//! `{room, created, joined}`: the one-to-one chat with a person mentioned in
//! `room`, on that room's account, for a click on a mention. With `create:
//! false` only an existing one (`room` null when there is none).
//!
//! - An existing one when there is one: a bridge's DM portal before a plain
//!   room marked direct, of the clicked room's network login when it has one.
//! - Else, for a bridge ghost (internal mode), the bridge opens it through
//!   the login the clicked room belongs to (provisioning `create_dm` with the
//!   ghost's Matrix ID), and its invite is accepted here.
//! - Else, in a room that is not bridged, a new encrypted Matrix DM.
//!
//! `created`: the room is new to the user (the list gets it through
//! `ChatRoomUpdate`); `joined`: the user is in it already (a bridge's room
//! may take a moment). Errors: 400 `CHAT_DIRECT_OWN` (the user, or one of
//! their ghosts), 422 `CHAT_DIRECT_NOT_IN_ROOM` (the person is not, and was
//! not, a member of `room`: a link in a message can name anyone),
//! 422 `CHAT_DIRECT_UNSUPPORTED` (a bridge's bot, or someone
//! on a bridge Rave cannot ask), `CHAT_BRIDGE_FAILED` (400 when the bridge
//! refused, else 502), 502 `CHAT_DIRECT_FAILED` (the homeserver refused).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::{OwnedRoomId, RoomId, UserId};
use matrix_sdk::{Client, Room, RoomState};
use serde::Deserialize;
use serde_json::json;

use crate::auth::session::SessionState;
use crate::error::AppError;
use crate::matrix::bridges::{login_for, LoginError};
use crate::matrix::{self, Account, UserClient};

use super::chat::{joined, login_error};

const CHAT_DIRECT_OWN: &str = "CHAT_DIRECT_OWN";
const CHAT_DIRECT_NOT_IN_ROOM: &str = "CHAT_DIRECT_NOT_IN_ROOM";
const CHAT_DIRECT_UNSUPPORTED: &str = "CHAT_DIRECT_UNSUPPORTED";
const CHAT_DIRECT_FAILED: &str = "CHAT_DIRECT_FAILED";

/// Longest wait for the user to be in a chat a bridge opened.
const JOIN_WAIT: Duration = Duration::from_secs(15);
const JOIN_POLL: Duration = Duration::from_millis(300);

fn refused(status: StatusCode, code: &'static str, message: &str) -> AppError {
    AppError::Status { status, code, message: message.to_string() }
}

#[derive(Deserialize)]
pub struct DirectBody {
    /// The mentioned person's Matrix ID.
    pub user_id: String,
    /// The room the mention was in.
    pub room: String,
    /// Start a chat when there is none (default); `false` only finds one,
    /// answering `{room: null}` when there is none, so that the web app can
    /// ask before a new chat (and an invite or a bridge's chat) is made.
    #[serde(default = "yes")]
    pub create: bool,
}

fn yes() -> bool {
    true
}

pub async fn direct(Extension(session): Extension<SessionState>, Json(b): Json<DirectBody>) -> Result<Response, AppError> {
    let (c, room) = joined(&session.user_hash, &b.room).await?;
    let target = UserId::parse(b.user_id.as_str()).map_err(|_| AppError::BadRequest("bad user id".to_string()))?;
    if c.meta.is_own(target.as_str()) {
        return Err(refused(StatusCode::BAD_REQUEST, CHAT_DIRECT_OWN, "This is you"));
    }
    if !seen_in(&room, &target).await {
        return Err(refused(StatusCode::UNPROCESSABLE_ENTITY, CHAT_DIRECT_NOT_IN_ROOM, "This person is not in this chat"));
    }
    let bridges = matrix::global().and_then(|m| m.bridges());
    let bot = c.meta.bots_of(&room).await.iter().any(|b| b == target.as_str())
        || bridges.is_some_and(|b| b.configs().any(|cfg| cfg.bot_mxid == target.as_str()));
    if bot {
        return Err(refused(StatusCode::UNPROCESSABLE_ENTITY, CHAT_DIRECT_UNSUPPORTED, "A bridge's bot has no chat of its own"));
    }
    let logins = c.meta.logins(&room).await;
    let _one_at_a_time = dm_lock(&c).await;
    if let Some(found) = existing(&c, &target, &logins).await {
        return Ok(answer(&found, false, true));
    }
    if !b.create {
        return Ok(Json(json!({ "room": null, "created": false, "joined": false })).into_response());
    }
    // A ghost of one of this server's bridges (only the main account's).
    if let Some(cfg) = bridges.and_then(|b| b.bridge_of(target.as_str())) {
        let prov = match (c.account, bridges.and_then(|b| b.provisioner(&cfg.id))) {
            (Account::Main, Some(p)) => p,
            _ => return Err(refused(StatusCode::UNPROCESSABLE_ENTITY, CHAT_DIRECT_UNSUPPORTED, "No bridge to ask for this chat")),
        };
        let mxid = c.client.user_id().map(|u| u.to_string()).ok_or_else(|| AppError::NotFound("Chat is not on".to_string()))?;
        let bridge_failed = |e| login_error(LoginError::Bridge(e));
        let whoami = prov.whoami(&mxid).await.map_err(bridge_failed)?;
        let login = login_for(&whoami, &logins);
        let resp = prov.create_dm(&mxid, target.as_str(), login.as_deref()).await.map_err(bridge_failed)?;
        let rid = resp["dm_room_mxid"]
            .as_str()
            .and_then(|r| RoomId::parse(r).ok())
            .ok_or_else(|| refused(StatusCode::BAD_GATEWAY, CHAT_DIRECT_FAILED, "The bridge gave no chat"))?;
        let was_joined = c.client.get_room(&rid).is_some_and(|r| r.state() == RoomState::Joined);
        let now_joined = was_joined || wait_joined(&c.client, &rid).await;
        remember_dm(&c, &target, &rid);
        return Ok(answer(&rid, !was_joined, now_joined));
    }
    // Someone on a bridge Rave does not run (a bridged room of an external
    // account): an invite would reach the bridge, not the person.
    if c.meta.network(&room).await.is_some_and(|n| n != "matrix") {
        return Err(refused(StatusCode::UNPROCESSABLE_ENTITY, CHAT_DIRECT_UNSUPPORTED, "Rave cannot start this chat"));
    }
    let dm = c
        .client
        .create_dm(&target)
        .await
        .map_err(|e| refused(StatusCode::BAD_GATEWAY, CHAT_DIRECT_FAILED, &e.to_string()))?;
    remember_dm(&c, &target, dm.room_id());
    Ok(answer(dm.room_id(), true, true))
}

/// Whether `target` is or was a member of `room` (any membership the room
/// knows of: someone who wrote there and left counts), asking the
/// homeserver when the store has no member list yet.
async fn seen_in(room: &Room, target: &UserId) -> bool {
    if let Ok(Some(_)) = room.get_member_no_sync(target).await {
        return true;
    }
    if room.heroes().await.iter().any(|h| h.user_id == *target) {
        return true;
    }
    matches!(room.get_member(target).await, Ok(Some(_)))
}

fn answer(room: &RoomId, created: bool, joined: bool) -> Response {
    Json(json!({ "room": room.as_str(), "created": created, "joined": joined })).into_response()
}

/// The user's existing one-to-one chat with `target` on this account, see
/// [`dm_with`] and [`pick_dm`].
pub(crate) async fn existing(c: &UserClient, target: &UserId, logins: &[String]) -> Option<OwnedRoomId> {
    if let Some(rid) = recent_dm(c, target) {
        return Some(rid);
    }
    let mut found = Vec::new();
    for room in c.client.joined_rooms() {
        let targets: Vec<String> = room.direct_targets().into_iter().filter_map(|t| t.into_user_id()).map(|u| u.to_string()).collect();
        let room_type = c.meta.room_type(&room).await;
        let portal = room_type.as_deref() == Some("dm");
        if !portal && !targets.iter().any(|t| t == target.as_str()) {
            continue;
        }
        let member = portal && is_member(&room, target).await;
        if let Some(portal) = dm_with(target.as_str(), &targets, room_type.as_deref(), member) {
            let last = room.latest_event_timestamp().map_or(0, |t| u64::from(t.0));
            found.push(Candidate { room: room.room_id().to_string(), portal, logins: c.meta.logins(&room).await, last });
        }
    }
    pick_dm(found, logins).and_then(|r| RoomId::parse(r).ok())
}

/// Whether `user` is in the room or invited, as the store knows it without
/// loading the members (the room's heroes otherwise).
async fn is_member(room: &Room, user: &UserId) -> bool {
    if let Ok(Some(m)) = room.get_member_no_sync(user).await {
        return matches!(m.membership(), MembershipState::Join | MembershipState::Invite);
    }
    room.heroes().await.iter().any(|h| h.user_id.as_str() == user.as_str())
}

/// Wait (at most [`JOIN_WAIT`]) until the user is in a room a bridge opened,
/// accepting its invite here rather than at the next invite sweep.
pub(crate) async fn wait_joined(client: &Client, id: &RoomId) -> bool {
    let start = Instant::now();
    let mut asked = false;
    loop {
        match client.get_room(id) {
            Some(r) if r.state() == RoomState::Joined => return true,
            Some(r) if r.state() == RoomState::Invited && !asked => {
                asked = true;
                if let Err(e) = r.join().await {
                    tracing::debug!(error = %e, "Matrix: joining a bridge's new chat");
                }
            }
            _ => {}
        }
        if start.elapsed() >= JOIN_WAIT {
            return false;
        }
        tokio::time::sleep(JOIN_POLL).await;
    }
}

/// Whether a room is a one-to-one chat with `target`, and if so whether it
/// is a bridge's DM portal (`Some(true)`): the bridge calls it `dm` and
/// `target` is in it, or (not a bridged group) it is marked direct with
/// `target` alone.
pub fn dm_with(target: &str, direct_targets: &[String], room_type: Option<&str>, member: bool) -> Option<bool> {
    let only_target = matches!(direct_targets, [t] if t == target);
    match room_type {
        Some("dm") if member || direct_targets.iter().any(|t| t == target) => Some(true),
        Some("group_dm") | Some("group") => None,
        _ => only_target.then_some(false),
    }
}

/// A one-to-one chat found: its room, whether it is a bridge's portal, and
/// the user's network logins it belongs to (login keys).
#[derive(Debug, Clone)]
pub struct Candidate {
    pub room: String,
    pub portal: bool,
    pub logins: Vec<String>,
    /// The room's latest event (ms), 0 when not known.
    pub last: u64,
}

/// The chat to open among those with one person: of one of `logins` (the
/// clicked room's; a chat of another of the user's logins is left out when
/// both are known), a bridge's portal before a plain direct room, then the
/// one with the latest activity (two chats with one person: the one with the
/// conversation, not an empty one made by a double click), then the lowest
/// room ID so the choice is stable.
pub fn pick_dm(found: Vec<Candidate>, logins: &[String]) -> Option<String> {
    found
        .into_iter()
        .filter_map(|c| {
            let same = c.logins.iter().any(|l| logins.contains(l));
            let unknown = logins.is_empty() || c.logins.is_empty();
            (same || unknown).then_some(((same, c.portal, c.last), c.room))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
        .map(|(_, room)| room)
}

/// One-to-one chats made in the last [`RECENT_DM_TTL`]: (own user ID,
/// target) → (when, room). A new room is only marked direct, and so found
/// by [`existing`], after the next sync; a second request before that
/// would make another one.
type RecentDms = HashMap<(String, String), (Instant, String)>;
static RECENT_DM: LazyLock<Mutex<RecentDms>> = LazyLock::new(|| Mutex::new(HashMap::new()));
const RECENT_DM_TTL: Duration = Duration::from_secs(10 * 60);

/// Per own user ID: one new one-to-one chat made at a time.
static DM_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn own_id(c: &UserClient) -> String {
    c.client.user_id().map(|u| u.to_string()).unwrap_or_default()
}

/// Held while looking for and making a one-to-one chat, so that two quick
/// requests for the same person do not both make one.
pub(crate) async fn dm_lock(c: &UserClient) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = DM_LOCKS.lock().unwrap().entry(own_id(c)).or_default().clone();
    lock.lock_owned().await
}

/// Notes a one-to-one chat just made with `target`.
pub(crate) fn remember_dm(c: &UserClient, target: &UserId, room: &RoomId) {
    let mut recent = RECENT_DM.lock().unwrap();
    recent.retain(|_, (at, _)| at.elapsed() < RECENT_DM_TTL);
    recent.insert((own_id(c), target.to_string()), (Instant::now(), room.to_string()));
}

/// A one-to-one chat with `target` made in the last minutes that the user
/// has not left.
fn recent_dm(c: &UserClient, target: &UserId) -> Option<OwnedRoomId> {
    let room = recent_lookup(&RECENT_DM.lock().unwrap(), &own_id(c), target.as_str())?;
    let rid = RoomId::parse(room).ok()?;
    c.client.get_room(&rid).filter(|r| matches!(r.state(), RoomState::Joined | RoomState::Invited)).map(|_| rid)
}

fn recent_lookup(recent: &RecentDms, own: &str, target: &str) -> Option<String> {
    recent.get(&(own.to_string(), target.to_string())).filter(|(at, _)| at.elapsed() < RECENT_DM_TTL).map(|(_, room)| room.clone())
}


/// This module's routes (`routes::registry`): signed in, with CSRF; slow ones logged (`matrix::timing`).
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::post;

    Routes::new()
        .route("/chat/direct", post(direct))
        // Slow requests opening a room, with where the time went (#101).
        .layer(axum::middleware::from_fn(crate::matrix::timing::slow_requests))
        .authed()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BO: &str = "@whatsapp_46700000002:chat.example.com";

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn cand(room: &str, portal: bool, logins: &[&str]) -> Candidate {
        Candidate { room: room.to_string(), portal, logins: s(logins), last: 0 }
    }

    #[test]
    fn one_to_one_chats() {
        // A bridge's DM portal with the person in it.
        assert_eq!(dm_with(BO, &[], Some("dm"), true), Some(true));
        assert_eq!(dm_with(BO, &s(&[BO]), Some("dm"), false), Some(true));
        // A portal with someone else.
        assert_eq!(dm_with(BO, &[], Some("dm"), false), None);
        // Groups never, even marked direct.
        assert_eq!(dm_with(BO, &s(&[BO]), Some("group_dm"), true), None);
        assert_eq!(dm_with(BO, &s(&[BO]), Some("group"), true), None);
        // A plain room marked direct with the person alone.
        assert_eq!(dm_with("@bo:example.com", &s(&["@bo:example.com"]), None, false), Some(false));
        assert_eq!(dm_with("@bo:example.com", &s(&["@bo:example.com", "@cy:example.com"]), None, false), None);
        assert_eq!(dm_with("@bo:example.com", &[], None, true), None);
    }

    #[test]
    fn chat_to_open() {
        assert_eq!(pick_dm(vec![], &[]), None);
        // A portal before a plain direct room.
        let found = vec![cand("!b:example.com", false, &[]), cand("!a:example.com", true, &[])];
        assert_eq!(pick_dm(found, &[]).as_deref(), Some("!a:example.com"));
        // The clicked room's login first; another known login never.
        let logins = s(&["whatsapp:46700000000"]);
        let found = vec![
            cand("!other:example.com", true, &["whatsapp:46700000001"]),
            cand("!plain:example.com", false, &[]),
            cand("!mine:example.com", true, &["whatsapp:46700000000"]),
        ];
        assert_eq!(pick_dm(found.clone(), &logins).as_deref(), Some("!mine:example.com"));
        assert_eq!(pick_dm(found[..2].to_vec(), &logins).as_deref(), Some("!plain:example.com"));
        assert_eq!(pick_dm(found[..1].to_vec(), &logins), None);
        // Ties: the lowest room ID.
        let found = vec![cand("!z:example.com", true, &[]), cand("!a:example.com", true, &[])];
        assert_eq!(pick_dm(found, &[]).as_deref(), Some("!a:example.com"));
        // Two plain chats with one person: the one with the conversation, not the empty one.
        let talked = Candidate { last: 1_800_000_000_000, ..cand("!z:example.com", false, &[]) };
        let found = vec![talked, cand("!a:example.com", false, &[])];
        assert_eq!(pick_dm(found, &[]).as_deref(), Some("!z:example.com"));
    }

    #[test]
    fn a_chat_just_made_is_found_for_ten_minutes() {
        let mut recent = HashMap::new();
        recent.insert(("@me:example.com".to_string(), "@bo:example.com".to_string()), (Instant::now(), "!new:example.com".to_string()));
        assert_eq!(recent_lookup(&recent, "@me:example.com", "@bo:example.com").as_deref(), Some("!new:example.com"));
        assert_eq!(recent_lookup(&recent, "@me:example.com", "@cy:example.com"), None);
        assert_eq!(recent_lookup(&recent, "@other:example.com", "@bo:example.com"), None, "another account's");
        let old = Instant::now().checked_sub(RECENT_DM_TTL + Duration::from_secs(1));
        if let Some(old) = old {
            recent.insert(("@me:example.com".to_string(), "@bo:example.com".to_string()), (old, "!new:example.com".to_string()));
            assert_eq!(recent_lookup(&recent, "@me:example.com", "@bo:example.com"), None, "too old");
        }
    }
}
