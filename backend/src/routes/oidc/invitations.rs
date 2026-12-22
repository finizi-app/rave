//! SSO invitations: administrators invite existing or new users by email
//! with a one-time link to an onboarding page where they link their SSO
//! account and are signed in.
//!
//! - `GET/POST /api/admin/invitations`, `POST /api/admin/invitations/{id}/resend`,
//!   `DELETE /api/admin/invitations/{id}` (administrators).
//! - `GET /api/auth/invitations/{token}`: public status for the onboarding page.
//! - `GET /api/auth/invitations/{token}/start`: start the OIDC invitation flow.
//!
//! Only the SHA-256 of a token is stored. The raw token exists in the email
//! link and in the administrator's create/resend response (shown so it can be
//! shared securely when the email cannot be sent).

use super::*;
use axum::extract::{Path, Query};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use crate::auth::password_change::ChangeError;
use crate::auth::session::SessionState;
use crate::db::server::SsoInvitation;
use crate::error::codes;
use crate::routes::admin::{self, AdminState};
use crate::routes::auth::json_error;
use crate::routes::AppServices;
use crate::smtp::client::SendableMessage;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub const INVITE_TTL_SECS: i64 = 7 * 24 * 3600;
const INVITE_PATH: &str = "/onboarding";

/// The sealed state of an invitation OIDC flow: the invitation, its token
/// (hash stored; raw token only to return to the onboarding page on errors),
/// and the browser id read at start (the browser cookie is not sent on the
/// provider's cross-site redirect back).
#[derive(Serialize, Deserialize)]
pub(super) struct InvitationState {
    pub invitation_id: String,
    pub token_hash: String,
    pub token: String,
    #[serde(default)]
    pub browser_id: String,
}

/// Whether an enabled provider can complete an invitation: its ID token (or
/// userinfo) must carry a verified email. Microsoft Entra ID does not send
/// `email_verified`, so invitations are not offered for it.
pub(crate) fn provider_can_invite(provider: &oidc::Provider) -> bool {
    let issuer = provider.issuer.trim().trim_end_matches('/').to_ascii_lowercase();
    !(issuer.contains("login.microsoftonline.com") || issuer.starts_with("https://sts.windows.net/"))
}

