use std::sync::Arc;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Deserialize;

use crate::auth::imap_auth::{self, AuthResult};
use crate::auth::session::{AuthMethod, ServerEndpoint, SessionState};
use crate::auth::user_data;
use crate::config::AppConfig;
use crate::db;
use crate::mfa::crypto::MfaCrypto;
use crate::mfa::passkey::{self, PasskeyService};
use crate::mfa::second_factor::{self, Purpose, SecondFactorError};
use crate::mfa::totp;
use crate::users::login_case::{self, Scope};

/// Local password/TOTP/passkey controls cannot safely wrap an SSO session's
/// sealed mailbox marker as if it were a password. Point the user at their
/// identity provider or at a password sign-in instead.
fn refuse_oidc_session(session: &SessionState) -> Option<Response> {
    (session.auth_method == AuthMethod::Oidc).then(|| {
        super::auth::json_error(
            StatusCode::FORBIDDEN,
            crate::error::codes::SSO_SESSION,
            "Local sign-in factors are not available while signed in with single sign-on. Sign in with your password to manage them.",
        )
    })
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

/// `GET /api/mfa/status`
pub async fn status(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Response {
    let result = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |conn| {
        let totp_enabled = db::mfa::is_totp_enrolled(conn).unwrap_or(false);
        let passkey_count = db::mfa::list_passkeys_info(conn).map(|v| v.len()).unwrap_or(0);
        let passkey_only = db::mfa::get_mfa_settings(conn)
            .map(|s| s.passkey_only)
            .unwrap_or(false);
        let second_factor_count = db::mfa::count_second_factor_keys(conn).unwrap_or(0);
        Ok((totp_enabled, passkey_count, passkey_only, second_factor_count))
    })
    .await;

    let (totp_enabled, passkey_count, passkey_only, second_factor_count) = match result {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "mfa/status: failed to open user DB");
            return internal_error();
        }
    };

    (
        StatusCode::OK,
        [("content-type", "application/json")],
        serde_json::json!({
            "totp_enabled": totp_enabled,
            "passkey_count": passkey_count,
            "passkey_only": passkey_only,
            "second_factor_count": second_factor_count,
        })
        .to_string(),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// TOTP
// ---------------------------------------------------------------------------

/// `POST /api/mfa/totp/setup`
pub async fn totp_setup(Extension(session): Extension<SessionState>) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    let secret = match totp::generate_secret() {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "totp/setup: secret generation failed");
            return internal_error();
        }
    };

    let url = match totp::get_url(&secret, &session.email, "Rave Mail") {
        Ok(u) => u,
        Err(e) => {
            tracing::error!(error = %e, "totp/setup: URL generation failed");
            return internal_error();
        }
    };

    (
        StatusCode::OK,
        [("content-type", "application/json")],
        serde_json::json!({ "secret": secret, "url": url }).to_string(),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct TotpConfirmRequest {
    pub secret: String,
    pub code: String,
}

/// `POST /api/mfa/totp/confirm`
pub async fn totp_confirm(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Extension(mfa_crypto): Extension<Arc<MfaCrypto>>,
    Json(body): Json<TotpConfirmRequest>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    if body.secret.trim().is_empty() || body.code.trim().is_empty() {
        return bad_request("Secret and code are required");
    }

    enum ConfirmOutcome {
        Enrolled,
        LockedOut,
        Invalid,
        Ok,
    }

    let secret = body.secret.clone();
    let code = body.code.clone();
    let result = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        // Replacing the authenticator goes through removing it (with a
        // re-authentication), never silently over the old one.
        if db::mfa::is_totp_enrolled(conn)? {
            return Ok(ConfirmOutcome::Enrolled);
        }
        if totp::is_locked_out(conn)? {
            return Ok(ConfirmOutcome::LockedOut);
        }

        let valid = totp::verify_and_record(conn, &secret, &code)?;
        if !valid {
            return Ok(ConfirmOutcome::Invalid);
        }

        let (encrypted, nonce) = mfa_crypto
            .encrypt(secret.as_bytes())
            .map_err(|e| e.to_string())?;
        db::mfa::upsert_totp_secret(conn, &encrypted, &nonce)?;
        Ok(ConfirmOutcome::Ok)
    })
    .await;

    match result {
        Ok(ConfirmOutcome::Enrolled) => {
            return super::auth::json_error(
                StatusCode::CONFLICT,
                crate::error::codes::TOTP_ALREADY_ENROLLED,
                "An authenticator app is set up already. Remove it first.",
            );
        }
        Ok(ConfirmOutcome::LockedOut) => return unauthorized_response(),
        Ok(ConfirmOutcome::Invalid) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                [("content-type", "application/json")],
                serde_json::json!({
                    "error": {
                        "code": "INVALID_CODE",
                        "message": "The code is incorrect. Check your authenticator app and try again.",
                        "status": 422
                    }
                })
                .to_string(),
            )
                .into_response();
        }
        Ok(ConfirmOutcome::Ok) => {}
        Err(e) => {
            tracing::error!(error = %e, "totp/confirm: failed");
            return internal_error();
        }
    }

    (
        StatusCode::OK,
        [("content-type", "application/json")],
        serde_json::json!({ "totp_enabled": true }).to_string(),
    )
        .into_response()
}

/// `DELETE /api/mfa/totp`
///
/// Behind a fresh re-authentication (`admin::require_recent_auth`): the
/// password and the second factor were entered within ten minutes, so no
/// code is asked for again here (it could not be: a code is used once).
pub async fn totp_delete(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    let result = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        if !db::mfa::is_totp_enrolled(conn)? {
            return Ok(false);
        }
        db::mfa::delete_totp(conn)?;
        Ok(true)
    })
    .await;

    match result {
        Ok(false) => bad_request("No authenticator app is enrolled."),
        Ok(true) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            serde_json::json!({ "totp_enabled": false }).to_string(),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "totp/delete: failed");
            internal_error()
        }
    }
}

