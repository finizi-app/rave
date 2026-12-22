//! SSO-only authentication policy.
//!
//! - `GET/PUT /api/admin/sso/policy` (administrators): the stored setting
//!   "Only allow SSO for authentication", its preconditions, and the list of
//!   users without an SSO link.
//!
//! The effective policy is `stored_sso_only && !DISABLE_SSO_ONLY`. The
//! environment variable is the break-glass switch: it never rewrites the
//! stored row, so removing it and restarting restores the stored policy.

use std::collections::HashSet;

use axum::Extension;
use crate::auth::oidc;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::auth::session::{AuthMethod, SessionState};
use crate::config::AppConfig;
use crate::db;
use crate::db::server::OidcLink;
use crate::error::codes;
use crate::routes::AppServices;
use crate::routes::admin;
use crate::routes::auth::json_error;

/// Local sign-ins hold the policy lock shared from their final SSO-only
/// check until their session exists, so any number of them run at once.
pub(crate) async fn shared(admin: &admin::AdminState) -> tokio::sync::RwLockReadGuard<'_, ()> {
    admin.sso_policy.read().await
}

/// Changes that can affect SSO-only sign-in and the last administrator who
/// can sign in (the policy, providers and links) hold the policy lock alone
/// around their check and write: they wait for local sign-ins in flight, and
/// sign-ins that start meanwhile wait for them.
pub(crate) async fn exclusive(admin: &admin::AdminState) -> tokio::sync::RwLockWriteGuard<'_, ()> {
    admin.sso_policy.write().await
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Whether SSO-only is in effect now (stored setting, unless the startup
/// environment override DISABLE_SSO_ONLY is set).
pub(crate) async fn active(config: &AppConfig, server_db: &db::server::ServerDb) -> Result<bool, String> {
    if config.disable_sso_only {
        return Ok(false);
    }
    stored(server_db).await
}

/// The stored SSO-only setting, ignoring the DISABLE_SSO_ONLY startup
/// override. Lockout guards use this so the stored policy is still safe when
/// the override is later removed.
pub(crate) async fn stored(server_db: &db::server::ServerDb) -> Result<bool, String> {
    db::server::with_server_db(server_db, db::server::sso_only).await
}

/// The 403 answer for a local (password/passkey/authenticator/MFA) sign-in
/// attempt while SSO-only is in effect.
pub(crate) fn sso_required_response() -> Response {
    json_error(StatusCode::FORBIDDEN, codes::SSO_REQUIRED, "Sign in with single sign-on is required on this server")
}

/// Which link would be removed by a change (to check the last-admin guard).
#[derive(Clone, Copy)]
pub(crate) enum Exclude<'a> {
    None,
    Link { user_hash: &'a str, provider_id: &'a str },
    Provider(&'a str),
}

struct PolicySnapshot {
    enabled_providers: HashSet<String>,
    enabled_provider_count: usize,
    links: Vec<OidcLink>,
    directory: Vec<(String, bool, String)>,
    active_directory: HashSet<String>,
    inactive_users: HashSet<String>,
}

async fn snapshot(services: &AppServices) -> Result<PolicySnapshot, String> {
    let providers = db::server::with_server_db(&services.server_db, db::server::list_oidc_providers).await?;
    let links = db::server::with_server_db(&services.server_db, db::server::list_oidc_links).await?;
    let users = db::server::with_server_db(&services.server_db, db::server::list_users).await?;
    let directory = super::invitations::directory_users(services)
        .await
        .map_err(|e| format!("the user directory could not be read: {e:?}"))?;
    let enabled_providers: HashSet<String> =
        providers.iter().filter(|p| p.enabled).map(|p| p.id.clone()).collect();
    let active_directory: HashSet<String> = directory
        .iter()
        .filter(|(_, disabled, _)| !disabled)
        .map(|(login, _, _)| login.trim().to_lowercase())
        .collect();
    let inactive_users: HashSet<String> = users
        .into_iter()
        .filter(|u| u.disabled_at.is_some() || u.deletion_pending_at.is_some())
        .map(|u| u.login.to_lowercase())
        .collect();
    let enabled_provider_count = enabled_providers.len();
    Ok(PolicySnapshot {
        enabled_providers,
        enabled_provider_count,
        links,
        directory,
        active_directory,
        inactive_users,
    })
}

impl PolicySnapshot {
    fn admin_links(&self, config: &AppConfig, exclude: Exclude<'_>) -> Vec<OidcLink> {
        let excluded_link = match exclude {
            Exclude::Link { user_hash, provider_id } => Some((user_hash, provider_id)),
            _ => None,
        };
        self.links
            .iter()
            .filter(|l| {
                self.enabled_providers.contains(&l.provider_id)
                    && config.is_admin(&l.login)
                    && self.active_directory.contains(&l.login.trim().to_lowercase())
                    && !self.inactive_users.contains(&l.login.to_lowercase())
                    && match exclude {
                        Exclude::Link { .. } => !excluded_link
                            .is_some_and(|(h, p)| l.user_hash == h && l.provider_id == p),
                        Exclude::Provider(id) => l.provider_id != id,
                        Exclude::None => true,
                    }
            })
            .cloned()
            .collect()
    }

    fn qualifying_links(&self, config: &AppConfig, exclude: Exclude<'_>) -> Vec<OidcLink> {
        self.admin_links(config, exclude)
            .into_iter()
            .filter(|l| l.last_login_at.is_some())
            .collect()
    }

    fn unlinked_admins(&self, config: &AppConfig) -> Vec<String> {
        let linked: HashSet<String> = self
            .links
            .iter()
            .filter(|l| self.enabled_providers.contains(&l.provider_id))
            .map(|l| l.login.trim().to_lowercase())
            .collect();
        let mut missing: Vec<String> = self
            .active_directory
            .iter()
            .filter(|login| config.is_admin(login) && !self.inactive_users.contains(*login) && !linked.contains(*login))
            .cloned()
            .collect();
        missing.sort();
        missing
    }

    fn unlinked_users(&self) -> Vec<String> {
        let linked: HashSet<String> = self
            .links
            .iter()
            .filter(|l| self.enabled_providers.contains(&l.provider_id))
            .map(|l| l.login.to_lowercase())
            .collect();
        self.directory
            .iter()
            .filter(|(login, disabled, _)| !disabled && !linked.contains(login))
            .map(|(login, _, _)| login.clone())
            .collect()
    }
}

/// True when `exclude` is changed and no administrator link that can sign in
/// remains. Used by the provider/unlink routes while SSO-only is stored.
pub(crate) async fn would_lock_out(services: &AppServices, exclude: Exclude<'_>) -> Result<bool, String> {
    let snapshot = snapshot(services).await?;
    if snapshot.admin_links(&services.config, Exclude::None).is_empty() {
        return Ok(false);
    }
    Ok(snapshot.admin_links(&services.config, exclude).is_empty())
}

/// Refuse a provider/link change that would leave SSO-only sign-in without an
/// administrator who can sign in. Callers hold [`exclusive`] around the check
/// and the change.
pub(crate) async fn ensure_not_locked_out(services: &AppServices, exclude: Exclude<'_>) -> Result<(), Response> {
    match stored(&services.server_db).await {
        Ok(true) => match would_lock_out(services, exclude).await {
            Ok(true) => Err(json_error(
                StatusCode::CONFLICT,
                codes::SSO_ADMIN_LOCKOUT,
                "This is the last SSO provider or administrator link that can sign in; disable SSO-only sign-in first",
            )),
            Ok(false) => Ok(()),
            Err(e) => {
                tracing::error!(error = %e, "Could not check the last administrator SSO provider");
                Err(json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL_ERROR",
                    "Could not check SSO-only sign-in",
                ))
            }
        },
        Ok(false) => Ok(()),
        Err(e) => {
            tracing::error!(error = %e, "Could not read the SSO-only policy");
            Err(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL_ERROR",
                "Could not check SSO-only sign-in",
            ))
        }
    }
}