/// Enabled providers an administrator can choose for an invitation.
pub(crate) async fn invite_providers(services: &AppServices) -> Vec<oidc::Provider> {
    if services.config.demo.mode
        || services.config.user_directory_command.is_none()
        || super::public_url(&services.config).is_none()
        || !oidc::mailbox_available(&services.config)
    {
        return Vec::new();
    }
    oidc::providers_from_db(&services.server_db, true)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(provider_can_invite)
        .collect()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// SHA-256 hex of an invitation token; only this is stored.
pub(super) fn hash_invite_token(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn new_invite_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn no_store_json(status: StatusCode, body: serde_json::Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    resp
}

/// The directory's users: lower-case login, disabled flag and listed spelling.
pub(super) async fn directory_users(services: &AppServices) -> Result<Vec<(String, bool, String)>, ChangeError> {
    let out = admin::directory(&services.config, serde_json::json!({ "op": "list" })).await?;
    let value: serde_json::Value =
        serde_json::from_str(&out).map_err(|e| ChangeError::Failed(format!("unreadable list: {e}")))?;
    let list = value
        .get("users")
        .and_then(|u| u.as_array())
        .ok_or_else(|| ChangeError::Failed("no users in the list".into()))?;
    Ok(list
        .iter()
        .filter_map(|u| {
            let listed = u.get("username")?.as_str()?.trim().to_string();
            let login = listed.to_lowercase();
            let disabled = u.get("disabled").and_then(|d| d.as_bool()).unwrap_or(false);
            Some((login, disabled, listed))
        })
        .collect())
}

/// Whether the account has been used: some spelling of the login signed in to
/// Rave, or it has a data directory. Invitations only link accounts that
/// never have; the others link SSO from Settings → Security themselves.
/// `spellings` are the login and, when it differs, the directory's spelling.
pub(super) async fn account_used(services: &AppServices, spellings: &[&str]) -> Result<bool, String> {
    for login in spellings {
        let l = login.to_string();
        if db::server::with_server_db(&services.server_db, move |c| db::server::login_signed_in(c, &l)).await? {
            return Ok(true);
        }
        if !crate::users::login_case::existing_dirs(&services.config, &services.server_db, login).await?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn account_used_response() -> Response {
    json_error(
        StatusCode::CONFLICT,
        codes::INVITATION_EXISTING_ACCOUNT,
        "This account has signed in before; ask the user to link SSO from Settings → Security",
    )
}

async fn send_invite_email(
    services: &AppServices,
    session: &SessionState,
    login: &str,
    provider_name: &str,
    url: &str,
    expires_at: i64,
) -> Result<(), String> {
    // Prefer the administrator's configured "Send through" server (the
    // default stack has no shared SMTP_HOST), then the signed-in account's
    // own SMTP server.
    let creds = match crate::smtp::identity::credentials(
        &services.db_pool_manager,
        &session.user_hash,
        None,
        &session.email,
        &services.config,
        services.fetch.as_deref(),
    )
    .await
    {
        Ok(Some(creds)) => creds,
        _ => services
            .transport
            .smtp_login(
                &services.config,
                &session.imap_endpoint(),
                Some(&session.smtp_endpoint()),
                &session.email,
                &session.password,
            )
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "SMTP server is not configured".to_string())?,
    };
    let until = chrono::DateTime::from_timestamp(expires_at, 0).unwrap_or_default().format("%Y-%m-%d %H:%M UTC");
    let message = SendableMessage {
        from: session.email.clone(),
        to: vec![login.to_string()],
        cc: vec![],
        bcc: vec![],
        subject: "You have been invited to Rave".to_string(),
        text_body: format!(
            "Hello,\n\nYou have been invited to sign in to Rave with {provider_name}.\n\
             Open this link to link your account:\n\n{url}\n\n\
             The link is valid until {until}. If you were not expecting this invitation, you can ignore this email.\n"
        ),
        html_body: None,
        in_reply_to: None,
        reply_to: Some(session.email.clone()),
        references: None,
        attachments: vec![],
        auto_submitted: false,
        filter_forward: false,
        pgp: None,
        calendar: None,
    };
    services.smtp_client.send_message(&creds, &message).await.map(|_| ()).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteBody {
    pub login: String,
    #[serde(default)]
    pub provider_id: String,
}

/// `POST /api/admin/invitations`: create (or reuse) the user and send a
/// one-time link to link their SSO account.
pub(crate) async fn admin_create_invitation(
    Extension(session): Extension<SessionState>,
    Extension(state): Extension<Arc<AdminState>>,
    services: AppServices,
    Json(body): Json<InviteBody>,
) -> Response {
    let login = match admin::clean_login(&body.login) {
        Ok(l) => l,
        Err(r) => return *r,
    };
    if let Err(r) = admin::check_target(&services.config, &session, &login) {
        return *r;
    }
    if !crate::users::login_case::is_address(&login) {
        return json_error(StatusCode::BAD_REQUEST, codes::INVALID_LOGIN, "Invitations require an email address as the login");
    }
    let Some(public_url) = super::public_url(&services.config) else {
        return json_error(
            StatusCode::CONFLICT,
            codes::SSO_PRECONDITION,
            "Set WEBAUTHN_RP_ORIGIN before sending invitations",
        );
    };
    if !oidc::mailbox_available(&services.config) || services.config.demo.mode {
        return json_error(
            StatusCode::CONFLICT,
            codes::SSO_PRECONDITION,
            "SSO mailbox sign-in is not configured on this server",
        );
    }
    let providers = match oidc::providers_from_db(&services.server_db, true).await {
        Ok(providers) => providers,
        Err(e) => {
            tracing::error!(error = %e, "Could not read SSO providers for an invitation");
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                "SSO provider configuration could not be read",
            );
        }
    };
    let invite_providers: Vec<&oidc::Provider> = providers.iter().filter(|p| provider_can_invite(p)).collect();
    if invite_providers.is_empty() {
        return json_error(
            StatusCode::CONFLICT,
            codes::SSO_PRECONDITION,
            "Enable an SSO provider that confirms email addresses before inviting users",
        );
    }
    let requested_provider = body.provider_id.trim();
    let provider: oidc::Provider = if requested_provider.is_empty() {
        if invite_providers.len() == 1 {
            invite_providers[0].clone()
        } else {
            return json_error(StatusCode::BAD_REQUEST, codes::SSO_PRECONDITION, "Choose an SSO provider for the invitation");
        }
    } else {
        match invite_providers.iter().find(|p| p.id == requested_provider) {
            Some(p) => (*p).clone(),
            None => {
                return json_error(
                    StatusCode::CONFLICT,
                    codes::SSO_PRECONDITION,
                    "That SSO provider cannot complete an invitation",
                );
            }
        }
    };
    let users = match directory_users(&services).await {
        Ok(u) => u,
        Err(e) => return admin::directory_error(e),
    };
    let existing = users.iter().find(|(l, _, _)| l == &login);
    if existing.is_some_and(|(_, disabled, _)| *disabled) {
        return json_error(StatusCode::CONFLICT, codes::ACCOUNT_DISABLED, "Enable the user before inviting them");
    }
    if services.db_pool_manager.flags().is_disabled(&login) {
        return json_error(StatusCode::CONFLICT, codes::ACCOUNT_DISABLED, "Enable the user before inviting them");
    }
    let row = match db::server::with_server_db(&services.server_db, {
        let login = login.clone();
        move |c| db::server::get_user_ci(c, &login)
    })
    .await
    {
        Ok(Some(row)) if row.disabled_at.is_some() || row.deletion_pending_at.is_some() => {
            return json_error(StatusCode::CONFLICT, codes::ACCOUNT_DISABLED, "Enable the user before inviting them");
        }
        Ok(row) => row,
        Err(e) => {
            tracing::error!(error = %e, "Could not read a user for an SSO invitation");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
        }
    };
    if let Some((_, _, listed)) = existing {
        if row.as_ref().is_some_and(|r| r.last_login_at.is_some()) {
            return account_used_response();
        }
        match account_used(&services, &[login.as_str(), listed.as_str()]).await {
            Ok(false) => {}
            Ok(true) => return account_used_response(),
            Err(e) => {
                tracing::error!(error = %e, "Could not check whether an invited account was used");
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
            }
        }
    }
    if !state.take(&session.email) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, codes::RATE_LIMITED, "Too many invitations; wait a few minutes");
    }

    let mut created_user = false;
    if existing.is_none() {
        let password = admin::one_time_password();
        let input = serde_json::json!({ "op": "add", "username": login, "password": password });
        created_user = match admin::directory(&services.config, input).await {
            Ok(_) => true,
            Err(ChangeError::Exists) => false,
            Err(e) => return admin::directory_error(e),
        };
        if created_user {
            let (l, hash, by, at) =
                (login.clone(), services.config.user_hash(&login), session.email.clone(), now());
            let hash_for_add = hash.clone();
            if let Err(e) = db::server::with_server_db(&services.server_db, move |c| {
                db::server::add_user(c, &l, &hash_for_add, &by, at)
            })
            .await
            {
                tracing::error!(error = %e, "Could not record the invited user in the server database");
            }
            // The invited user signs in through SSO, not with a temporary
            // password: never force the password-change screen on them.
            let l = login.clone();
            if let Err(e) = db::server::with_server_db(&services.server_db, move |c| {
                db::server::set_must_change(c, &l, &hash, false)
            })
            .await
            {
                tracing::warn!(error = %e, "Could not clear must-change password for invited user");
            }
            services.db_pool_manager.flags().set_disabled(&login, false);
            services.db_pool_manager.flags().set_must_change(&login, false);
        }
    }

    let token = new_invite_token();
    let token_hash = hash_invite_token(&token);
    let id = uuid::Uuid::new_v4().to_string();
    let created_at = now();
    let expires_at = created_at + INVITE_TTL_SECS;
    let (id_db, hash_db, login_db, provider_db, by_db) =
        (id.clone(), token_hash.clone(), login.clone(), provider.id.clone(), session.email.clone());
    if let Err(e) = db::server::with_server_db(&services.server_db, move |c| {
        db::server::create_sso_invitation(
            c,
            db::server::NewSsoInvitation {
                id: id_db,
                token_sha256: hash_db,
                login: login_db,
                provider_id: provider_db,
                created_by: by_db,
                created_at,
                expires_at,
                created_user,
            },
        )
    })
    .await
    {
        tracing::error!(error = %e, "Could not create the SSO invitation");
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
    }
    let url = format!("{public_url}{INVITE_PATH}?token={token}");
    let sent = match send_invite_email(&services, &session, &login, &provider.display_name, &url, expires_at).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, user = %login, "Could not send the SSO invitation email");
            false
        }
    };
    admin::log_action(&services, &session.email, "invite_user", &login).await;
    tracing::info!(admin = %session.email, user = %login, provider = %provider.id, sent, "Administrator invited a user to link SSO");
    no_store_json(
        StatusCode::CREATED,
        serde_json::json!({
            "invitation": {
                "id": id,
                "login": login,
                "providerId": provider.id,
                "providerName": provider.display_name,
                "createdBy": session.email,
                "createdAt": created_at,
                "expiresAt": expires_at,
                "lastSentAt": created_at,
                "expired": false,
                "createdUser": created_user,
            },
            "sent": sent,
            "inviteUrl": url,
        }),
    )
}