// ---------------------------------------------------------------------------
// Passkey registration
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct PasskeyRegisterBeginRequest {
    #[serde(default)]
    pub name: String,
}

/// `POST /api/mfa/passkey/register/begin`
pub async fn passkey_register_begin(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Extension(pk_svc): Extension<Arc<PasskeyService>>,
    Json(body): Json<PasskeyRegisterBeginRequest>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    if pk_svc.webauthn.is_none() {
        return service_unavailable("Passkeys are not configured on this server");
    }

    // Collect existing credential IDs so the authenticator can exclude them.
    let existing_ids_result = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |conn| {
        Ok(db::mfa::list_passkeys_info(conn)?.into_iter().map(|r| r.credential_id).collect::<Vec<String>>())
    })
    .await;
    let existing_ids: Vec<String> = match existing_ids_result {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "passkey/register/begin: failed to open user DB");
            return internal_error();
        }
    };

    let user_id = uuid::Uuid::new_v4();
    let key_name = if body.name.trim().is_empty() {
        "Passkey".to_string()
    } else {
        body.name.trim().to_string()
    };

    match pk_svc.begin_registration(&session.user_hash, user_id, &session.email, key_name, existing_ids) {
        Ok((nonce, options)) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            serde_json::json!({ "nonce": nonce, "options": options }).to_string(),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "passkey/register/begin: failed");
            internal_error()
        }
    }
}

#[derive(Deserialize)]
pub struct PasskeyRegisterCompleteRequest {
    pub nonce: String,
    pub credential: serde_json::Value,
}

/// `POST /api/mfa/passkey/register/complete`
pub async fn passkey_register_complete(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Extension(pk_svc): Extension<Arc<PasskeyService>>,
    Json(body): Json<PasskeyRegisterCompleteRequest>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    if pk_svc.webauthn.is_none() {
        return service_unavailable("Passkeys are not configured on this server");
    }

    // Extract PRF output before handing credential to webauthn-rs.
    let prf_output = match passkey::extract_prf_output(&body.credential) {
        Some(b) => b,
        None => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                [("content-type", "application/json")],
                serde_json::json!({
                    "error": {
                        "code": "PRF_NOT_SUPPORTED",
                        "message": "Your authenticator or browser does not support the PRF extension. \
                                    Use Chrome with a platform authenticator (Touch ID, Face ID, Windows Hello) \
                                    or a compatible hardware key.",
                        "status": 422
                    }
                })
                .to_string(),
            )
                .into_response();
        }
    };

    let (new_passkey, prf_salt, key_name) =
        match pk_svc.finish_registration(&body.nonce, &session.user_hash, body.credential) {
            Ok(t) => t,
            Err(e) => {
                tracing::error!(error = %e, "passkey/register/complete: finish failed");
                return bad_request(&format!("Registration failed: {e}"));
            }
        };

    // Encrypt the user's IMAP password with the PRF output.
    let (encrypted_imap, imap_nonce) =
        match passkey::encrypt_with_prf(&prf_output, session.password.as_bytes()) {
            Ok(pair) => pair,
            Err(e) => {
                tracing::error!(error = %e, "passkey/register/complete: encrypt failed");
                return internal_error();
            }
        };

    let cred_id = passkey::passkey_cred_id(&new_passkey);
    let passkey_json = match passkey::serialize_passkey(&new_passkey) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!(error = %e, "passkey/register/complete: serialize failed");
            return internal_error();
        }
    };

    let result = db::pool::with_user_db(&db_pool_manager, &session.user_hash, {
        let cred_id = cred_id.clone();
        let passkey_json = passkey_json.clone();
        let prf_salt = prf_salt.clone();
        let key_name = key_name.clone();
        let imap_host = session.imap_host.clone();
        let imap_port = session.imap_port;
        let imap_tls = session.imap_tls;
        let smtp_host = session.smtp_host.clone();
        let smtp_port = session.smtp_port;
        let smtp_tls = session.smtp_tls;
        move |conn| {
            db::mfa::insert_passkey(
                conn,
                db::mfa::NewPasskey {
                    credential_id: &cred_id,
                    passkey_json: &passkey_json,
                    prf_salt: &prf_salt,
                    encrypted_imap: &encrypted_imap,
                    imap_nonce: &imap_nonce,
                    name: &key_name,
                },
                ServerEndpoint { host: imap_host, port: imap_port, tls: imap_tls },
                ServerEndpoint { host: smtp_host, port: smtp_port, tls: smtp_tls },
            )
        }
    })
    .await;

    match result {
        Ok(()) => (
            StatusCode::CREATED,
            [("content-type", "application/json")],
            serde_json::json!({
                "id": cred_id,
                "name": key_name,
            })
            .to_string(),
        )
            .into_response(),
        Err(e) if e.contains("UNIQUE constraint") => (
            StatusCode::CONFLICT,
            [("content-type", "application/json")],
            serde_json::json!({
                "error": {
                    "code": "ALREADY_ENROLLED",
                    "message": "This passkey is already enrolled.",
                    "status": 409
                }
            })
            .to_string(),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "passkey/register/complete: DB insert failed");
            internal_error()
        }
    }
}

// ---------------------------------------------------------------------------
// Passkey authentication (public routes - no auth_guard)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct PasskeyLoginBeginRequest {
    pub email: String,
}

