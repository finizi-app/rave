//! Machine-to-machine endpoints for the Iris service.
//!
//! These routes are not part of the browser API: every call must carry the
//! service token from `RAVE_INTERNAL_TOKEN`. Message reads take the workspace
//! login and password from `X-Iris-Login` / `X-Iris-Password` and log in to the
//! local Dovecot only; the customer mailbox is never touched.
//!
//! Iris (finizi-app/iris) calls these endpoints for raw `.eml` bytes and
//! attachment bytes, which MCP does not expose.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::json;

use crate::auth::app_tokens;
use crate::auth::session::{AccountSession, AuthMethod, SessionStore};
use crate::config::AppConfig;
use crate::db::app_tokens as token_store;
use crate::db::server::{self, with_server_db};
use crate::routes::AppServices;
use crate::routes::admin::directory_error;
use crate::routes::fetch_accounts::{self as fetch_accounts, AccountInput};
use crate::imap::client::ImapClient;
use crate::imap::types::ImapCredentials;

pub fn router() -> Router {
    Router::new()
        .route("/messages/{folder}/{uid}/raw", get(raw_message))
        .route(
            "/messages/{folder}/{uid}/attachments/{index}",
            get(attachment),
        )
        .route("/workspaces", axum::routing::post(create_workspace))
        .route(
            "/workspaces/{login}",
            axum::routing::delete(delete_workspace),
        )
        .route(
            "/workspaces/{login}/mcp-token",
            axum::routing::post(rotate_token),
        )
        .route(
            "/fetch-accounts",
            get(list_fetch_accounts).post(create_fetch_account),
        )
        .route(
            "/workspaces/{login}/chat",
            get(chat_state).post(chat_connect),
        )
        .route("/sessions/revoke", axum::routing::post(revoke_sessions))
}

/// `POST /internal/sessions/revoke {session_id}` (contract S6): sign out
/// every Rave session opened from that b4b-api session. Iris calls this when
/// that session is signed out or revoked on the b4b side.
#[derive(Debug, Deserialize)]
struct RevokeSessions {
    session_id: String,
}

async fn revoke_sessions(
    Extension(store): Extension<Arc<SessionStore>>,
    Extension(db_pool_manager): Extension<Arc<crate::db::pool::DbPoolManager>>,
    headers: HeaderMap,
    Json(body): Json<RevokeSessions>,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let sid = body.session_id.trim().to_string();
    if sid.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"code": "missing_session_id"}))).into_response();
    }
    let revoked = store.remove_by_sid(&sid);
    for (token, user_hash) in &revoked {
        // The recorded row goes with the session (Settings → Security).
        let ids = vec![SessionStore::public_id(token)];
        let (store, user_hash) = (store.clone(), user_hash.clone());
        let _ = crate::db::pool::with_user_db(&db_pool_manager, &user_hash, move |c| crate::db::sessions::delete(c, &ids)).await;
        // As a sign-out here: push and the background login stop for this
        // browser, and for the mailbox once no session of it is left.
        crate::routes::auth::drop_push(&store, &user_hash, &headers).await;
        if !store.has_user_sessions(&user_hash) {
            if let Some(watch) = crate::realtime::background::global() {
                watch.forget(&user_hash).await;
            }
            if let Some(fetch) = crate::fetch::global() {
                fetch.forget_session(&user_hash);
            }
        }
    }
    tracing::info!(sid = %sid, sessions = revoked.len(), "Sessions revoked by their b4b session");
    Json(json!({ "revoked": revoked.len() })).into_response()
}

fn authorize(headers: &HeaderMap) -> Result<(), Box<Response>> {
    let Ok(expected) = std::env::var("RAVE_INTERNAL_TOKEN") else {
        return Err(boxed(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"code": "internal_disabled", "message": "RAVE_INTERNAL_TOKEN is not configured"})),
            )
                .into_response(),
        ));
    };
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let Some(supplied) = supplied else {
        return Err(boxed(
            (StatusCode::UNAUTHORIZED, Json(json!({"code": "unauthorized"}))).into_response(),
        ));
    };
    if !constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
        return Err(boxed(
            (StatusCode::UNAUTHORIZED, Json(json!({"code": "unauthorized"}))).into_response(),
        ));
    }
    Ok(())
}