fn view_invitation(i: SsoInvitation, now: i64, provider_name: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "id": i.id,
        "login": i.login,
        "providerId": i.provider_id,
        "providerName": provider_name,
        "createdBy": i.created_by,
        "createdAt": i.created_at,
        "expiresAt": i.expires_at,
        "lastSentAt": i.last_sent_at,
        "expired": i.expires_at <= now,
        "createdUser": i.created_user,
    })
}

/// `GET /api/admin/invitations`: pending invitations.
pub(crate) async fn admin_list_invitations(services: AppServices) -> Response {
    let invitations = match db::server::with_server_db(&services.server_db, db::server::list_sso_invitations).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "Could not list SSO invitations");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
        }
    };
    let names: std::collections::HashMap<String, String> = oidc::providers_from_db(&services.server_db, false)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.id, p.display_name))
        .collect();
    let now = now();
    let list: Vec<serde_json::Value> = invitations
        .into_iter()
        .map(|i| {
            let name = names.get(&i.provider_id).map(String::as_str);
            view_invitation(i, now, name)
        })
        .collect();
    Json(serde_json::json!({ "invitations": list })).into_response()
}

/// `POST /api/admin/invitations/{id}/resend`: rotate the token (the old link
/// stops working), extend the expiry and send it again.
pub(crate) async fn admin_resend_invitation(
    Extension(session): Extension<SessionState>,
    Extension(state): Extension<Arc<AdminState>>,
    services: AppServices,
    Path(id): Path<String>,
) -> Response {
    let Some(public_url) = super::public_url(&services.config) else {
        return json_error(
            StatusCode::CONFLICT,
            codes::SSO_PRECONDITION,
            "Set WEBAUTHN_RP_ORIGIN before sending invitations",
        );
    };
    let existing = match db::server::with_server_db(&services.server_db, {
        let id = id.clone();
        move |c| db::server::find_sso_invitation_by_id(c, &id)
    })
    .await
    {
        Ok(Some(i)) if i.accepted_at.is_none() && i.revoked_at.is_none() => i,
        Ok(_) => return json_error(StatusCode::NOT_FOUND, codes::INVITATION_INVALID, "No pending invitation with that id"),
        Err(e) => {
            tracing::error!(error = %e, "Could not read the SSO invitation");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
        }
    };
    if let Err(r) = admin::check_target(&services.config, &session, &existing.login) {
        return *r;
    }
    // The account may have signed in with a password since the invitation
    // was created: then it cannot be accepted, so do not send it again.
    match account_used(&services, &[existing.login.as_str()]).await {
        Ok(false) => {}
        Ok(true) => {
            return json_error(
                StatusCode::CONFLICT,
                codes::INVITATION_EXISTING_ACCOUNT,
                "This account has signed in since it was invited; revoke the invitation and ask the user to link SSO from Settings → Security",
            );
        }
        Err(e) => {
            tracing::error!(error = %e, "Could not check whether an invited account was used");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
        }
    }
    let provider = match oidc::provider_from_db(&services.server_db, &existing.provider_id).await {
        Ok(Some(p)) if p.enabled && provider_can_invite(&p) => p,
        Ok(_) => {
            return json_error(
                StatusCode::CONFLICT,
                codes::SSO_PRECONDITION,
                "That SSO provider cannot complete an invitation",
            );
        }
        Err(e) => {
            tracing::error!(error = %e, "Could not read the SSO provider for an invitation");
            return json_error(StatusCode::SERVICE_UNAVAILABLE, "SERVICE_UNAVAILABLE", "SSO provider configuration could not be read");
        }
    };
    if !state.take(&session.email) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, codes::RATE_LIMITED, "Too many invitations; wait a few minutes");
    }
    let token = new_invite_token();
    let token_hash = hash_invite_token(&token);
    let created = now();
    let expires_at = created + INVITE_TTL_SECS;
    let (id_db, hash_db) = (id.clone(), token_hash.clone());
    match db::server::with_server_db(&services.server_db, move |c| {
        db::server::rotate_sso_invitation_token(c, &id_db, &hash_db, created, expires_at)
    })
    .await
    {
        Ok(true) => {}
        Ok(false) => return json_error(StatusCode::NOT_FOUND, codes::INVITATION_INVALID, "No pending invitation with that id"),
        Err(e) => {
            tracing::error!(error = %e, "Could not update the SSO invitation");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
        }
    }
    let url = format!("{public_url}{INVITE_PATH}?token={token}");
    let sent = match send_invite_email(&services, &session, &existing.login, &provider.display_name, &url, expires_at).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, user = %existing.login, "Could not resend the SSO invitation email");
            false
        }
    };
    admin::log_action(&services, &session.email, "resend_invitation", &existing.login).await;
    let invitation = SsoInvitation {
        token_sha256: token_hash,
        last_sent_at: Some(created),
        expires_at,
        ..existing
    };
    no_store_json(
        StatusCode::OK,
        serde_json::json!({
            "invitation": view_invitation(invitation, created, Some(&provider.display_name)),
            "sent": sent,
            "inviteUrl": url,
        }),
    )
}

