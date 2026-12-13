//! Settings → Security → Sessions and devices.
//!
//! - `GET /api/auth/sessions`: where this mailbox is signed in.
//! - `DELETE /api/auth/sessions/{id}`: sign one of them out.
//! - `POST /api/auth/sessions/sign-out-others`: sign out all but this one.
//! - `GET /api/push/devices`, `DELETE /api/push/devices/{id}`: push subscriptions
//!   and devices running the app.
//!
//! Sessions live in the session store (memory, plus encrypted files with
//! SESSION_PERSIST, which can only be opened with the token in the browser's
//! cookie). The per-user `sessions` table (V061) describes them under an opaque
//! id, a hash of the token, so they can be listed and signed out also while
//! their browser has not come back after a restart. Tokens never leave the
//! server; only sessions of the signed-in mailbox are listed or touched.

use std::sync::Arc;

use axum::extract::Path;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::auth::session::{SessionState, SessionStore};
use crate::db;
use crate::db::sessions::SessionRow;
use crate::error::AppError;

/// What is recorded about the browser of a sign-in. Also an extractor: the
/// user agent and the client address (see [`super::ClientIp`]).
#[derive(Debug, Clone)]
pub(crate) struct ClientInfo {
    pub user_agent: String,
    pub ip: String,
}

impl ClientInfo {
    pub(crate) fn new(headers: &HeaderMap, ip: std::net::IpAddr) -> Self {
        let user_agent = headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .chars()
            .take(512)
            .collect();
        Self { user_agent, ip: ip.to_string() }
    }
}