/// `POST /api/mfa/passkey/login/begin`
///
/// A challenge for the login's passwordless passkeys, read from the data
/// directory sign-in would use on the configured server
/// (`users::login_case`). A login that is unknown, not listed by the user
/// directory, without passkeys, or whose directory cannot be read gets a
/// fake challenge of the same shape (nothing is created), which `complete`
/// always refuses.
pub async fn passkey_login_begin(
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Extension(pk_svc): Extension<Arc<PasskeyService>>,
    Extension(server_db): Extension<Arc<db::server::ServerDb>>,
    super::ClientIp(client_ip): super::ClientIp,
    Json(mut body): Json<PasskeyLoginBeginRequest>,
) -> Response {
    match super::oidc::policy::active(&config, &server_db).await {
        Ok(true) => return super::oidc::policy::sso_required_response(),
        Ok(false) => {}
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/begin: could not read the SSO-only policy");
            return service_unavailable("Signing in is not possible right now; try again later");
        }
    }
    if pk_svc.webauthn.is_none() {
        return service_unavailable("Passkeys are not configured on this server");
    }
    body.email = body.email.trim().to_string();
    let source = crate::mfa::totp::source_key(client_ip);
    let rp_id = config.webauthn_rp_id.as_deref().unwrap_or("localhost");
    let fake = || {
        let (nonce, options) = PasskeyService::begin_authentication_fake(rp_id);
        (StatusCode::OK, [("content-type", "application/json")], serde_json::json!({ "nonce": nonce, "options": options }).to_string())
            .into_response()
    };

    if config.login_require_address && !login_case::is_address(&body.email) {
        return fake();
    }
    match crate::users::listing::listed_login(&config, &body.email).await {
        Ok(Some(login)) => body.email = login,
        Ok(None) => return fake(),
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/begin: the user directory could not be read");
            return fake();
        }
    }
    let resolved = match login_case::resolve(&config, &server_db, &body.email, Scope::Configured).await {
        Ok(r) if r.exists => r,
        Ok(_) => return fake(),
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/begin: the data directory could not be looked up");
            return fake();
        }
    };

    let rows = match db::pool::with_user_db(&db_pool_manager, &resolved.hash, |conn| {
        db::mfa::list_passkeys_full(conn)
    })
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/begin: DB error");
            return fake();
        }
    };

    if rows.is_empty() {
        // Anti-enumeration: a fake challenge identical in shape to a real one.
        // Nothing is stored for it, so complete refuses it as an unknown nonce.
        return fake();
    }

    let mut passkeys = Vec::with_capacity(rows.len());
    let mut cred_salts = std::collections::HashMap::new();

    for row in &rows {
        match passkey::deserialize_passkey(&row.passkey_json) {
            Ok(pk) => {
                cred_salts.insert(row.credential_id.clone(), row.prf_salt.clone());
                passkeys.push(pk);
            }
            Err(e) => {
                tracing::error!(
                    error = %e,
                    credential_id = %row.credential_id,
                    "passkey/login/begin: failed to deserialize passkey, skipping"
                );
            }
        }
    }

    if passkeys.is_empty() {
        return internal_error();
    }

    match pk_svc.begin_authentication(body.email, &passkeys, cred_salts, &source) {
        Ok((nonce, options)) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            serde_json::json!({ "nonce": nonce, "options": options }).to_string(),
        )
            .into_response(),
        Err(e) if e == passkey::BUSY => service_unavailable(passkey::BUSY),
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/begin: ceremony error");
            internal_error()
        }
    }
}

#[derive(Deserialize)]
pub struct PasskeyLoginCompleteRequest {
    pub nonce: String,
    pub credential: serde_json::Value,
    #[serde(default)]
    pub remember: bool,
    pub browser_id: Option<String>,
}