#[derive(Deserialize)]
pub struct RevokeQuery {
    #[serde(default, rename = "removeUser")]
    pub remove_user: bool,
}

async fn remove_invited_user(services: &AppServices, login: &str) -> bool {
    let input = serde_json::json!({ "op": "delete", "username": login });
    let removed_dir = match admin::directory(&services.config, input).await {
        Ok(_) => true,
        Err(ChangeError::UnknownUser) => true,
        Err(e) => {
            tracing::warn!(error = ?e, user = %login, "Could not remove the unaccepted invited user from the directory");
            false
        }
    };
    if !removed_dir {
        return false;
    }
    let l = login.to_string();
    if let Err(e) = db::server::with_server_db(&services.server_db, move |c| db::server::forget_user(c, &l)).await {
        tracing::warn!(error = %e, user = %login, "Could not remove the unaccepted invited user's server record");
    }
    services.db_pool_manager.flags().set_disabled(login, false);
    services.db_pool_manager.flags().set_must_change(login, false);
    true
}

/// `DELETE /api/admin/invitations/{id}`: revoke a pending invitation; with
/// `?removeUser=true`, also remove a directory user the invitation created
/// when it was never accepted and the account was never used (signed in or
/// has data). Otherwise only the invitation is revoked and `userKept` says
/// why (`used`, or `unavailable` when that could not be checked).
pub(crate) async fn admin_revoke_invitation(
    Extension(session): Extension<SessionState>,
    services: AppServices,
    Path(id): Path<String>,
    Query(q): Query<RevokeQuery>,
) -> Response {
    let existing = match db::server::with_server_db(&services.server_db, {
        let id = id.clone();
        move |c| db::server::find_sso_invitation_by_id(c, &id)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "Could not read the SSO invitation");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
        }
    };
    let (id_db, at) = (id.clone(), now());
    let removed = match db::server::with_server_db(&services.server_db, move |c| {
        db::server::revoke_sso_invitation(c, &id_db, at)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "Could not revoke the SSO invitation");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
        }
    };
    let mut user_removed = false;
    let mut user_kept: Option<&str> = None;
    if removed
        && let Some(i) = existing
    {
        admin::log_action(&services, &session.email, "revoke_invitation", &i.login).await;
        if q.remove_user && i.created_user {
            // Someone may have reset the password and the user signed in
            // meanwhile: never remove an account that has been used.
            match account_used(&services, &[i.login.as_str()]).await {
                Ok(false) => user_removed = remove_invited_user(&services, &i.login).await,
                Ok(true) => {
                    tracing::info!(admin = %session.email, user = %i.login, "Invitation revoked; the account has been used, so it was kept");
                    user_kept = Some("used");
                }
                Err(e) => {
                    tracing::warn!(error = %e, user = %i.login, "Invitation revoked; could not check whether the account was used, so it was kept");
                    user_kept = Some("unavailable");
                }
            }
        }
    }
    Json(serde_json::json!({ "removed": removed, "userRemoved": user_removed, "userKept": user_kept })).into_response()
}