/// [`ClientInfo`] with the address itself (for logging failed sign-ins).
pub(crate) struct Client {
    pub addr: std::net::IpAddr,
    pub info: ClientInfo,
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Client {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, state: &S) -> Result<Self, Self::Rejection> {
        let super::ClientIp(addr) = super::ClientIp::from_request_parts(parts, state).await?;
        Ok(Client { addr, info: ClientInfo::new(&parts.headers, addr) })
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Record a new sign-in (after `add_account_to_browser`). Failure only costs
/// the description, so it is logged, not returned.
pub(crate) async fn record_sign_in(
    store: &SessionStore,
    db_pool_manager: &db::pool::DbPoolManager,
    user_hash: &str,
    token: &str,
    client: &ClientInfo,
) {
    let t = now();
    let row = SessionRow {
        id: SessionStore::public_id(token),
        // The b4b-api session an SSO sign-in came from (routes/sso.rs), so
        // its revocation can find this row; `None` for a direct sign-in.
        sid: store.sid_of(token),
        file: store.persisted_file(token),
        user_agent: client.user_agent.clone(),
        ip: client.ip.clone(),
        created_at: Some(t),
        last_active: t,
    };
    if let Err(e) = db::pool::with_user_db(db_pool_manager, user_hash, move |c| db::sessions::insert(c, &row)).await {
        tracing::warn!(error = %e, "Could not record the session");
    }
    // A sign-in brings a working mail login: AI agents suspended after the
    // mail server rejected the kept one work again (see `crate::mcp`).
    if let Err(e) = db::pool::with_user_db(db_pool_manager, user_hash, db::mcp_audit::clear_suspension).await {
        tracing::warn!(error = %e, "Could not lift the AI agents' suspension");
    }
}

/// The browser of the current session opened the app (`GET /api/auth/session`):
/// note its user agent and address, and add a row for a session signed in
/// before rows were kept.
pub(crate) async fn record_seen(
    store: &SessionStore,
    db_pool_manager: &db::pool::DbPoolManager,
    session: &SessionState,
    headers: &HeaderMap,
    client: &ClientInfo,
) {
    let Some(token) = current_token(session, headers) else { return };
    let id = SessionStore::public_id(&token);
    let file = store.persisted_file(&token);
    let sid = store.sid_of(&token);
    let (ua, ip, t) = (client.user_agent.clone(), client.ip.clone(), now());
    let saved = db::pool::with_user_db(db_pool_manager, &session.user_hash, move |c| {
        db::sessions::seen(c, &id, sid.as_deref(), file.as_deref(), &ua, &ip, t)
    })
    .await;
    if let Err(e) = saved {
        tracing::warn!(error = %e, "Could not record the session");
    }
}

/// The token of the request's own session, from its cookie.
fn current_token(session: &SessionState, headers: &HeaderMap) -> Option<String> {
    crate::auth::middleware::session_cookies(headers)
        .into_iter()
        .find(|(account, _)| account == &session.account_id)
        .map(|(_, token)| token)
}

#[derive(Debug, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub user_agent: String,
    pub ip: String,
    /// Unix seconds; null when not known.
    pub created_at: Option<i64>,
    pub last_active: i64,
    pub current: bool,
}

/// A session that can still be used: in memory, or persisted and restorable.
struct Alive {
    id: String,
    file: Option<String>,
    last_active: i64,
    /// In memory (signed out through the store) rather than only on disk.
    in_memory: bool,
}

/// The mailbox's sessions that are still alive, joined with their rows.
/// Rows of sessions that ended (signed out, expired, lost in a restart
/// without SESSION_PERSIST) are deleted on the way.
async fn alive_sessions(
    store: &SessionStore,
    db_pool_manager: &db::pool::DbPoolManager,
    user_hash: &str,
) -> Result<Vec<(Alive, Option<SessionRow>)>, AppError> {
    let rows = db::pool::with_user_db(db_pool_manager, user_hash, db::sessions::list)
        .await
        .map_err(AppError::InternalError)?;
    let live = store.user_sessions(user_hash);

    let mut out: Vec<(Alive, Option<SessionRow>)> = Vec::new();
    let mut dead: Vec<String> = Vec::new();
    for row in rows {
        if let Some(l) = live.iter().find(|l| l.id == row.id) {
            let alive = Alive { id: l.id.clone(), file: l.file.clone(), last_active: l.last_active, in_memory: true };
            out.push((alive, Some(row)));
        } else if let Some(last) = row.file.as_deref().and_then(|f| store.persisted_last_active(f)) {
            let alive = Alive { id: row.id.clone(), file: row.file.clone(), last_active: last, in_memory: false };
            out.push((alive, Some(row)));
        } else {
            dead.push(row.id);
        }
    }
    for l in live {
        if !out.iter().any(|(a, _)| a.id == l.id) {
            out.push((Alive { id: l.id, file: l.file, last_active: l.last_active, in_memory: true }, None));
        }
    }
    if !dead.is_empty() {
        let _ = db::pool::with_user_db(db_pool_manager, user_hash, move |c| db::sessions::delete(c, &dead)).await;
    }
    out.sort_by_key(|(a, _)| std::cmp::Reverse(a.last_active));
    Ok(out)
}

/// Sign out one alive session: from memory and disk, and forget its row.
async fn sign_out(store: &SessionStore, db_pool_manager: &db::pool::DbPoolManager, user_hash: &str, alive: &Alive) {
    let removed = alive.in_memory && store.revoke(user_hash, &alive.id);
    if !removed && let Some(file) = &alive.file {
        store.delete_persisted(file);
    }
    let ids = vec![alive.id.clone()];
    let _ = db::pool::with_user_db(db_pool_manager, user_hash, move |c| db::sessions::delete(c, &ids)).await;
}

/// `GET /api/auth/sessions`
pub async fn list_sessions(
    Extension(session): Extension<SessionState>,
    Extension(store): Extension<Arc<SessionStore>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let current = current_token(&session, &headers).map(|t| SessionStore::public_id(&t));
    let sessions: Vec<SessionInfo> = alive_sessions(&store, &db_pool_manager, &session.user_hash)
        .await?
        .into_iter()
        .map(|(alive, row)| SessionInfo {
            current: current.as_deref() == Some(alive.id.as_str()),
            user_agent: row.as_ref().map(|r| r.user_agent.clone()).unwrap_or_default(),
            ip: row.as_ref().map(|r| r.ip.clone()).unwrap_or_default(),
            created_at: row.as_ref().and_then(|r| r.created_at),
            last_active: alive.last_active,
            id: alive.id,
        })
        .collect();
    Ok(Json(serde_json::json!({ "sessions": sessions })).into_response())
}

/// `DELETE /api/auth/sessions/{id}`: sign out another session of this mailbox.
/// The current one signs out with the normal sign-out.
pub async fn revoke_session(
    Extension(session): Extension<SessionState>,
    Extension(store): Extension<Arc<SessionStore>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let current = current_token(&session, &headers).map(|t| SessionStore::public_id(&t));
    if current.as_deref() == Some(id.as_str()) {
        return Err(AppError::BadRequest("Use Sign out to end this session".to_string()));
    }
    let all = alive_sessions(&store, &db_pool_manager, &session.user_hash).await?;
    let Some((alive, _)) = all.iter().find(|(a, _)| a.id == id) else {
        return Err(AppError::NotFound("No such session".to_string()));
    };
    sign_out(&store, &db_pool_manager, &session.user_hash, alive).await;
    tracing::info!("Session signed out from another device");
    Ok(Json(serde_json::json!({ "status": "signed_out" })).into_response())
}

/// `POST /api/auth/sessions/sign-out-others`
pub async fn revoke_other_sessions(
    Extension(session): Extension<SessionState>,
    Extension(store): Extension<Arc<SessionStore>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let current = current_token(&session, &headers).map(|t| SessionStore::public_id(&t));
    let n = sign_out_others(&store, &db_pool_manager, &session.user_hash, current.as_deref()).await?;
    tracing::info!(sessions = n, "Other sessions signed out");
    Ok(Json(serde_json::json!({ "signed_out": n })).into_response())
}

/// Sign out every session of the mailbox except `keep`. Returns how many.
pub(crate) async fn sign_out_others(
    store: &SessionStore,
    db_pool_manager: &db::pool::DbPoolManager,
    user_hash: &str,
    keep: Option<&str>,
) -> Result<usize, AppError> {
    let all = alive_sessions(store, db_pool_manager, user_hash).await?;
    let mut n = 0;
    for (alive, _) in all.iter().filter(|(a, _)| Some(a.id.as_str()) != keep) {
        sign_out(store, db_pool_manager, user_hash, alive).await;
        n += 1;
    }
    Ok(n)
}

/// Opaque id of a push subscription (the endpoint is a capability URL and
/// stays on the server).
fn device_id_of(endpoint: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"rav-push-device\n");
    h.update(endpoint.as_bytes());
    h.finalize()[..12].iter().map(|b| format!("{b:02x}")).collect()
}