/// Whether the current request's session proves a successful SSO sign-in for
/// an administrator (the activation prerequisite).
async fn current_session_qualified(services: &AppServices, session: &SessionState) -> Result<bool, String> {
    if session.auth_method != AuthMethod::Oidc || !services.config.is_admin(&session.email) {
        return Ok(false);
    }
    if !services.config.is_configured_server(&session.imap_host, session.imap_port, session.imap_tls) {
        return Ok(false);
    }
    let Some(identity) = crate::auth::oidc::parse_mail_secret(&session.password) else {
        return Ok(false);
    };
    let providers = db::server::with_server_db(&services.server_db, db::server::list_oidc_providers).await?;
    if !providers.iter().any(|p| p.enabled && p.id == identity.provider) {
        return Ok(false);
    }
    let link = db::server::with_server_db(&services.server_db, {
        let hash = session.user_hash.clone();
        let provider_id = identity.provider.clone();
        move |c| db::server::find_oidc_link_by_user(c, &hash, &provider_id)
    })
    .await?;
    Ok(link.is_some_and(|l| {
        l.provider_id == identity.provider
            && l.issuer == identity.issuer
            && l.subject == identity.subject
            && l.login.eq_ignore_ascii_case(session.email.trim())
            && l.last_login_at.is_some()
    }))
}