/// `POST /api/mfa/passkey/login/complete`
pub async fn passkey_login_complete(
    services: super::AppServices,
    super::sessions::Client { info: client, .. }: super::sessions::Client,
    super::SecureCookies(secure): super::SecureCookies,
    headers: axum::http::HeaderMap,
    Json(body): Json<PasskeyLoginCompleteRequest>,
) -> Response {
    let ctx = crate::users::shutdown::UserServices::from_app(&services);
    let admin = services.admin.clone();
    let super::AppServices { store, config, db_pool_manager, transport, passkey_service: pk_svc, server_db, .. } = services;
    match super::oidc::policy::active(&config, &server_db).await {
        Ok(true) => return super::oidc::policy::sso_required_response(),
        Ok(false) => {}
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/complete: could not read the SSO-only policy");
            return service_unavailable("Signing in is not possible right now; try again later");
        }
    }
    if pk_svc.webauthn.is_none() {
        return service_unavailable("Passkeys are not configured on this server");
    }

    let prf_output = match passkey::extract_prf_output(&body.credential) {
        Some(b) => b,
        None => {
            return unauthorized_response();
        }
    };

    let (auth_result, _prf_salt, email) =
        match pk_svc.finish_authentication(&body.nonce, body.credential.clone()) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(error = %e, "passkey/login/complete: authentication failed");
                return unauthorized_response();
            }
        };

    // The passkey is read where sign-in finds the login (perhaps a directory
    // of another spelling); the session gets the person's directory.
    match crate::users::listing::listed_login(&config, &email).await {
        Ok(Some(_)) => {}
        Ok(None) => return unauthorized_response(),
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/complete: the user directory could not be read");
            return service_unavailable("Signing in is not possible right now; try again later");
        }
    }
    let resolved = match login_case::resolve(&config, &server_db, &email, Scope::Configured).await {
        Ok(r) if r.exists => r,
        Ok(_) => return unauthorized_response(),
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/complete: the data directory could not be looked up");
            return service_unavailable("Signing in is not possible right now; try again later");
        }
    };
    let read_hash = resolved.hash.clone();
    db_pool_manager.gate().recover(&read_hash);
    let cred_id = URL_SAFE_NO_PAD.encode(auth_result.cred_id().as_ref());

    let row_result = db::pool::with_user_db(&db_pool_manager, &read_hash, {
        let cred_id = cred_id.clone();
        move |conn| db::mfa::get_passkey(conn, &cred_id)
    })
    .await;

    let row = match row_result {
        Ok(Some(r)) => r,
        Ok(None) => {
            tracing::error!(cred_id = %cred_id, "passkey/login/complete: credential not found in DB");
            return unauthorized_response();
        }
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/complete: DB error");
            return internal_error();
        }
    };

    // Decrypt IMAP password using PRF output.
    let imap_password = match passkey::decrypt_with_prf(&prf_output, &row.encrypted_imap, &row.imap_nonce) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => {
                tracing::error!("passkey/login/complete: decrypted IMAP password is not UTF-8");
                return internal_error();
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "passkey/login/complete: PRF decrypt failed");
            return unauthorized_response();
        }
    };

    // Passwordless sign-in is for the configured mail server's accounts:
    // a directory found there is never handed to a session on another one.
    if !config.is_configured_server(&row.imap_host, row.imap_port, row.imap_tls) {
        tracing::warn!(email = %email, "passkey/login/complete: passkey made for another mail server");
        return unauthorized_response();
    }

    // Validate IMAP credentials with the decrypted password.
    let target = crate::imap::connection::ConnectTarget::Host(transport.imap_connect_host.clone());
    let imap_result = imap_auth::validate_imap_credentials(
        &row.imap_host,
        &target,
        row.imap_port,
        row.imap_tls,
        &email,
        &imap_password,
        &transport.imap_connector,
    )
    .await;

    if !matches!(imap_result, AuthResult::Success) {
        tracing::warn!(email = %email, "passkey/login/complete: IMAP auth failed with decrypted credential - password may have changed");
        // The PRF decryption succeeded but IMAP rejected the result, which means
        // the mail password changed after this passkey was enrolled. Return a
        // distinct error so the client can prompt re-enrollment rather than
        // showing a generic "wrong password" message.
        return (
            StatusCode::UNAUTHORIZED,
            [("content-type", "application/json")],
            serde_json::json!({
                "error": {
                    "code": "PASSKEY_CREDENTIAL_STALE",
                    "message": "Your passkey is linked to an old password. Sign in with your password and re-enroll your passkey.",
                    "status": 401
                }
            })
            .to_string(),
        )
            .into_response();
    }

    // Update sign count - deserialize passkey, update, re-serialize and store.
    if let Ok(mut stored_pk) = passkey::deserialize_passkey(&row.passkey_json) {
        stored_pk.update_credential(&auth_result);
        if let Ok(updated_json) = passkey::serialize_passkey(&stored_pk) {
            let _ = db::pool::with_user_db(&db_pool_manager, &read_hash, {
                let cred_id = cred_id.clone();
                move |conn| db::mfa::update_passkey_json(conn, &cred_id, &updated_json)
            })
            .await;
        }
    }

    // Re-check the SSO-only policy under the policy lock (shared with other
    // sign-ins) right before creating the session, so a login that started
    // before the policy was enabled cannot slip past the enable/revoke.
    let _policy_guard = super::oidc::policy::shared(&admin).await;
    match super::oidc::policy::active(&config, &server_db).await {
        Ok(true) => return super::oidc::policy::sso_required_response(),
        Ok(false) => {}
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/complete: could not read the SSO-only policy");
            return service_unavailable("Signing in is not possible right now; try again later");
        }
    }
    // Provision user data and create session (mirrors create_login_session in auth.rs).
    if db_pool_manager.flags().is_disabled(&email) {
        tracing::warn!(email = %email, "Passkey login refused: account disabled");
        return super::auth::json_error(StatusCode::FORBIDDEN, crate::error::codes::ACCOUNT_DISABLED, "This account is disabled");
    }
    let user_hash = match crate::users::login_case::settle(&ctx, &config, &email, &resolved).await {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(error = %e, "passkey/login/complete: could not move the data directory to the lower-case login");
            return internal_error();
        }
    };
    if !db_pool_manager.gate().reopen(&user_hash) {
        return service_unavailable("This account is being removed");
    }
    // Chat stopped by a shutdown (or not started at boot) starts again.
    #[cfg(feature = "matrix")]
    if let Some(m) = crate::matrix::global() {
        m.resume(&user_hash);
    }
    if let Err(e) = user_data::provision_user_data(&config.data_dir, &user_hash) {
        tracing::error!(error = %e, "passkey/login/complete: failed to provision user data");
        return internal_error();
    }

    let _ = db::pool::with_user_db(&db_pool_manager, &user_hash, {
        let email = email.clone();
        move |conn| {
            if let Ok(false) = db::identities::has_identities(conn) {
                let default_identity = db::identities::CreateIdentity {
                    email: email.clone(),
                    display_name: String::new(),
                    signature_html: String::new(),
                    is_default: true,
                };
                let _ = db::identities::create_identity(conn, &default_identity);
            }
            Ok(())
        }
    })
    .await;

    const REMEMBER_ME_HOURS: u64 = 30 * 24;
    let session_hours = if body.remember {
        REMEMBER_ME_HOURS
    } else {
        config.session_timeout_hours
    };

    // The HttpOnly cookie wins; the body field stays for internal/old callers.
    // A browser id that is not one of ours is dropped (a new one is made):
    // it becomes a key in the session store and goes back in Set-Cookie.
    let browser_id = super::auth::extract_browser_id(&headers)
        .or_else(|| body.browser_id.clone().filter(|id| crate::auth::session::SessionStore::valid_browser_id(id)))
        .unwrap_or_else(|| store.create_browser());

    let (token, account_id) = store.add_account_to_browser(&browser_id, email.clone(), imap_password, user_hash.clone(), ServerEndpoint { host: row.imap_host.clone(), port: row.imap_port, tls: row.imap_tls }, ServerEndpoint { host: row.smtp_host.clone(), port: row.smtp_port, tls: row.smtp_tls });
    store.set_auth_method(&account_id, crate::auth::session::AuthMethod::Passkey);
    super::sessions::record_sign_in(&store, &db_pool_manager, &user_hash, &token, &client).await;
    crate::users::login_case::record(&server_db, &config, &email, &resolved.scope, &user_hash).await;

    let max_age = session_hours * 3600;

    let browser_cookie = format!(
        "rav_browser={};{} HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        browser_id,
        if secure { " Secure;" } else { "" },
        max_age,
    );
    let session_cookie = format!(
        "rav_session_{}={};{} HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        account_id,
        token,
        if secure { " Secure;" } else { "" },
        max_age,
    );

    let body_json = serde_json::json!({
        "account": {
            "id": account_id,
            "email": email,
            "imapHost": row.imap_host,
            "smtpHost": row.smtp_host,
        }
    })
    .to_string();

    let mut response = (
        StatusCode::CREATED,
        [("content-type", "application/json")],
        body_json,
    )
        .into_response();

    let headers = response.headers_mut();
    if let Ok(v) = browser_cookie.parse() {
        headers.append("set-cookie", v);
    }
    if let Ok(v) = session_cookie.parse() {
        headers.append("set-cookie", v);
    }
    response
}

