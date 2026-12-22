use super::*;
use axum::routing::post;
use axum::{Extension, Json, Router};
use base64::Engine;
use serde::Deserialize;

/// State of Rave's internal SSO introspection listener (not on the public API
/// router). Dovecot sends Rave's short-lived signed mailbox tokens here.
pub struct InternalSso {
    pub config: Arc<AppConfig>,
    pub server_db: Arc<db::server::ServerDb>,
    pub db_pool_manager: Arc<DbPoolManager>,
    pub store: Arc<crate::auth::session::SessionStore>,
}

/// The internal introspection router: POST with a small body cap and its own
/// shared secret. Rate limiting is keyed on the verified token's user, not on
/// the caller (which is always Dovecot), so one user cannot starve another.
pub fn internal_router(state: Arc<InternalSso>) -> Router {
    Router::new()
        .route("/internal/sso/introspect", post(introspect))
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024))
        .layer(Extension(state))
}

#[derive(Deserialize)]
pub struct IntrospectForm {
    token: Option<String>,
}

static INTROSPECT_BUCKETS: std::sync::LazyLock<dashmap::DashMap<String, (i64, u32)>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

fn introspect_rate_ok(user: &str) -> bool {
    let now = oidc::now();
    if INTROSPECT_BUCKETS.len() > 2048 {
        INTROSPECT_BUCKETS.retain(|_, (start, _)| now - *start < INTROSPECT_PERIOD_SECS);
    }
    let mut entry = INTROSPECT_BUCKETS.entry(user.to_string()).or_insert((now, 0));
    if now - entry.0 >= INTROSPECT_PERIOD_SECS {
        *entry = (now, 0);
    }
    if entry.1 >= INTROSPECT_BURST {
        return false;
    }
    entry.1 += 1;
    true
}

fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Basic ")?
        .trim();
    let decoded = base64::engine::general_purpose::STANDARD.decode(raw).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (user, pass) = text.split_once(':')?;
    Some((user.to_string(), pass.to_string()))
}

/// Whether the request's HTTP Basic password is the shared secret from
/// `SSO_INTROSPECT_SECRET_FILE`. The file is read on every request.
fn introspect_secret_matches(config: &AppConfig, headers: &HeaderMap) -> bool {
    let Some(path) = config.sso_introspect_secret_file.as_deref().map(str::trim).filter(|p| !p.is_empty()) else {
        return false;
    };
    let Ok(secret) = std::fs::read_to_string(path) else { return false };
    let secret = secret.trim();
    if secret.is_empty() {
        return false;
    }
    let Some((user, pass)) = basic_credentials(headers) else { return false };
    user == "dovecot" && oidc::constant_time_eq(pass.as_bytes(), secret.as_bytes())
}

/// `POST /internal/sso/introspect`: Dovecot's OAuth2 introspection asks
/// whether a Rave mailbox token is active and which mailbox it opens. Only an
/// enrolled, non-disabled, non-deleted directory account linked to the
/// identity, with its live session and enabled provider, gets a username back.
pub async fn introspect(
    Extension(state): Extension<Arc<InternalSso>>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<IntrospectForm>,
) -> Response {
    if !introspect_secret_matches(&state.config, &headers) {
        tracing::warn!(reason = "unauthorized", "SSO mailbox introspection refused");
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "active": false }))).into_response();
    }
    let Some(token) = form.token.filter(|t| !t.is_empty()) else {
        tracing::warn!(reason = "missing_token", "SSO mailbox introspection inactive");
        return Json(serde_json::json!({ "active": false })).into_response();
    };
    let token = match oidc::verify_mailbox_token(&token) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(reason = %e, "SSO mailbox introspection inactive");
            return Json(serde_json::json!({ "active": false })).into_response();
        }
    };
    if !introspect_rate_ok(&token.user_hash) {
        tracing::warn!(reason = "rate_limited", "SSO mailbox introspection inactive");
        return Json(serde_json::json!({ "active": false })).into_response();
    }
    if token.session_ref.is_empty() || !state.store.has_active_oidc_session_ref(&token.session_ref) {
        tracing::warn!(reason = "signed_out", "SSO mailbox introspection inactive");
        return Json(serde_json::json!({ "active": false })).into_response();
    }
    let link = match db::server::with_server_db(&state.server_db, {
        let provider_id = token.provider.clone();
        let issuer = token.issuer.clone();
        let subject = token.subject.clone();
        move |c| db::server::find_oidc_link_by_subject(c, &provider_id, &issuer, &subject)
    })
    .await
    {
        Ok(Some(link)) => link,
        Ok(None) => {
            tracing::warn!(reason = "not_linked", "SSO mailbox introspection inactive");
            return Json(serde_json::json!({ "active": false })).into_response();
        }
        Err(e) => {
            tracing::warn!(error = %e, "Could not read the SSO link for mailbox introspection");
            return Json(serde_json::json!({ "active": false })).into_response();
        }
    };
    if link.provider_id != token.provider
        || link.user_hash != token.user_hash
        || link.login != token.login
    {
        tracing::warn!(reason = "token_mismatch", "SSO mailbox introspection inactive");
        return Json(serde_json::json!({ "active": false })).into_response();
    }
    match oidc::provider_from_db(&state.server_db, &token.provider).await {
        Ok(Some(provider)) if provider.enabled => {}
        _ => {
            tracing::warn!(reason = "provider_disabled", "SSO mailbox introspection inactive");
            return Json(serde_json::json!({ "active": false })).into_response();
        }
    }
    if let Err(e) = oidc::check_link_account_active(
        &state.config,
        &state.server_db,
        state.db_pool_manager.flags(),
        &link,
    )
    .await
    {
        tracing::warn!(reason = %e, "SSO mailbox introspection inactive");
        return Json(serde_json::json!({ "active": false })).into_response();
    }
    Json(serde_json::json!({ "active": true, "username": link.login })).into_response()
}