async fn policy_payload(services: &AppServices, session: &SessionState) -> Result<serde_json::Value, String> {
    let stored = db::server::with_server_db(&services.server_db, db::server::sso_only).await?;
    let effective = stored && !services.config.disable_sso_only;
    let snapshot = snapshot(services).await?;
    let qualifying = snapshot.qualifying_links(&services.config, Exclude::None);
    let qualifying_admins: HashSet<String> = qualifying.iter().map(|l| l.user_hash.clone()).collect();
    let session_qualified = current_session_qualified(services, session).await?;
    let public_url = super::public_url(&services.config).is_some();
    let directory = services.config.user_directory_command.is_some();
    let mailbox_configured = oidc::mailbox_available(&services.config) && !services.config.demo.mode;
    let unlinked_admins = snapshot.unlinked_admins(&services.config);
    let unlinked_users = snapshot.unlinked_users();
    let can_enable = stored
        || (directory
            && public_url
            && mailbox_configured
            && snapshot.enabled_provider_count > 0
            && session_qualified);

    Ok(serde_json::json!({
        "ssoOnly": stored,
        "active": effective,
        "override": services.config.disable_sso_only,
        "canEnable": can_enable,
        "currentSessionOidc": session.auth_method == AuthMethod::Oidc,
        "currentAdminQualified": session_qualified,
        "qualifyingAdmins": qualifying_admins.len(),
        "enabledProviders": snapshot.enabled_provider_count,
        "publicUrlConfigured": public_url,
        "directoryConfigured": directory,
        "mailboxConfigured": mailbox_configured,
        "unlinkedAdmins": unlinked_admins,
        "unlinkedUsers": unlinked_users,
    }))
}