// ---------------------------------------------------------------------------
// Passkey management (authenticated routes)
// ---------------------------------------------------------------------------

/// `GET /api/mfa/passkeys`
pub async fn passkey_list(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Response {
    let infos = match db::pool::with_user_db(&db_pool_manager, &session.user_hash, |conn| {
        db::mfa::list_passkeys_info(conn)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "passkey/list: DB error");
            return internal_error();
        }
    };

    let items: Vec<serde_json::Value> = infos
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "id": r.credential_id,
                "name": r.name,
                "created_at": r.created_at,
            })
        })
        .collect();

    (
        StatusCode::OK,
        [("content-type", "application/json")],
        serde_json::json!({ "passkeys": items }).to_string(),
    )
        .into_response()
}

/// `DELETE /api/mfa/passkeys/{id}`
pub async fn passkey_delete(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(cred_id): Path<String>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    enum DeleteOutcome {
        LastPasskey,
        Deleted(bool),
    }

    let result = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        // Refuse to delete the last passkey while passkey-only mode is enabled -
        // that would fully lock the account out with no recovery path except admin
        // intervention.
        if db::mfa::get_mfa_settings(conn)?.passkey_only {
            let count = db::mfa::list_passkeys_info(conn)?.len();
            if count <= 1 {
                return Ok(DeleteOutcome::LastPasskey);
            }
        }

        let deleted = db::mfa::delete_passkey(conn, &cred_id)?;
        Ok(DeleteOutcome::Deleted(deleted))
    })
    .await;

    match result {
        Ok(DeleteOutcome::LastPasskey) => bad_request(
            "Cannot remove the last passkey while passkey-only mode is enabled. \
             Disable passkey-only mode first.",
        ),
        Ok(DeleteOutcome::Deleted(true)) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            serde_json::json!({ "deleted": true }).to_string(),
        )
            .into_response(),
        Ok(DeleteOutcome::Deleted(false)) => (
            StatusCode::NOT_FOUND,
            [("content-type", "application/json")],
            serde_json::json!({
                "error": {
                    "code": "NOT_FOUND",
                    "message": "Passkey not found.",
                    "status": 404
                }
            })
            .to_string(),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "passkey/delete: DB error");
            internal_error()
        }
    }
}

#[derive(Deserialize)]
pub struct PasskeyOnlyRequest {
    pub enabled: bool,
}

/// `PUT /api/mfa/settings/passkey-only`
pub async fn passkey_only_set(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Json(body): Json<PasskeyOnlyRequest>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    enum SetOutcome {
        NoPasskeys,
        Ok,
    }

    let enabled = body.enabled;
    let result = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        // Disallow enabling passkey-only when no passkeys are enrolled.
        if enabled && !db::mfa::has_passkeys(conn)? {
            return Ok(SetOutcome::NoPasskeys);
        }

        db::mfa::set_passkey_only(conn, enabled)?;
        Ok(SetOutcome::Ok)
    })
    .await;

    match result {
        Ok(SetOutcome::NoPasskeys) => {
            return bad_request("Cannot enable passkey-only mode without at least one enrolled passkey.");
        }
        Ok(SetOutcome::Ok) => {}
        Err(e) => {
            tracing::error!(error = %e, "passkey-only/set: DB error");
            return internal_error();
        }
    }

    (
        StatusCode::OK,
        [("content-type", "application/json")],
        serde_json::json!({ "passkey_only": body.enabled }).to_string(),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Second-factor passkeys (mfa/second_factor.rs): after the password, no PRF
// ---------------------------------------------------------------------------

/// Longest name of a second-factor passkey, in characters.
const KEY_NAME_MAX: usize = 64;

/// The user's second-factor keys, deserialized.
async fn load_second_factor_keys(
    db_pool_manager: &Arc<db::pool::DbPoolManager>,
    user_hash: &str,
) -> Result<Vec<webauthn_rs::prelude::SecurityKey>, String> {
    let rows = db::pool::with_user_db(db_pool_manager, user_hash, db::mfa::list_second_factor_keys_full).await?;
    Ok(second_factor::keys_from_rows(&rows))
}

fn second_factor_error(e: SecondFactorError, what: &str) -> Response {
    match e {
        SecondFactorError::NotConfigured => service_unavailable("Passkeys are not configured on this server"),
        SecondFactorError::Expired => bad_request("The passkey request expired; try again"),
        SecondFactorError::AlreadyEnrolled => already_enrolled(),
        SecondFactorError::Invalid(msg) => {
            tracing::warn!(error = %msg, "{what}");
            bad_request("The passkey could not be verified")
        }
        SecondFactorError::Busy => {
            tracing::warn!("{what}: too many passkey ceremonies are waiting");
            service_unavailable(passkey::BUSY)
        }
    }
}

#[derive(Deserialize)]
pub struct SecondFactorRegisterBeginRequest {
    #[serde(default)]
    pub name: String,
}

/// `POST /api/mfa/second-factor/register/begin`
pub async fn second_factor_register_begin(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Extension(pk_svc): Extension<Arc<PasskeyService>>,
    Json(body): Json<SecondFactorRegisterBeginRequest>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    if pk_svc.webauthn.is_none() {
        return service_unavailable("Passkeys are not configured on this server");
    }
    let existing = match load_second_factor_keys(&db_pool_manager, &session.user_hash).await {
        Ok(k) => k,
        Err(e) => {
            tracing::error!(error = %e, "second-factor/register/begin: DB error");
            return internal_error();
        }
    };
    let name: String = body.name.trim().chars().take(KEY_NAME_MAX).collect();
    let name = if name.is_empty() { "Passkey".to_string() } else { name };
    match pk_svc.begin_second_factor_registration(&session.user_hash, &session.email, name, &existing) {
        Ok((nonce, options)) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            serde_json::json!({ "nonce": nonce, "options": options }).to_string(),
        )
            .into_response(),
        Err(e) => second_factor_error(e, "second-factor/register/begin"),
    }
}