fn boxed(response: Response) -> Box<Response> {
    Box::new(response)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

fn credentials(
    config: &AppConfig,
    headers: &HeaderMap,
) -> Result<ImapCredentials, Box<Response>> {
    let login = headers
        .get("x-iris-login")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let password = headers
        .get("x-iris-password")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let (Some(email), Some(password)) = (login, password) else {
        return Err(boxed(
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"code": "missing_login", "message": "X-Iris-Login and X-Iris-Password are required"})),
            )
                .into_response(),
        ));
    };
    let Some(host) = config.imap_host.clone() else {
        return Err(boxed(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"code": "imap_not_configured"})),
            )
                .into_response(),
        ));
    };
    Ok(ImapCredentials {
        host,
        port: config.imap_port,
        tls: config.tls_enabled,
        email,
        password,
    })
}

async fn raw_message(
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(imap): Extension<Arc<dyn ImapClient>>,
    Path((folder, uid)): Path<(String, u32)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let creds = match credentials(&config, &headers) {
        Ok(creds) => creds,
        Err(response) => return *response,
    };
    match imap.fetch_raw_bytes(&creds, &folder, uid).await {
        Ok(payload) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "message/rfc822")
            .header(header::CONTENT_DISPOSITION, "attachment; filename=\"message.eml\"")
            .header("x-content-type-options", "nosniff")
            .body(axum::body::Body::from(payload))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(error) => upstream_error(error),
    }
}

async fn attachment(
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(imap): Extension<Arc<dyn ImapClient>>,
    Path((folder, uid, index)): Path<(String, u32, usize)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let creds = match credentials(&config, &headers) {
        Ok(creds) => creds,
        Err(response) => return *response,
    };
    let want = |_: &str, _: Option<&str>, _: u64| true;
    match imap.fetch_attachments(&creds, &folder, uid, &want).await {
        Ok(attachments) => {
            let Some(part) = attachments.get(index) else {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"code": "attachment_not_found"})),
                )
                    .into_response();
            };
            let filename = part.filename.clone().unwrap_or_else(|| format!("attachment-{index}"));
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, part.content_type.clone())
                .header("x-filename", sanitize_filename(&filename))
                .header("x-content-type-options", "nosniff")
                .body(axum::body::Body::from(part.data.clone()))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(error) => upstream_error(error),
    }
}

fn upstream_error(error: impl std::fmt::Display) -> Response {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({"code": "upstream", "message": error.to_string()})),
    )
        .into_response()
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '"' | '\\' | '\r' | '\n'))
        .take(200)
        .collect()
}


#[derive(Debug, Deserialize)]
struct CreateWorkspace {
    login: String,
    #[serde(default)]
    scopes: Option<String>,
}

const DEFAULT_SCOPES: &str = "mail.read mail.organize settings.read";

async fn create_workspace(
    Extension(config): Extension<Arc<AppConfig>>,
    services: AppServices,
    headers: HeaderMap,
    Json(body): Json<CreateWorkspace>,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    if !config.mcp_enabled {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"code": "mcp_disabled", "message": "AI agents (MCP) are turned off"})),
        )
            .into_response();
    }
    let login = body.login.trim().to_lowercase();
    let scope = match mcp_scope(body.scopes.as_deref().unwrap_or(DEFAULT_SCOPES)) {
        Ok(scope) => scope,
        Err(message) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"code": "bad_scope", "message": message})))
                .into_response();
        }
    };
    let password = random_password();
    let input = json!({"op": "add", "username": login, "password": password});
    if let Err(error) = crate::routes::admin::directory(&config, input).await {
        return directory_error(error);
    }
    let user_hash = config.user_hash(&login);
    let (l, h) = (login.clone(), user_hash.clone());
    let recorded = with_server_db(&services.server_db, move |c| {
        server::add_user(c, &l, &h, "iris", chrono::Utc::now().timestamp())?;
        server::set_must_change(c, &l, &h, false)?;
        server::set_disabled(c, &l, &h, None)
    })
    .await;
    if let Err(error) = recorded {
        tracing::error!(error = %error, "could not record the Iris workspace user");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"code": "user_directory_failed"})),
        )
            .into_response();
    }
    let token = match mint_workspace_token(&services, &login, &user_hash, &login, &scope).await {
        Ok(token) => token,
        Err(message) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"code": "token_failed", "message": message})),
            )
                .into_response();
        }
    };
    tracing::info!(login, "Iris workspace created");
    (
        StatusCode::CREATED,
        Json(json!({"password": password, "mcp_token": token})),
    )
        .into_response()
}