// ---- Public invitation info and start --------------------------------------

#[derive(Deserialize)]
pub struct ProviderQuery {
    pub provider: Option<String>,
}

/// `GET /api/auth/invitations/{token}`: whether an invitation link is valid,
/// which login and provider it is for (for the onboarding page). Used, revoked
/// and expired invitations do not reveal the login.
pub(crate) async fn public_invitation(Path(token): Path<String>, services: AppServices) -> Response {
    let hash = hash_invite_token(&token);
    let invitation = match db::server::with_server_db(&services.server_db, move |c| {
        db::server::find_sso_invitation_by_token_hash(c, &hash)
    })
    .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "Could not read an SSO invitation");
            None
        }
    };
    let now = now();
    let invalid = |reason: &str| {
        serde_json::json!({ "valid": false, "reason": reason, "login": null, "provider": null })
    };
    let body = match invitation {
        None => invalid("invalid"),
        Some(i) if i.revoked_at.is_some() => invalid("revoked"),
        Some(i) if i.accepted_at.is_some() => invalid("used"),
        Some(i) if i.expires_at <= now => invalid("expired"),
        Some(i) => match oidc::provider_from_db(&services.server_db, &i.provider_id).await {
            Ok(Some(p)) if p.enabled && provider_can_invite(&p) => serde_json::json!({
                "valid": true,
                "reason": null,
                "login": i.login,
                "provider": { "id": p.id, "display_name": p.display_name },
            }),
            Ok(_) => invalid("provider"),
            Err(e) => {
                tracing::warn!(error = %e, "Could not read the SSO provider for an invitation");
                invalid("unavailable")
            }
        },
    };
    let mut resp = Json(body).into_response();
    crate::routes::files_share::public_headers(resp.headers_mut());
    resp
}