#[derive(Deserialize)]
pub struct SecondFactorRegisterCompleteRequest {
    pub nonce: String,
    pub credential: serde_json::Value,
}

/// `POST /api/mfa/second-factor/register/complete`
pub async fn second_factor_register_complete(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Extension(pk_svc): Extension<Arc<PasskeyService>>,
    Json(body): Json<SecondFactorRegisterCompleteRequest>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    let (key, name) = match pk_svc.finish_second_factor_registration(&body.nonce, &session.user_hash, body.credential) {
        Ok(t) => t,
        Err(e) => return second_factor_error(e, "second-factor/register/complete: finish failed"),
    };
    let cred_id = second_factor::key_cred_id(&key);
    let json = match second_factor::serialize_key(&key) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!(error = %e, "second-factor/register/complete: serialize failed");
            return internal_error();
        }
    };
    let result = db::pool::with_user_db(&db_pool_manager, &session.user_hash, {
        let (cred_id, name) = (cred_id.clone(), name.clone());
        move |conn| {
            // The same authenticator as a passwordless passkey of this user
            // is refused too: one credential, one role.
            if db::mfa::get_passkey(conn, &cred_id)?.is_some() {
                return Err("UNIQUE constraint: passwordless passkey".to_string());
            }
            db::mfa::insert_second_factor_key(conn, &cred_id, &json, &name)
        }
    })
    .await;
    match result {
        Ok(()) => (
            StatusCode::CREATED,
            [("content-type", "application/json")],
            serde_json::json!({ "id": cred_id, "name": name }).to_string(),
        )
            .into_response(),
        Err(e) if e.contains("UNIQUE constraint") => already_enrolled(),
        Err(e) => {
            tracing::error!(error = %e, "second-factor/register/complete: DB insert failed");
            internal_error()
        }
    }
}

/// `GET /api/mfa/second-factor/keys`
pub async fn second_factor_list(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Response {
    let infos = match db::pool::with_user_db(&db_pool_manager, &session.user_hash, db::mfa::list_second_factor_keys_info).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "second-factor/list: DB error");
            return internal_error();
        }
    };
    let keys: Vec<serde_json::Value> = infos
        .into_iter()
        .map(|k| {
            serde_json::json!({
                "id": k.credential_id,
                "name": k.name,
                "created_at": k.created_at,
                "last_used_at": k.last_used_at,
            })
        })
        .collect();
    (StatusCode::OK, [("content-type", "application/json")], serde_json::json!({ "keys": keys }).to_string()).into_response()
}

/// `DELETE /api/mfa/second-factor/keys/{id}`
pub async fn second_factor_delete(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(cred_id): Path<String>,
) -> Response {
    if let Some(refused) = refuse_oidc_session(&session) {
        return refused;
    }
    match db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        db::mfa::delete_second_factor_key(conn, &cred_id)
    })
    .await
    {
        Ok(true) => (StatusCode::OK, [("content-type", "application/json")], serde_json::json!({ "deleted": true }).to_string())
            .into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            [("content-type", "application/json")],
            serde_json::json!({
                "error": { "code": "NOT_FOUND", "message": "Passkey not found.", "status": 404 }
            })
            .to_string(),
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, "second-factor/delete: DB error");
            internal_error()
        }
    }
}