async fn delete_workspace(
    services: AppServices,
    headers: HeaderMap,
    Path(login): Path<String>,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let login = login.trim().to_lowercase();
    let user_hash = config_user_hash(&services, &login).await;
    let input = json!({"op": "delete", "username": login});
    if let Err(error) = crate::routes::admin::directory(&services.config, input).await {
        return directory_error(error);
    }
    if let Some(user_hash) = user_hash {
        let (db_handle, hash) = (services.server_db.clone(), user_hash.clone());
        let revoke = with_server_db(&db_handle, move |c| {
            token_store::revoke_user(c, &hash)?;
            server::forget_user(c, &hash)
        })
        .await;
        if let Err(error) = revoke {
            tracing::warn!(login, error = %error, "could not revoke workspace tokens");
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn rotate_token(
    services: AppServices,
    headers: HeaderMap,
    Path(login): Path<String>,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let login = login.trim().to_lowercase();
    let Some(user_hash) = config_user_hash(&services, &login).await else {
        return (StatusCode::NOT_FOUND, Json(json!({"code": "user_not_found"}))).into_response();
    };
    let (db_handle, hash) = (services.server_db.clone(), user_hash.clone());
    if let Err(error) = with_server_db(&db_handle, move |c| token_store::revoke_user_mcp(c, &hash))
        .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"code": "token_failed", "message": error})),
        )
            .into_response();
    }
    let scope = match mcp_scope(DEFAULT_SCOPES) {
        Ok(scope) => scope,
        Err(message) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"code": "bad_scope", "message": message})))
                .into_response();
        }
    };
    match mint_workspace_token(&services, &login, &user_hash, "iris-rotated", &scope).await {
        Ok(token) => Json(json!({"mcp_token": token})).into_response(),
        Err(message) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"code": "token_failed", "message": message})),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct CreateFetchAccount {
    login: String,
    password: String,
    account: AccountInput,
}

async fn create_fetch_account(
    Extension(config): Extension<Arc<AppConfig>>,
    services: AppServices,
    headers: HeaderMap,
    Json(body): Json<CreateFetchAccount>,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let login = body.login.trim().to_lowercase();
    let Some(user_hash) = config_user_hash(&services, &login).await else {
        return (StatusCode::NOT_FOUND, Json(json!({"code": "user_not_found"}))).into_response();
    };
    let Some(fetch) = services.fetch.clone() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"code": "fetch_disabled", "message": "CONNECTED accounts are turned off"})),
        )
            .into_response();
    };
    let mut folder_key = [0u8; 32];
    rand::rng().fill_bytes(&mut folder_key);
    let session = AccountSession {
        account_id: format!("iris-{login}"),
        email: login.clone(),
        password: body.password,
        user_hash: user_hash.clone(),
        imap_host: config.imap_host.clone().unwrap_or_default(),
        imap_port: config.imap_port,
        imap_tls: config.tls_enabled,
        smtp_host: config.smtp_host.clone().unwrap_or_default(),
        smtp_port: config.smtp_port,
        smtp_tls: config.tls_enabled,
        created_at: chrono::Utc::now().timestamp_millis(),
        last_accessed: std::time::Instant::now(),
        timeout_override: None,
        folder_key,
        auth_method: AuthMethod::Password,
        local_step_up: None,
        // A machine-to-machine session belongs to no b4b session.
        sid: None,
    };
    match fetch_accounts::create_account(&fetch, &config, &services.smtp_client, &session, body.account).await {
        Ok(response) => {
            tracing::info!(login, "Iris added a connected account");
            response
        }
        Err(error) => error.into_response(),
    }
}

async fn list_fetch_accounts(
    services: AppServices,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let Some(login) = query.get("login").map(|l| l.trim().to_lowercase()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"code": "missing_login"}))).into_response();
    };
    let Some(user_hash) = config_user_hash(&services, &login).await else {
        return (StatusCode::NOT_FOUND, Json(json!({"code": "user_not_found"}))).into_response();
    };
    match crate::routes::fetch_accounts::list_views(&services.db_pool_manager, &user_hash, None).await {
        Ok(accounts) => Json(json!({"accounts": accounts})).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"code": "db_error", "message": error})),
        )
            .into_response(),
    }
}

async fn config_user_hash(services: &AppServices, login: &str) -> Option<String> {
    let handle = services.server_db.clone();
    let login = login.to_string();
    with_server_db(&handle, move |c| server::get_user(c, &login))
        .await
        .ok()
        .flatten()
        .map(|user| user.user_hash)
}

// --- Chat provisioning -----------------------------------------------------
//
// Iris needs a workspace's Matrix user id to bridge a network into Rave chat.
// The browser API can turn chat on too (`POST /api/chat/connect/internal`),
// but only with a session cookie, and a service cannot use one once cookies
// are `Secure`: the public origin is https while the service reaches Rave over
// plain http, so a conforming client never sends the cookie back.