/// Validate an invitation token for starting OIDC: returns the invitation
/// and its token hash, or the error code for the onboarding page.
async fn valid_invitation(services: &AppServices, token: &str) -> Result<(SsoInvitation, String), &'static str> {
    let hash = hash_invite_token(token);
    let invitation = db::server::with_server_db(&services.server_db, {
        let hash = hash.clone();
        move |c| db::server::find_sso_invitation_by_token_hash(c, &hash)
    })
    .await
    .map_err(|_| "unavailable")?
    .ok_or("invalid")?;
    if invitation.revoked_at.is_some() {
        return Err("revoked");
    }
    if invitation.accepted_at.is_some() {
        return Err("used");
    }
    if invitation.expires_at <= now() {
        return Err("expired");
    }
    Ok((invitation, hash))
}

/// `GET /api/auth/invitations/{token}/start?provider=...`: start the OIDC
/// flow that will link the invited account and sign the user in. The provider
/// was chosen by the administrator when the invitation was created; a
/// different `?provider=` is refused.
pub(crate) async fn invitation_start(
    Path(token): Path<String>,
    services: AppServices,
    crate::routes::SecureCookies(secure): crate::routes::SecureCookies,
    Query(q): Query<ProviderQuery>,
    headers: HeaderMap,
) -> Response {
    let base = frontend_base(&services.config);
    let encoded_token = query_value(&token);
    let invitation = match valid_invitation(&services, &token).await {
        Ok((invitation, hash)) => (invitation, hash),
        Err(reason) => return redirect(&format!("{base}/onboarding?error={reason}"), vec![]),
    };
    let (invitation, token_hash) = invitation;
    if !oidc::mailbox_available(&services.config) || services.config.demo.mode {
        return redirect(&format!("{base}/onboarding?token={encoded_token}&error=unavailable"), vec![]);
    }
    let provider = match oidc::provider_from_db(&services.server_db, &invitation.provider_id).await {
        Ok(Some(p)) if p.enabled && provider_can_invite(&p) => p,
        Ok(_) => {
            return redirect(
                &format!("{base}/onboarding?token={encoded_token}&error=provider"),
                vec![],
            );
        }
        Err(e) => {
            tracing::warn!(provider = %invitation.provider_id, error = %e, "Could not read the SSO provider for an invitation");
            return redirect(
                &format!("{base}/onboarding?token={encoded_token}&error=unavailable"),
                vec![],
            );
        }
    };
    if let Some(requested) = q.provider.as_deref().map(str::trim).filter(|p| !p.is_empty())
        && requested != provider.id
    {
        return redirect(
            &format!("{base}/onboarding?token={encoded_token}&error=provider"),
            vec![],
        );
    }
    // Checked again when the provider sends the user back (in the accept
    // transaction); here so the user is not sent to the provider for nothing.
    match account_used(&services, &[invitation.login.as_str()]).await {
        Ok(false) => {}
        Ok(true) => return redirect(&format!("{base}/onboarding?token={encoded_token}&error=account_used"), vec![]),
        Err(e) => {
            tracing::warn!(error = %e, "OIDC invitation: could not check whether the account was used");
            return redirect(&format!("{base}/onboarding?token={encoded_token}&error=unavailable"), vec![]);
        }
    }
    let discovery = match oidc::discovery(&provider).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC provider discovery failed");
            return redirect(
                &format!("{base}/onboarding?token={encoded_token}&error=unavailable"),
                vec![],
            );
        }
    };
    let (nonce, verifier, challenge) = oidc::new_flow();
    let browser_id = crate::routes::auth::extract_browser_id(&headers).unwrap_or_default();
    // The raw token is sealed in the state so a failed callback can send the
    // user back to the onboarding page with the still-valid link.
    let state_extra = match serde_json::to_string(&InvitationState {
        invitation_id: invitation.id,
        token_hash,
        token: token.clone(),
        browser_id,
    }) {
        Ok(v) => v,
        Err(_) => {
            return redirect(&format!("{base}/onboarding?token={encoded_token}&error=failed"), vec![]);
        }
    };
    let Some(state) = oidc::seal_state(&nonce, "invite", &provider.id, &state_extra) else {
        return redirect(
            &format!("{base}/onboarding?token={encoded_token}&error=failed"),
            vec![],
        );
    };
    let url = oidc::auth_url(&provider, &discovery, &state, &nonce, &challenge, Some(&invitation.login));
    redirect(&url, vec![set_cookie(&nonce, &verifier, secure, STATE_TTL_SECS)])
}