/// `POST /api/mfa/second-factor/challenge`: a challenge for a
/// re-authentication (`admin::verify_reauth`): the signed-in user's
/// second-factor passkeys, or, when passwordless passkeys are their only
/// factor besides the password, those (without PRF). 404 when they have
/// neither.
pub async fn second_factor_challenge(
    Extension(session): Extension<SessionState>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Extension(pk_svc): Extension<Arc<PasskeyService>>,
    super::ClientIp(client_ip): super::ClientIp,
) -> Response {
    let source = crate::mfa::totp::source_key(client_ip);
    if pk_svc.webauthn.is_none() {
        return service_unavailable("Passkeys are not configured on this server");
    }
    let keys = match load_second_factor_keys(&db_pool_manager, &session.user_hash).await {
        Ok(k) => k,
        Err(e) => {
            tracing::error!(error = %e, "second-factor/challenge: DB error");
            return internal_error();
        }
    };
    let challenge = if !keys.is_empty() {
        pk_svc
            .begin_second_factor_authentication(&session.user_hash, Purpose::Reauth, &keys, &source)
            .map_err(|e| second_factor_error(e, "second-factor/challenge"))
    } else {
        let only_passwordless = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |conn| {
            if db::mfa::is_totp_enrolled(conn)? {
                return Ok(Vec::new());
            }
            db::mfa::list_passkeys_full(conn)
        })
        .await;
        let rows = match only_passwordless {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(error = %e, "second-factor/challenge: DB error");
                return internal_error();
            }
        };
        let passkeys: Vec<_> = rows.iter().filter_map(|r| passkey::deserialize_passkey(&r.passkey_json).ok()).collect();
        if passkeys.is_empty() {
            return (
                StatusCode::NOT_FOUND,
                [("content-type", "application/json")],
                serde_json::json!({
                    "error": { "code": "NOT_FOUND", "message": "No passkey for two-step verification.", "status": 404 }
                })
                .to_string(),
            )
                .into_response();
        }
        pk_svc.begin_passkey_reauth(&session.user_hash, &passkeys).map_err(|e| {
            if e == passkey::BUSY {
                return service_unavailable(passkey::BUSY);
            }
            tracing::error!(error = %e, "second-factor/challenge: passwordless ceremony");
            internal_error()
        })
    };
    match challenge {
        Ok((nonce, options)) => (
            StatusCode::OK,
            [("content-type", "application/json")],
            serde_json::json!({ "nonce": nonce, "options": options }).to_string(),
        )
            .into_response(),
        Err(response) => response,
    }
}

/// `POST /api/mfa/reauth`: confirm it is you (the password, and the second
/// factor when one is enrolled; see `admin::verify_reauth`) before changing
/// how you sign in: the routes behind `admin::require_recent_auth` in
/// Settings → Security take it for ten minutes.
pub async fn reauth(
    Extension(session): Extension<SessionState>,
    super::ClientIp(client_ip): super::ClientIp,
    services: super::AppServices,
    Json(body): Json<super::admin::ReauthRequest>,
) -> Response {
    match super::admin::verify_reauth(&services, &session, client_ip, body).await {
        Ok(method) => super::admin::stamp_reauth(&services, &session, method),
        Err(response) => *response,
    }
}

/// A passkey's answer to a second-factor challenge, as sent with a sign-in
/// or re-authentication.
#[derive(Clone, Deserialize)]
pub struct SecondFactorAssertion {
    pub nonce: String,
    pub credential: serde_json::Value,
}

/// A challenge for sign-in: before the password is checked (as the TOTP
/// prompt is), bound to the data directory read for this login and counted
/// for `source` (`second_factor::make_room`).
pub(crate) fn sign_in_challenge(
    pk_svc: &PasskeyService,
    user_hash: &str,
    keys: &[webauthn_rs::prelude::SecurityKey],
    source: &str,
) -> Option<serde_json::Value> {
    match pk_svc.begin_second_factor_authentication(user_hash, Purpose::SignIn, keys, source) {
        Ok((nonce, options)) => Some(serde_json::json!({ "nonce": nonce, "options": options })),
        Err(e) => {
            tracing::warn!(error = %e, "login: no second-factor passkey challenge");
            None
        }
    }
}

/// A passkey's answer, checked: which kind answered (they are stored apart).
pub(crate) enum VerifiedPasskey {
    SecondFactor(webauthn_rs::prelude::AuthenticationResult),
    /// A passwordless passkey answering a re-authentication.
    Passwordless(webauthn_rs::prelude::AuthenticationResult),
}

/// The outcome of [`check_second_factor`].
pub(crate) enum PasskeyCheck {
    Verified(VerifiedPasskey),
    /// A challenge made for this account and purpose was answered wrongly:
    /// a failure to count.
    Rejected,
    /// Unknown, used or expired nonce, or one made for another account or
    /// purpose: not an answer to anything of this account's, not counted.
    Unknown,
}

/// Check a passkey answer to a challenge made for the user of `user_hash`
/// and `purpose` (for re-authentication also a passwordless passkey's, see
/// `second_factor_challenge`). The ceremony is used up whatever the outcome;
/// nothing is stored: [`settle_second_factor`] does that once the password
/// was checked too.
pub(crate) fn check_second_factor(
    pk_svc: &PasskeyService,
    user_hash: &str,
    purpose: Purpose,
    assertion: SecondFactorAssertion,
) -> PasskeyCheck {
    if purpose == Purpose::Reauth && !pk_svc.is_second_factor_nonce(&assertion.nonce) {
        return match pk_svc.finish_passkey_reauth(&assertion.nonce, user_hash, assertion.credential) {
            Ok(r) => PasskeyCheck::Verified(VerifiedPasskey::Passwordless(r)),
            Err(None) => PasskeyCheck::Unknown,
            Err(Some(e)) => {
                tracing::warn!(error = %e, "passwordless passkey not accepted");
                PasskeyCheck::Rejected
            }
        };
    }
    match pk_svc.finish_second_factor_authentication(&assertion.nonce, user_hash, purpose, assertion.credential) {
        Ok(r) => PasskeyCheck::Verified(VerifiedPasskey::SecondFactor(r)),
        Err(SecondFactorError::Invalid(e)) => {
            tracing::warn!(error = %e, "second-factor passkey not accepted");
            PasskeyCheck::Rejected
        }
        Err(e) => {
            tracing::warn!(error = %e, "second-factor passkey answer to no challenge of this account");
            PasskeyCheck::Unknown
        }
    }
}

