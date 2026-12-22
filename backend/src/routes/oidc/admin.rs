use axum::{Extension, Json};
use super::*;
use crate::auth::session::SessionState;
use crate::calendar::http::PrivateHosts;
use crate::db::server::OidcProviderRecord;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AdminProviderView {
    id: String,
    display_name: String,
    issuer: String,
    client_id: String,
    redirect_uri: String,
    scopes: String,
    enabled: bool,
    trusted_admin_two_step: bool,
    has_secret: bool,
    created_at: i64,
    updated_at: i64,
    suggested_redirect_uri: Option<String>,
}

fn provider_view(config: &AppConfig, record: OidcProviderRecord) -> AdminProviderView {
    AdminProviderView {
        suggested_redirect_uri: suggested_redirect_uri(config, &record.id),
        id: record.id,
        display_name: record.display_name,
        issuer: record.issuer,
        client_id: record.client_id,
        redirect_uri: record.redirect_uri,
        scopes: record.scopes,
        enabled: record.enabled,
        trusted_admin_two_step: record.trusted_admin_two_step,
        has_secret: record.client_secret_sealed.is_some(),
        created_at: record.created_at,
        updated_at: record.updated_at,
    }
}

pub async fn admin_list(services: AppServices) -> Result<Json<serde_json::Value>, Response> {
    let records = db::server::with_server_db(&services.server_db, db::server::list_oidc_providers)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "Could not list OIDC providers");
            admin_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not read SSO providers")
        })?;
    let providers: Vec<AdminProviderView> = records.into_iter().map(|r| provider_view(&services.config, r)).collect();
    Ok(Json(serde_json::json!({
        "providers": providers,
        "suggestedRedirectUriTemplate": public_url(&services.config).map(|u| format!("{u}/api/auth/oidc/{{id}}/callback")),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminProviderPayload {
    #[serde(default)]
    id: String,
    display_name: String,
    issuer: String,
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    clear_secret: bool,
    redirect_uri: String,
    scopes: String,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default)]
    trusted_admin_two_step: bool,
}

fn default_enabled() -> bool {
    true
}

fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id.as_bytes().first().is_some_and(|b| b.is_ascii_alphanumeric())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn validate_payload(payload: &AdminProviderPayload, policy: &PrivateHosts) -> Result<(), &'static str> {
    if payload.display_name.trim().is_empty() || payload.display_name.len() > 100 {
        return Err("Display name is required");
    }
    if !oidc::valid_endpoint_url(policy, &payload.issuer) {
        return Err("Issuer must be an https URL (private hosts need OIDC_ALLOWED_PRIVATE_HOSTS)");
    }
    if payload.client_id.trim().is_empty() {
        return Err("Client ID is required");
    }
    if !oidc::valid_redirect_uri(&payload.redirect_uri) {
        return Err("Redirect URI must be an absolute http(s) URL with a host and path");
    }
    if !payload.scopes.split_whitespace().any(|s| s == "openid") {
        return Err("Scopes must include openid");
    }
    Ok(())
}

fn policy_or_error(services: &AppServices) -> Result<PrivateHosts, Response> {
    oidc::private_hosts(&services.config).map_err(|e| {
        tracing::error!(error = %e, "OIDC_ALLOWED_PRIVATE_HOSTS is invalid");
        admin_error(StatusCode::SERVICE_UNAVAILABLE, "SSO configuration is not available")
    })
}

pub async fn admin_create(
    Extension(session): Extension<SessionState>,
    services: AppServices,
    Json(payload): Json<AdminProviderPayload>,
) -> Result<Json<serde_json::Value>, Response> {
    let id = payload.id.trim().to_string();
    if !valid_provider_id(&id) {
        return Err(admin_error(StatusCode::BAD_REQUEST, "Provider ID must use lower-case letters, digits, - or _"));
    }
    let policy = policy_or_error(&services)?;
    validate_payload(&payload, &policy).map_err(|m| admin_error(StatusCode::BAD_REQUEST, m))?;
    let _policy_guard = super::policy::exclusive(&services.admin).await;
    let saved = save_admin_provider(&services, &id, payload, None).await?;
    crate::routes::admin::log_action(&services, &session.email, "add_sso_provider", &id).await;
    Ok(saved)
}

pub async fn admin_update(
    Path(id): Path<String>,
    Extension(session): Extension<SessionState>,
    services: AppServices,
    Json(payload): Json<AdminProviderPayload>,
) -> Result<Json<serde_json::Value>, Response> {
    if !valid_provider_id(&id) {
        return Err(admin_error(StatusCode::BAD_REQUEST, "Invalid provider ID"));
    }
    let policy = policy_or_error(&services)?;
    validate_payload(&payload, &policy).map_err(|m| admin_error(StatusCode::BAD_REQUEST, m))?;
    let _policy_guard = super::policy::exclusive(&services.admin).await;
    let existing = db::server::with_server_db(&services.server_db, {
        let id = id.clone();
        move |c| db::server::get_oidc_provider(c, &id)
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "Could not read OIDC provider");
        admin_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not read SSO provider")
    })?;
    let Some(existing) = existing else {
        return Err(admin_error(StatusCode::NOT_FOUND, "SSO provider not found"));
    };
    let saved = save_admin_provider(&services, &id, payload, Some(existing)).await?;
    crate::routes::admin::log_action(&services, &session.email, "update_sso_provider", &id).await;
    Ok(saved)
}

