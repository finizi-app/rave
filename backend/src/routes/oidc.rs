//! Generic OIDC SSO routes: provider setup, account linking, sign-in and the
//! internal mailbox-token introspection listener for the bundled Dovecot.
//!
//! Public:
//! - `GET  /api/auth/providers`                 enabled providers for the sign-in page
//! - `GET  /api/auth/oidc/{provider}/start`     start sign-in
//! - `GET  /api/auth/oidc/{provider}/callback`  provider returns from linking or sign-in
//!
//! Signed-in:
//! - `GET  /api/auth/sso/status`                which enabled providers are linked
//! - `POST /api/auth/oidc/{provider}/link`      start linking (re-auth + CSRF)
//! - `POST /api/auth/oidc/{provider}/unlink`    remove the link (re-auth + CSRF)
//! - `POST /api/auth/oidc/{provider}/reauth`    fresh provider confirmation
//!
//! Internal (separate listener, shared secret):
//! - `POST /internal/sso/introspect`            Dovecot XOAUTH2 introspection
//!
//! Administration:
//! - `GET/POST /api/admin/sso/providers`
//! - `PUT/DELETE /api/admin/sso/providers/{id}`
//! - `GET /api/admin/users/{login}/sso-links`, `DELETE .../sso-links/{provider}`

use std::sync::Arc;

use axum::extract::{Path, Query};
use axum::Json;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::auth::oidc::{self, STATE_TTL_SECS};
use crate::config::AppConfig;
use crate::db;
use crate::db::pool::DbPoolManager;
use crate::routes::AppServices;

const COOKIE_SECURE: &str = "__Host-rav_oidc_signin";
const COOKIE_PLAIN: &str = "rav_oidc_signin";
const INTROSPECT_PERIOD_SECS: i64 = 60;
const INTROSPECT_BURST: u32 = 300;

fn cookie_name(secure: bool) -> &'static str {
    // __Host- needs Secure, Path=/ and no Domain. Plain-http development gets
    // the unprefixed name (browsers drop a __Host- cookie without Secure).
    if secure { COOKIE_SECURE } else { COOKIE_PLAIN }
}

fn cookie_value(nonce: &str, verifier: &str) -> String {
    format!("{nonce}.{verifier}")
}

fn nonce_cookie(headers: &HeaderMap, secure: bool) -> Option<String> {
    let prefix = format!("{}=", cookie_name(secure));
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| {
            let kv = kv.trim();
            kv.strip_prefix(&prefix).map(str::to_string)
        })
}

fn set_cookie(nonce: &str, verifier: &str, secure: bool, max_age: i64) -> String {
    let secure_attr = if secure { " Secure;" } else { "" };
    format!(
        "{}={}; HttpOnly;{secure_attr} SameSite=Lax; Path=/; Max-Age={max_age}",
        cookie_name(secure),
        cookie_value(nonce, verifier)
    )
}

fn clear_cookie(secure: bool) -> String {
    let secure_attr = if secure { " Secure;" } else { "" };
    format!(
        "{}=; HttpOnly;{secure_attr} SameSite=Lax; Path=/; Max-Age=0",
        cookie_name(secure)
    )
}

fn redirect(location: &str, cookies: Vec<String>) -> Response {
    let mut res = (StatusCode::SEE_OTHER, [(header::LOCATION, location.to_string())]).into_response();
    for c in cookies {
        if let Ok(v) = axum::http::HeaderValue::from_str(&c) {
            res.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    res
}

fn frontend_base(config: &AppConfig) -> String {
    config.base_path.clone().unwrap_or_default()
}

pub(crate) fn public_url(config: &AppConfig) -> Option<String> {
    let origin = config.webauthn_rp_origin.as_deref()?.trim().trim_end_matches('/');
    if origin.is_empty() {
        return None;
    }
    let base = config.base_path.as_deref().unwrap_or("").trim_end_matches('/');
    Some(format!("{origin}{base}"))
}

fn suggested_redirect_uri(config: &AppConfig, provider_id: &str) -> Option<String> {
    Some(format!("{}/api/auth/oidc/{}/callback", public_url(config)?, provider_id))
}

fn error_json(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({ "error": { "message": message, "status": status.as_u16() } }))).into_response()
}

fn admin_error(status: StatusCode, message: &str) -> Response {
    error_json(status, message)
}