/// A verified answer of [`check_second_factor`] in the user's database: a
/// key that is still enrolled gets its sign count and last use stored, and
/// the lockout counts of `source` and the account start over (`Ok(true)`).
/// A key removed since the challenge was made counts as a failure of
/// `source` (`Ok(false)`).
pub(crate) async fn settle_second_factor(
    db_pool_manager: &Arc<db::pool::DbPoolManager>,
    user_hash: &str,
    verified: VerifiedPasskey,
    source: &str,
) -> Result<bool, String> {
    let source = source.to_string();
    db::pool::with_user_db(db_pool_manager, user_hash, move |conn| {
        let stored = match &verified {
            VerifiedPasskey::SecondFactor(auth) => {
                let cred_id = URL_SAFE_NO_PAD.encode(auth.cred_id().as_ref());
                match db::mfa::get_second_factor_key(conn, &cred_id)? {
                    Some(json) => {
                        let mut key = second_factor::deserialize_key(&json)?;
                        key.update_credential(auth);
                        db::mfa::record_second_factor_key_use(conn, &cred_id, &second_factor::serialize_key(&key)?)?;
                        true
                    }
                    None => false,
                }
            }
            VerifiedPasskey::Passwordless(auth) => {
                let cred_id = URL_SAFE_NO_PAD.encode(auth.cred_id().as_ref());
                match db::mfa::get_passkey(conn, &cred_id)? {
                    Some(row) => {
                        let mut pk = passkey::deserialize_passkey(&row.passkey_json)?;
                        pk.update_credential(auth);
                        db::mfa::update_passkey_json(conn, &cred_id, &passkey::serialize_passkey(&pk)?)?;
                        true
                    }
                    None => false,
                }
            }
        };
        if stored {
            totp::record_success(conn, &source)?;
        } else {
            totp::record_source_failure(conn, &source)?;
        }
        Ok(stored)
    })
    .await
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn already_enrolled() -> Response {
    (
        StatusCode::CONFLICT,
        [("content-type", "application/json")],
        serde_json::json!({
            "error": {
                "code": "ALREADY_ENROLLED",
                "message": "This passkey is already enrolled.",
                "status": 409
            }
        })
        .to_string(),
    )
        .into_response()
}

fn internal_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [("content-type", "application/json")],
        serde_json::json!({
            "error": {
                "code": "INTERNAL_ERROR",
                "message": "An internal error occurred",
                "status": 500
            }
        })
        .to_string(),
    )
        .into_response()
}

fn bad_request(msg: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        [("content-type", "application/json")],
        serde_json::json!({
            "error": {
                "code": "BAD_REQUEST",
                "message": msg,
                "status": 400
            }
        })
        .to_string(),
    )
        .into_response()
}

fn unauthorized_response() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [("content-type", "application/json")],
        serde_json::json!({
            "error": {
                "code": "UNAUTHORIZED",
                "message": "Authentication failed",
                "status": 401
            }
        })
        .to_string(),
    )
        .into_response()
}

fn service_unavailable(msg: &str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [("content-type", "application/json")],
        serde_json::json!({
            "error": {
                "code": "SERVICE_UNAVAILABLE",
                "message": msg,
                "status": 503
            }
        })
        .to_string(),
    )
        .into_response()
}

/// Settings → Security (`routes::registry`): signed in, with CSRF. Changing
/// how one signs in (a factor enrolled or removed, passkey-only) needs a
/// re-authentication within ten minutes (`POST /api/mfa/reauth`, limited per
/// IP as login: it checks the password over IMAP). Starting a passkey
/// ceremony is limited per IP too.
pub(crate) fn routes(limits: &crate::routes::RateLimits) -> crate::routes::Routes {
    use std::time::Duration;

    use axum::middleware;
    use axum::routing::{delete, get, post, put};
    use tower_governor::GovernorLayer;

    use super::admin::require_recent_auth;
    use crate::routes::Routes;

    let lists = Routes::new()
        .route("/mfa/status", get(status))
        .route("/mfa/passkeys", get(passkey_list))
        .demo_hidden()
        .route("/mfa/second-factor/keys", get(second_factor_list))
        .demo_hidden()
        .authed();
    let reauthentication = Routes::new()
        .route("/mfa/reauth", post(reauth))
        .authed()
        .layer(GovernorLayer::new(limits.config(Duration::from_secs(12), 5)));
    let changes = Routes::new()
        .route("/mfa/totp/setup", post(totp_setup))
        .route("/mfa/totp/confirm", post(totp_confirm))
        .route("/mfa/totp", delete(totp_delete))
        .route("/mfa/passkey/register/complete", post(passkey_register_complete))
        .route("/mfa/passkeys/{id}", delete(passkey_delete))
        .demo_hidden()
        .route("/mfa/settings/passkey-only", put(passkey_only_set))
        .route("/mfa/second-factor/register/complete", post(second_factor_register_complete))
        .demo_hidden()
        .route("/mfa/second-factor/keys/{id}", delete(second_factor_delete))
        .demo_hidden()
        .layer(middleware::from_fn(require_recent_auth))
        .authed();
    let ceremonies = Routes::new()
        .merge(
            Routes::new()
                .route("/mfa/passkey/register/begin", post(passkey_register_begin))
                .route("/mfa/second-factor/register/begin", post(second_factor_register_begin))
                .demo_hidden()
                .layer(middleware::from_fn(require_recent_auth)),
        )
        .route("/mfa/second-factor/challenge", post(second_factor_challenge))
        .demo_hidden()
        .authed()
        .layer(GovernorLayer::new(limits.config(Duration::from_secs(3), 20)));

    lists.merge(reauthentication).merge(changes).merge(ceremonies)
}