async fn save_admin_provider(
    services: &AppServices,
    id: &str,
    payload: AdminProviderPayload,
    existing: Option<OidcProviderRecord>,
) -> Result<Json<serde_json::Value>, Response> {
    let now = oidc::now();
    let (created_at, old_seal) = existing
        .as_ref()
        .map(|e| (e.created_at, e.client_secret_sealed.clone()))
        .unwrap_or((now, None));
    let secret = payload.client_secret.trim();
    let sealed = if payload.clear_secret {
        None
    } else if !secret.is_empty() {
        Some(oidc::seal_secret(secret).ok_or_else(|| admin_error(StatusCode::SERVICE_UNAVAILABLE, "SSO encryption is not available"))?)
    } else {
        old_seal
    };
    let issuer = payload.issuer.trim().trim_end_matches('/').to_string();
    let issuer_changed = existing
        .as_ref()
        .is_some_and(|old| old.issuer.trim_end_matches('/') != issuer);
    let disabled_now = existing
        .as_ref()
        .is_some_and(|old| old.enabled && !payload.enabled);
    if issuer_changed || disabled_now {
        super::policy::ensure_not_locked_out(services, super::policy::Exclude::Provider(id)).await?;
    }
    if issuer_changed {
        revoke_provider_links(services, id).await;
    }
    let record = OidcProviderRecord {
        id: id.to_string(),
        display_name: payload.display_name.trim().to_string(),
        issuer,
        client_id: payload.client_id.trim().to_string(),
        client_secret_sealed: sealed,
        redirect_uri: payload.redirect_uri.trim().to_string(),
        scopes: payload.scopes.split_whitespace().collect::<Vec<_>>().join(" "),
        enabled: payload.enabled,
        trusted_admin_two_step: payload.trusted_admin_two_step,
        created_at,
        updated_at: now,
    };
    if existing.is_some() {
        db::server::with_server_db(&services.server_db, move |c| db::server::save_oidc_provider(c, &record))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, provider = %id, "Could not save OIDC provider");
                admin_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not save SSO provider")
            })?;
    } else {
        let created = db::server::with_server_db(&services.server_db, move |c| db::server::create_oidc_provider(c, &record))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, provider = %id, "Could not save OIDC provider");
                admin_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not save SSO provider")
            })?;
        if !created {
            return Err(admin_error(StatusCode::CONFLICT, "An SSO provider with this ID already exists"));
        }
    }
    oidc::invalidate_provider_cache(id);
    oidc::sync_enabled_marker(&services.config, &services.server_db).await;
    if issuer_changed || disabled_now {
        services.store.revoke_all_oidc_sessions_for_provider(id);
    }
    let saved = db::server::with_server_db(&services.server_db, {
        let id = id.to_string();
        move |c| db::server::get_oidc_provider(c, &id)
    })
    .await
    .ok()
    .flatten();
    let provider = saved.map(|r| provider_view(&services.config, r));
    Ok(Json(serde_json::json!({ "provider": provider })))
}