/// `GET /api/admin/sso/policy`
pub(crate) async fn get_policy(
    Extension(session): Extension<SessionState>,
    services: AppServices,
) -> Response {
    match policy_payload(&services, &session).await {
        Ok(body) => Json(body).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "Could not read SSO-only policy");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred")
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyBody {
    sso_only: bool,
}

/// Tear down the non-session work still attached to users whose last session
/// was just revoked when SSO-only was enabled: push subscriptions, background
/// watch/fetch workers and open event streams. App tokens and other non-SSO
/// access keep working.
async fn teardown_revoked_sessions(services: &AppServices, user_hashes: &[String]) {
    for user_hash in user_hashes {
        if services.store.has_user_sessions(user_hash) {
            continue;
        }
        if let Some(push) = crate::web_push::global() {
            push.unsubscribe_all(user_hash).await;
        }
        if let Some(watch) = crate::realtime::background::global() {
            watch.forget(user_hash).await;
        }
        if let Some(fetch) = &services.fetch {
            fetch.forget_session(user_hash);
        }
        services.event_bus.drop_user(user_hash).await;
    }
}

/// `PUT /api/admin/sso/policy`: enable or disable SSO-only. Enabling needs a
/// session that signed in through SSO for an administrator whose link has
/// completed a successful SSO login (and an enabled provider, directory and
/// public URL so invitations can be sent).
pub(crate) async fn put_policy(
    Extension(session): Extension<SessionState>,
    services: AppServices,
    Json(body): Json<PolicyBody>,
) -> Response {
    let _guard = exclusive(&services.admin).await;
    let stored = match db::server::with_server_db(&services.server_db, db::server::sso_only).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(error = %e, "Could not read SSO-only policy");
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
        }
    };
    if stored == body.sso_only {
        return match policy_payload(&services, &session).await {
            Ok(p) => Json(p).into_response(),
            Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred"),
        };
    }
    if body.sso_only {
        if services.config.user_directory_command.is_none() || super::public_url(&services.config).is_none() {
            return json_error(
                StatusCode::CONFLICT,
                codes::SSO_PRECONDITION,
                "A user directory and public URL (WEBAUTHN_RP_ORIGIN) are required before SSO-only can be enabled",
            );
        }
        if !oidc::mailbox_available(&services.config) || services.config.demo.mode {
            return json_error(
                StatusCode::CONFLICT,
                codes::SSO_PRECONDITION,
                "SSO mailbox sign-in is not configured on this server",
            );
        }
        let providers = match db::server::with_server_db(&services.server_db, db::server::list_oidc_providers).await {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, "Could not read SSO providers");
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
            }
        };
        if !providers.iter().any(|p| p.enabled) {
            return json_error(
                StatusCode::CONFLICT,
                codes::SSO_PRECONDITION,
                "Enable an SSO provider before enabling SSO-only sign-in",
            );
        }
        match current_session_qualified(&services, &session).await {
            Ok(true) => {}
            Ok(false) => {
                return json_error(
                    StatusCode::CONFLICT,
                    codes::SSO_PRECONDITION,
                    "Link your SSO account and sign in with it successfully before enabling SSO-only sign-in",
                );
            }
            Err(e) => {
                tracing::error!(error = %e, "Could not check the administrator's SSO link");
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
            }
        }
    }
    let at = now();
    let (by, enabled) = (session.email.clone(), body.sso_only);
    // Under DISABLE_SSO_ONLY enabling only stores the setting: local sessions
    // stay, in memory and on disk alike.
    let revoke_local = enabled && !services.config.disable_sso_only;
    let updated = db::server::with_server_db(&services.server_db, move |c| {
        db::server::set_sso_only(c, enabled, revoke_local, &by, at)
    })
    .await;
    if let Err(e) = updated {
        tracing::error!(error = %e, "Could not save SSO-only policy");
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred");
    }
    let action = if body.sso_only { "enable_sso_only" } else { "disable_sso_only" };
    admin::log_action(&services, &session.email, action, "sso_only").await;
    if body.sso_only {
        if services.config.disable_sso_only {
            tracing::info!(
                admin = %session.email,
                "Administrator enabled SSO-only sign-in (stored; bypassed by DISABLE_SSO_ONLY)"
            );
        } else {
            let (revoked, user_hashes) = services.store.revoke_non_oidc_sessions();
            teardown_revoked_sessions(&services, &user_hashes).await;
            tracing::info!(admin = %session.email, revoked, "Administrator enabled SSO-only sign-in");
        }
    } else {
        tracing::info!(admin = %session.email, "Administrator disabled SSO-only sign-in");
    }
    match policy_payload(&services, &session).await {
        Ok(p) => Json(p).into_response(),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "An internal error occurred"),
    }
}