/// `GET /internal/workspaces/{login}/chat`: whether chat is on for the
/// workspace, and its Matrix user id.
async fn chat_state(services: AppServices, headers: HeaderMap, Path(login): Path<String>) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let login = login.trim().to_lowercase();
    let Some(user_hash) = config_user_hash(&services, &login).await else {
        return (StatusCode::NOT_FOUND, Json(json!({"code": "user_not_found"}))).into_response();
    };
    chat_state_impl(&user_hash).await
}

/// `POST /internal/workspaces/{login}/chat`: turn chat on for the workspace
/// (idempotent) and return its Matrix user id.
async fn chat_connect(services: AppServices, headers: HeaderMap, Path(login): Path<String>) -> Response {
    if let Err(response) = authorize(&headers) {
        return *response;
    }
    let login = login.trim().to_lowercase();
    let Some(user_hash) = config_user_hash(&services, &login).await else {
        return (StatusCode::NOT_FOUND, Json(json!({"code": "user_not_found"}))).into_response();
    };
    chat_connect_impl(&services.config, &user_hash, &login).await
}

#[cfg(feature = "matrix")]
async fn chat_user_id(user_hash: &str) -> Option<String> {
    crate::matrix::global()?
        .get(user_hash)
        .await
        .and_then(|c| c.client.user_id().map(|id| id.to_string()))
}

#[cfg(feature = "matrix")]
async fn chat_state_impl(user_hash: &str) -> Response {
    let user_id = chat_user_id(user_hash).await;
    (
        StatusCode::OK,
        Json(json!({"connected": user_id.is_some(), "user_id": user_id})),
    )
        .into_response()
}

#[cfg(not(feature = "matrix"))]
async fn chat_state_impl(_user_hash: &str) -> Response {
    chat_unavailable()
}

#[cfg(feature = "matrix")]
async fn chat_connect_impl(config: &AppConfig, user_hash: &str, login: &str) -> Response {
    let Some(manager) = crate::matrix::global() else {
        return chat_unavailable();
    };
    if let Some(user_id) = chat_user_id(user_hash).await {
        return (StatusCode::OK, Json(json!({"connected": true, "user_id": user_id}))).into_response();
    }
    // Provision the user database BEFORE the Matrix client starts: the
    // client's background tasks open it through the pool, which does not run
    // migrations for a brand-new file. Without this, a workspace that never
    // signed in through a browser gets an empty db.sqlite and can never sign
    // in afterwards (the two-step check reads it before provisioning runs).
    if let Err(message) = crate::auth::user_data::provision_user_data(&config.data_dir, user_hash) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"code": "chat_provision_failed", "message": message})),
        )
            .into_response();
    }
    match manager.connect_internal(user_hash, login).await {
        Ok(user_id) => (StatusCode::OK, Json(json!({"connected": true, "user_id": user_id}))).into_response(),
        Err(message) => {
            // Another caller turned it on in between: read the id again.
            if let Some(user_id) = chat_user_id(user_hash).await {
                return (StatusCode::OK, Json(json!({"connected": true, "user_id": user_id}))).into_response();
            }
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"code": "chat_connect_failed", "message": message})),
            )
                .into_response()
        }
    }
}

#[cfg(not(feature = "matrix"))]
async fn chat_connect_impl(_config: &AppConfig, _user_hash: &str, _login: &str) -> Response {
    chat_unavailable()
}


fn chat_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"code": "chat_unavailable", "message": "this server has no chat server of its own"})),
    )
        .into_response()
}

fn mcp_scope(scopes: &str) -> Result<String, String> {
    let requested: Vec<String> = scopes.split_whitespace().map(str::to_string).collect();
    app_tokens::mcp_scope_list(&requested)
}

async fn mint_workspace_token(
    services: &AppServices,
    login: &str,
    user_hash: &str,
    name: &str,
    scope: &str,
) -> Result<String, String> {
    let minted = app_tokens::mint();
    let (id, token, hash, name, scope, login, user_hash) = (
        minted.id.clone(),
        minted.token.clone(),
        minted.secret_sha256,
        name.to_string(),
        scope.to_string(),
        login.to_string(),
        user_hash.to_string(),
    );
    let now = chrono::Utc::now().timestamp();
    let handle = services.server_db.clone();
    let created = with_server_db(&handle, move |c| {
        let row = token_store::NewToken {
            id: &id,
            user_hash: &user_hash,
            login: &login,
            name: &name,
            scope: &scope,
            secret_sha256: &hash,
            created_at: now,
        };
        token_store::create(c, &row, app_tokens::MAX_PER_USER)
    })
    .await?;
    if !created {
        return Err(format!("at most {} app tokens per user", app_tokens::MAX_PER_USER));
    }
    Ok(token)
}

fn random_password() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect()
}