/// The list id of a device running the app.
pub fn native_list_id(device_id: &str) -> String {
    device_id_of(&format!("native:{device_id}"))
}

#[derive(Debug, Serialize)]
pub struct PushDevice {
    pub id: String,
    /// Host of the push service (tells the browser family apart); "app" for
    /// a device running the app.
    pub service: String,
    pub created_at: i64,
    /// The subscription of the browser making the request (X-Push-Endpoint),
    /// or the app device making it (X-Native-Device).
    pub current: bool,
    /// The app's device name ("Pixel 8"); browsers have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// "android" for a device running the app.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

/// `GET /api/push/devices`
pub async fn list_push_devices(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let mine = headers.get("x-push-endpoint").and_then(|v| v.to_str().ok()).map(str::to_string);
    let mine_native = headers.get("x-native-device").and_then(|v| v.to_str().ok()).map(str::to_string);
    let (rows, native) = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |c| {
        Ok((db::push::list_devices(c)?, db::push::list_native(c)?))
    })
    .await
    .map_err(AppError::InternalError)?;
    let mut devices: Vec<PushDevice> = rows
        .into_iter()
        .map(|(endpoint, created_at)| PushDevice {
            id: device_id_of(&endpoint),
            service: reqwest::Url::parse(&endpoint)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_default(),
            created_at,
            current: mine.as_deref() == Some(endpoint.as_str()),
            name: None,
            platform: None,
        })
        .collect();
    devices.extend(native.into_iter().map(|d| PushDevice {
        id: native_list_id(&d.device_id),
        service: "app".to_string(),
        created_at: d.created_at,
        current: mine_native.as_deref() == Some(d.device_id.as_str()),
        name: Some(d.name),
        platform: Some(d.platform),
    }));
    devices.sort_by_key(|d| d.created_at);
    Ok(Json(serde_json::json!({ "devices": devices })).into_response())
}

/// `DELETE /api/push/devices/{id}`: stop push notifications to that device.
pub async fn remove_push_device(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let (rows, native) = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |c| {
        Ok((db::push::list_devices(c)?, db::push::list_native(c)?))
    })
    .await
    .map_err(AppError::InternalError)?;
    if let Some(d) = native.into_iter().find(|d| native_list_id(&d.device_id) == id) {
        match crate::web_push::global() {
            Some(push) => push.unregister_native(&session.user_hash, &d.device_id).await.map_err(AppError::InternalError)?,
            None => {
                db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |c| db::push::delete_native(c, &d.device_id))
                    .await
                    .map_err(AppError::InternalError)?;
            }
        }
        return Ok(Json(serde_json::json!({ "status": "removed" })).into_response());
    }
    let Some((endpoint, _)) = rows.into_iter().find(|(e, _)| device_id_of(e) == id) else {
        return Err(AppError::NotFound("No such device".to_string()));
    };
    match crate::web_push::global() {
        // Through the push service, so it keeps its list of users right.
        Some(push) => push.unsubscribe(&session.user_hash, &endpoint).await.map_err(AppError::InternalError)?,
        None => {
            db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |c| db::push::delete_subscription(c, &endpoint))
                .await
                .map_err(AppError::InternalError)?;
        }
    }
    Ok(Json(serde_json::json!({ "status": "removed" })).into_response())
}