/// Percent-encode a value for a query parameter or safe redirect Location.
fn query_value(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// Only same-site frontend paths may be used as the return target after a
/// provider confirmation step.
fn safe_return_to(raw: &str, base: &str) -> Option<String> {
    if raw.is_empty()
        || raw.len() > 2048
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control())
        || raw.starts_with("//")
    {
        return None;
    }
    let root = format!("{base}/");
    raw.starts_with(&root).then(|| raw.to_string())
}

// ---- Internal: Dovecot mailbox-token introspection -------------------------

// ---- Administration: configured providers ---------------------------------

mod admin;
mod callback;
mod introspect;
mod invitations;
pub(crate) mod policy;

pub(crate) use admin::{admin_create, admin_delete, admin_list, admin_update, remove_user_links, user_links};
pub(crate) use callback::{
    callback, link, providers, reauth_start, start, status, unlink,
};
pub(crate) use introspect::{InternalSso, internal_router};
pub(crate) use invitations::{
    admin_create_invitation, admin_list_invitations, admin_resend_invitation, admin_revoke_invitation,
    invitation_start, invite_providers, public_invitation,
};
pub(crate) use policy::{get_policy, put_policy};


/// Generic OIDC SSO sign-in and linking (`routes::registry`; the callback
/// serves both). Start and callback do provider discovery and token
/// exchange over HTTP, so they are limited per source address; the burst is
/// wider than password login (a login page and a few failed provider
/// redirects are normal). Loading the login page lists providers; it must
/// not consume that burst (NATed users would otherwise see 429s).
pub(crate) fn public_routes(limits: &crate::routes::RateLimits) -> crate::routes::Routes {
    use std::time::Duration;

    use axum::middleware;
    use axum::routing::get;
    use tower_governor::GovernorLayer;

    use crate::routes::Routes;

    Routes::new()
        .merge(Routes::new().route("/auth/providers", get(providers)))
        .merge(
            Routes::new()
                .route("/auth/oidc/{provider}/start", get(start))
                .route("/auth/oidc/{provider}/callback", get(callback))
                .layer(GovernorLayer::new(limits.config(Duration::from_secs(12), 20))),
        )
        .merge(
            Routes::new()
                .route("/auth/invitations/{token}", get(public_invitation))
                .layer(middleware::from_fn(crate::routes::files_share::public_layer))
                .layer(GovernorLayer::new(limits.config(Duration::from_secs(12), 20))),
        )
        .merge(
            Routes::new()
                .route("/auth/invitations/{token}/start", get(invitation_start))
                .layer(middleware::from_fn(crate::routes::files_share::public_layer))
                .layer(GovernorLayer::new(limits.config(Duration::from_secs(12), 20))),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signin_cookie_uses_host_prefix_and_root_path() {
        let cookie = set_cookie("nonce", "verifier", true, 600);
        assert!(cookie.starts_with("__Host-rav_oidc_signin=nonce.verifier;"), "{cookie}");
        assert!(cookie.contains(" Secure;"), "{cookie}");
        assert!(cookie.contains("Path=/;"), "{cookie}");
        assert!(cookie.contains(" Max-Age=600"), "{cookie}");
        let cookie = set_cookie("nonce", "verifier", false, 600);
        assert!(cookie.starts_with("rav_oidc_signin=nonce.verifier;"), "{cookie}");
        assert!(cookie.contains("Path=/;"), "{cookie}");
        let cleared = clear_cookie(true);
        assert!(cleared.starts_with("__Host-rav_oidc_signin=;"), "{cleared}");
        assert!(cleared.contains("Path=/;"), "{cleared}");
        assert!(cleared.contains("Max-Age=0"), "{cleared}");
    }

    #[test]
    fn safe_return_to_only_allows_same_site_frontend_paths() {
        assert_eq!(safe_return_to("/mail#/settings/security", ""), Some("/mail#/settings/security".into()));
        assert_eq!(safe_return_to("/webmail/mail", "/webmail"), Some("/webmail/mail".into()));
        for bad in [
            "",
            "https://evil.example/",
            "http://evil.example/mail",
            "//evil.example/mail",
            "/\\evil.example",
            "/mail\r\nSet-Cookie: x=1",
            "javascript:alert(1)",
            "/webmail-evil/mail",
            "/other/mail",
            "mail",
        ] {
            assert_eq!(safe_return_to(bad, "/webmail"), None, "{bad:?}");
        }
    }
}