/// Whether the invited login may still be onboarded, and its spelling in the
/// user directory. `Err` is the onboarding page's reason code.
pub(super) async fn active_invited_login(services: &AppServices, login: &str) -> Result<String, &'static str> {
    if services.db_pool_manager.flags().is_disabled(login) {
        return Err("disabled");
    }
    match db::server::with_server_db(&services.server_db, {
        let login = login.to_string();
        move |c| db::server::get_user_ci(c, &login)
    })
    .await
    {
        Ok(Some(user)) if user.disabled_at.is_some() || user.deletion_pending_at.is_some() => return Err("disabled"),
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(error = %e, "OIDC invitation: could not read the invited account");
            return Err("unavailable");
        }
    }
    match crate::users::listing::listed_active_login(&services.config, login).await {
        Ok(Some(listed)) => Ok(listed),
        Ok(None) => Err("disabled"),
        Err(e) => {
            tracing::warn!(error = %e, "OIDC invitation: the user directory could not be read");
            Err("unavailable")
        }
    }
}


/// Notify the user that their account was linked through an invitation. The
/// bundled mail server gets a notice over LMTP, like fetched mail, so the
/// user finds it in their Inbox. Best effort: a failure is logged and never
/// blocks the sign-in that just succeeded.
pub(super) async fn notify_invitation_accepted(
    config: &crate::config::AppConfig,
    login: &str,
    provider_name: &str,
) {
    let Some(target) = crate::fetch::LmtpTarget::from_config(config) else {
        tracing::info!(user = %login, "SSO invitation accepted; no LMTP server is configured to notify the user");
        return;
    };
    let domain = config
        .webauthn_rp_origin
        .as_deref()
        .and_then(|o| url::Url::parse(o).ok())
        .and_then(|u| u.host_str().map(str::to_string))
        .or_else(|| login.rsplit_once('@').map(|(_, d)| d.to_string()))
        .unwrap_or_else(|| "localhost".to_string());
    let from = format!("noreply@{domain}");
    let when = chrono::Utc::now().format("%Y-%m-%d %H:%M UTC");
    let message = SendableMessage {
        from: from.clone(),
        to: vec![login.to_string()],
        cc: vec![],
        bcc: vec![],
        subject: "Your Rave account was linked to single sign-on".to_string(),
        text_body: format!(
            "Hello,\n\nYour Rave account ({login}) was linked to the single sign-on provider {provider_name} on {when}.\n\
             This happened by accepting an invitation an administrator sent you.\n\n\
             If you did not expect this, contact your administrator.\n"
        ),
        html_body: None,
        in_reply_to: None,
        reply_to: None,
        references: None,
        attachments: vec![],
        auto_submitted: false,
        filter_forward: false,
        pgp: None,
        calendar: None,
    };
    let message_id = format!("<{}@{domain}>", uuid::Uuid::new_v4());
    let bytes = match crate::routes::send::build_rfc822_bytes(&message, &message_id) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!(error = %e, user = %login, "Could not build the SSO link notification email");
            return;
        }
    };
    let recipient = target.recipient_for(login);
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::fetch::lmtp::deliver(&target.host, target.port, &from, &recipient, &bytes),
    )
    .await;
    match outcome {
        Ok(Ok(crate::fetch::lmtp::LmtpOutcome::Delivered)) => {
            tracing::info!(user = %login, "Notified the user of the linked SSO account");
        }
        Ok(Ok(other)) => {
            tracing::warn!(user = %login, ?other, "The SSO link notification was not delivered");
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, user = %login, "The SSO link notification could not be delivered");
        }
        Err(_) => {
            tracing::warn!(user = %login, "The SSO link notification timed out");
        }
    }
}