/// Best-effort revocation of every stored refresh token of a provider.
async fn revoke_provider_links(services: &AppServices, provider_id: &str) {
    let Ok(Some(provider)) = oidc::provider_from_db(&services.server_db, provider_id).await else { return };
    let links = match db::server::with_server_db(&services.server_db, {
        let id = provider_id.to_string();
        move |c| db::server::list_oidc_links_by_provider(c, &id)
    })
    .await
    {
        Ok(links) => links,
        Err(e) => {
            tracing::warn!(provider = provider_id, error = %e, "Could not read OIDC links for revocation");
            return;
        }
    };
    for link in links {
        oidc::forget_link_cache(&link.issuer, &link.subject);
        if let Some(refresh) = link.refresh_sealed.as_deref().and_then(oidc::open_refresh) {
            oidc::revoke(&provider, &refresh).await;
        }
    }
}

pub async fn admin_delete(
    Path(id): Path<String>,
    Extension(session): Extension<SessionState>,
    services: AppServices,
) -> Result<Json<serde_json::Value>, Response> {
    let _policy_guard = super::policy::exclusive(&services.admin).await;
    super::policy::ensure_not_locked_out(&services, super::policy::Exclude::Provider(&id)).await?;
    revoke_provider_links(&services, &id).await;
    let removed = db::server::with_server_db(&services.server_db, {
        let id = id.clone();
        move |c| db::server::delete_oidc_provider(c, &id)
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, provider = %id, "Could not delete OIDC provider");
        admin_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not delete SSO provider")
    })?;
    oidc::invalidate_provider_cache(&id);
    oidc::sync_enabled_marker(&services.config, &services.server_db).await;
    services.store.revoke_all_oidc_sessions_for_provider(&id);
    if removed {
        crate::routes::admin::log_action(&services, &session.email, "delete_sso_provider", &id).await;
    }
    Ok(Json(serde_json::json!({ "removed": removed })))
}

/// Remove a login's SSO links (all, or only `provider`): the link rows, the
/// SSO sessions made through them and any cached refresh, and (best effort)
/// the stored refresh tokens at the provider. Used when an administrator
/// resets the user's password or two-step verification, or removes a link.
/// Returns the providers whose link went.
pub(crate) async fn remove_user_links(services: &AppServices, login: &str, provider: Option<&str>) -> Result<Vec<String>, String> {
    let _policy_guard = super::policy::exclusive(&services.admin).await;
    let links = db::server::with_server_db(&services.server_db, {
        let login = login.to_string();
        move |c| db::server::list_oidc_links_by_login(c, &login)
    })
    .await?;
    let mut removed = Vec::new();
    for link in links.into_iter().filter(|l| provider.is_none_or(|p| l.provider_id == p)) {
        let gone = db::server::with_server_db(&services.server_db, {
            let (hash, id) = (link.user_hash.clone(), link.provider_id.clone());
            move |c| db::server::delete_oidc_link(c, &hash, &id)
        })
        .await?;
        services.store.revoke_oidc_sessions_for_provider(&link.user_hash, &link.provider_id);
        oidc::forget_link_cache(&link.issuer, &link.subject);
        if let Some(refresh) = link.refresh_sealed.as_deref().and_then(oidc::open_refresh)
            && let Ok(Some(p)) = oidc::provider_from_db(&services.server_db, &link.provider_id).await
        {
            oidc::revoke(&p, &refresh).await;
        }
        if gone && !removed.contains(&link.provider_id) {
            removed.push(link.provider_id);
        }
    }
    Ok(removed)
}

/// A login's links for the administrators' Users page.
pub(crate) async fn user_links(services: &AppServices, login: &str) -> Result<Vec<serde_json::Value>, String> {
    let login = login.to_string();
    db::server::with_server_db(&services.server_db, move |c| {
        let names: std::collections::HashMap<String, String> =
            db::server::list_oidc_providers(c)?.into_iter().map(|p| (p.id, p.display_name)).collect();
        Ok(db::server::list_oidc_links_by_login(c, &login)?
            .into_iter()
            .map(|l| {
                serde_json::json!({
                    "displayName": names.get(&l.provider_id).cloned().unwrap_or_else(|| l.provider_id.clone()),
                    "providerId": l.provider_id,
                    "email": l.email,
                })
            })
            .collect())
    })
    .await
}
