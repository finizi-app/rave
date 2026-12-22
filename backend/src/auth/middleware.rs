use std::sync::Arc;

use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use super::session::SessionStore;

pub const BROWSER_COOKIE: &str = "rav_browser";
pub const ACTIVE_ACCOUNT_HEADER: &str = "X-Active-Account";

const UNAUTHORIZED_BODY: &str = r#"{"error":{"code":"UNAUTHORIZED","message":"Invalid or expired session","status":401}}"#;

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [("content-type", "application/json")],
        UNAUTHORIZED_BODY,
    )
        .into_response()
}

fn account_expired(account_id: &str) -> Response {
    let body = serde_json::json!({
        "error": {
            "code": "ACCOUNT_SESSION_EXPIRED",
            "message": "Account session has expired",
            "status": 401,
            "account_id": account_id,
        }
    })
    .to_string();
    (
        StatusCode::UNAUTHORIZED,
        [("content-type", "application/json")],
        body,
    )
        .into_response()
}

fn service_unavailable() -> Response {
    let body = serde_json::json!({
        "error": {
            "code": "SERVICE_UNAVAILABLE",
            "message": "Try again later",
            "status": 503,
        }
    })
    .to_string();
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [("content-type", "application/json")],
        body,
    )
        .into_response()
}

fn extract_cookie_value(req: &Request, cookie_name: &str) -> Option<String> {
    cookie_value_from_headers(req.headers(), cookie_name)
}

/// A cookie's value from the request headers.
pub(crate) fn cookie_value_from_headers(headers: &axum::http::HeaderMap, cookie_name: &str) -> Option<String> {
    for value in headers.get_all("cookie") {
        let Ok(header_str) = value.to_str() else {
            continue;
        };
        for segment in header_str.split(';') {
            let trimmed = segment.trim();
            let prefix = format!("{}=", cookie_name);
            if let Some(cookie_value) = trimmed.strip_prefix(&prefix) {
                let cookie_value = cookie_value.trim();
                if !cookie_value.is_empty() {
                    return Some(cookie_value.to_string());
                }
            }
        }
    }
    None
}

/// All `rav_session_<account_id>=<token>` cookies as `(account_id, token)`.
fn extract_all_session_cookies(req: &Request) -> Vec<(String, String)> {
    session_cookies(req.headers())
}

/// All `rav_session_<account_id>=<token>` cookies in these headers.
pub(crate) fn session_cookies(headers: &axum::http::HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for value in headers.get_all("cookie") {
        let Ok(header_str) = value.to_str() else { continue };
        for segment in header_str.split(';') {
            if let Some(rest) = segment.trim().strip_prefix("rav_session_")
                && let Some((account_id, token)) = rest.split_once('=')
                && !account_id.is_empty()
                && !token.trim().is_empty()
            {
                out.push((account_id.to_string(), token.trim().to_string()));
            }
        }
    }
    out
}

/// Restore persisted sessions (SESSION_PERSIST) after a restart from the browser's
/// cookies, before any route looks the session up. No-op when nothing is missing.
pub async fn restore_sessions(req: Request, next: Next) -> Response {
    #[cfg(test)]
    if crate::routes::probe::passes(&req, "restore_sessions") {
        return next.run(req).await;
    }
    if let Some(store) = req.extensions().get::<Arc<SessionStore>>().cloned()
        && store.persists()
        && let Some(browser_id) = extract_cookie_value(&req, BROWSER_COOKIE)
    {
        let db = req.extensions().get::<Arc<crate::db::pool::DbPoolManager>>().cloned();
        let config = req.extensions().get::<Arc<crate::config::AppConfig>>().cloned();
        let server_db = req.extensions().get::<Arc<crate::db::server::ServerDb>>().cloned();
        let mut sso_only_active: Option<bool> = None;
        let mut local_sessions_revoked: Option<i64> = None;
        for (account_id, token) in extract_all_session_cookies(&req) {
            let Some(saved) = store.peek_persisted(&browser_id, &account_id, &token) else { continue };
            let keep = match (&config, &server_db) {
                (Some(c), Some(sdb)) => restorable(c, sdb, &saved).await,
                _ => false,
            };
            // Never bring back a session of a user disabled since (the server
            // database says so, also across a restart), nor an OIDC session
            // whose sealed mailbox marker is missing or cannot be opened, nor
            // a local session while SSO-only sign-in is in effect, nor one
            // from before SSO-only was last enabled.
            let disabled = db.as_ref().is_some_and(|db| db.flags().is_disabled(&saved.email));
            let marker_ok = saved.auth_method != crate::auth::session::AuthMethod::Oidc
                || crate::auth::oidc::parse_mail_secret(&saved.password).is_some();
            let local_blocked = if saved.auth_method == crate::auth::session::AuthMethod::Oidc {
                false
            } else {
                let active = match sso_only_active {
                    Some(v) => v,
                    None => {
                        let v = match (&config, &server_db) {
                            (Some(c), Some(sdb)) => match crate::routes::oidc::policy::active(c, sdb).await {
                                Ok(v) => v,
                                Err(e) => {
                                    tracing::error!(error = %e, "Persisted session not restored: could not read SSO-only policy");
                                    true
                                }
                            },
                            _ => false,
                        };
                        sso_only_active = Some(v);
                        v
                    }
                };
                if active {
                    true
                } else {
                    let cutoff = match local_sessions_revoked {
                        Some(v) => v,
                        None => {
                            let v = match &server_db {
                                Some(sdb) => match crate::db::server::with_server_db(sdb, crate::db::server::local_sessions_revoked_at).await {
                                    Ok(v) => v.unwrap_or(0),
                                    Err(e) => {
                                        tracing::error!(error = %e, "Persisted session not restored: could not read the local-session revocation cutoff");
                                        i64::MAX
                                    }
                                },
                                None => 0,
                            };
                            local_sessions_revoked = Some(v);
                            v
                        }
                    };
                    cutoff > 0 && saved.created_at <= cutoff
                }
            };
            store.restore_unless(&browser_id, &account_id, &token, |_| disabled || !keep || !marker_ok || local_blocked);
        }
    }
    next.run(req).await
}

/// Whether a persisted session may come back: its data directory is the one
/// sign-in would give its login on its mail server now
/// (`users::login_case::resolve`), or, on another mail server, one the
/// server database binds to that login and server (`server-db bind-host`).
/// Not, for example, a directory from before LOGIN_CASE=lower moved it, one
/// that was the configured server's while custom servers could reach it, or
/// one of a mail server that is no longer allowed. A lookup that fails
/// refuses (the browser signs in again).
async fn restorable(
    config: &crate::config::AppConfig,
    server_db: &crate::db::server::ServerDb,
    saved: &crate::auth::session_persist::PersistedSession,
) -> bool {
    use crate::users::login_case::{self, Scope};
    if config.login_require_address && !login_case::is_address(saved.email.trim()) {
        return false;
    }
    let scope = Scope::for_server(config, &saved.imap_host, saved.imap_port, saved.imap_tls);
    let srv = match &scope {
        // With LOGIN_CASE=lower the next sign-in moves a directory of another
        // spelling to the lower-case one: sign in again rather than keep it open.
        Scope::Configured if config.lower_logins() && config.user_hash(&saved.email) != saved.user_hash => return false,
        Scope::Configured => None,
        Scope::Custom(srv) => {
            if !config.allow_custom_mail_servers || (!srv.tls && !config.custom_servers_allow_plain_imap) {
                return false;
            }
            Some(srv.clone())
        }
    };
    match login_case::resolve(config, server_db, saved.email.trim(), scope).await {
        Ok(r) if r.hash == saved.user_hash => return true,
        Ok(_) | Err(login_case::ResolveError::Ambiguous(_)) => {}
        Err(login_case::ResolveError::Failed(e)) => {
            tracing::warn!(error = %e, "Persisted session not restored: its data directory could not be looked up");
            return false;
        }
    }
    let Some(srv) = srv else { return false };
    let (login, hash) = (saved.email.clone(), saved.user_hash.clone());
    crate::db::server::with_server_db(server_db, move |c| {
        crate::db::server::custom_host_dirs_for(c, &login, &srv.host, srv.port, srv.tls)
    })
    .await
    .is_ok_and(|bound| bound.contains(&hash))
}

fn extract_session_cookie(req: &Request, account_id: &str) -> Option<String> {
    let cookie_name = format!("rav_session_{}", account_id);
    extract_cookie_value(req, &cookie_name)
}

/// The live session named by the browser cookie and this account's session
/// cookie, for routes reached by a top-level navigation (no active-account
/// header).
pub(crate) fn session_from_headers(
    store: &SessionStore,
    headers: &axum::http::HeaderMap,
    account_id: &str,
) -> Option<crate::auth::session::AccountSession> {
    if account_id.is_empty() {
        return None;
    }
    let browser_id = cookie_value_from_headers(headers, BROWSER_COOKIE)?;
    let token = cookie_value_from_headers(headers, &format!("rav_session_{account_id}"))?;
    store.get_account_session(&browser_id, account_id, &token)
}

fn extract_active_account_header(req: &Request) -> Option<String> {
    req.headers()
        .get(ACTIVE_ACCOUNT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn extract_active_account_query(req: &Request) -> Option<String> {
    let uri = req.uri();
    let query = uri.query()?;
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("account_id=") {
            let decoded = urlencoding_decode(value);
            if !decoded.is_empty() {
                return Some(decoded);
            }
        }
    }
    None
}

fn urlencoding_decode(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            let hex: String = chars.by_ref().take(2).collect();
            if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                result.push(byte as char);
            } else {
                result.push('%');
                result.push_str(&hex);
            }
        } else if c == '+' {
            result.push(' ');
        } else {
            result.push(c);
        }
    }
    result
}

fn password_change_required() -> Response {
    let body = serde_json::json!({
        "error": {
            "code": crate::error::codes::PASSWORD_CHANGE_REQUIRED,
            "message": "Choose a new password first",
            "status": 403,
        }
    });
    (StatusCode::FORBIDDEN, [("content-type", "application/json")], body.to_string()).into_response()
}

/// A signed-in session for every route, refused while the user must choose a
/// new password (see [`auth_guard_allow_password_change`]).
pub async fn auth_guard(req: Request, next: Next) -> Response {
    #[cfg(test)]
    if crate::routes::probe::passes(&req, "auth") {
        return next.run(req).await;
    }
    guard(req, next, false).await
}

/// As [`auth_guard`], also for a user who must change their password: only
/// for what the forced "choose a new password" screen needs (the session,
/// changing the password, signing out).
pub async fn auth_guard_allow_password_change(req: Request, next: Next) -> Response {
    #[cfg(test)]
    if crate::routes::probe::passes(&req, "auth_allow_password_change") {
        return next.run(req).await;
    }
    guard(req, next, true).await
}

async fn guard(mut req: Request, next: Next, allow_password_change: bool) -> Response {
    let store = match req.extensions().get::<Arc<SessionStore>>() {
        Some(s) => Arc::clone(s),
        None => return unauthorized(),
    };

    let browser_id = match extract_cookie_value(&req, BROWSER_COOKIE) {
        Some(b) => b,
        None => return unauthorized(),
    };

    let account_id = match extract_active_account_header(&req).or_else(|| extract_active_account_query(&req)) {
        Some(a) => a,
        None => return unauthorized(),
    };

    let token = match extract_session_cookie(&req, &account_id) {
        Some(t) => t,
        None => return account_expired(&account_id),
    };

    let session = match store.get_account_session(&browser_id, &account_id, &token) {
        Some(s) => s,
        None => return account_expired(&account_id),
    };

    // An OIDC session must hold Rave's sealed session marker and its link and
    // provider must still exist and be enabled. Drop one that does not (for
    // example a persisted session without the marker), and re-check the link
    // and provider on every request so disabling a provider or a compromised
    // IdP ends sessions at once.
    if session.auth_method == crate::auth::session::AuthMethod::Oidc {
        let Some(identity) = crate::auth::oidc::parse_mail_secret(&session.password) else {
            store.remove_account(&account_id);
            return account_expired(&account_id);
        };
        let Some(server_db) = req.extensions().get::<Arc<crate::db::server::ServerDb>>().cloned() else {
            tracing::error!("Could not validate OIDC session: server database is unavailable");
            return service_unavailable();
        };
        match oidc_session_still_valid(&server_db, &session, &identity).await {
            Ok(true) => {}
            Ok(false) => {
                store.remove_account(&account_id);
                return account_expired(&account_id);
            }
            Err(e) => {
                tracing::error!(error = %e, "Could not validate OIDC session link/provider");
                return service_unavailable();
            }
        }
    }

    // Shut down (see `crate::users::shutdown`): a session restored from disk
    // or created just before is signed out too.
    // Disabled (the flag also covers another spelling of the login, whose
    // data directory has another hash).
    if let Some(db) = req.extensions().get::<Arc<crate::db::pool::DbPoolManager>>() {
        if db.gate().is_closed(&session.user_hash) || db.flags().is_disabled(&session.email) {
            store.remove_account(&account_id);
            return account_expired(&account_id);
        }
        if !allow_password_change
            && session.auth_method != crate::auth::session::AuthMethod::Oidc
            && db.flags().must_change(&session.email)
        {
            return password_change_required();
        }
    }

    req.extensions_mut().insert(session);

    next.run(req).await
}

/// An OIDC browser session stays valid only while its link still points to
/// the same mailbox account and the provider still exists and is enabled.
/// A database error is returned separately so the caller can answer 503
/// without signing the user out.
pub(crate) async fn oidc_session_still_valid(
    server_db: &crate::db::server::ServerDb,
    session: &super::session::AccountSession,
    identity: &crate::auth::oidc::MailboxIdentity,
) -> Result<bool, String> {
    let session_user_hash = session.user_hash.clone();
    let session_email = session.email.clone();
    crate::db::server::with_server_db(server_db, {
        let issuer = identity.issuer.clone();
        let subject = identity.subject.clone();
        let provider_id = identity.provider.clone();
        let identity_issuer = identity.issuer.clone();
        let identity_subject = identity.subject.clone();
        move |c| {
            let link = crate::db::server::find_oidc_link_by_subject(c, &provider_id, &issuer, &subject)?;
            let Some(link) = link else { return Ok(false) };
            if link.provider_id != provider_id
                || link.issuer != identity_issuer
                || link.subject != identity_subject
                || link.user_hash != session_user_hash
                || !link.login.eq_ignore_ascii_case(session_email.trim())
            {
                return Ok(false);
            }
            let provider = crate::db::server::get_oidc_provider(c, &provider_id)?;
            Ok(provider.is_some_and(|p| p.enabled))
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::middleware;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::{Extension, Router};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;
    use crate::auth::session::{AccountSession, ServerEndpoint, SessionStore};

    fn guarded_router(store: Arc<SessionStore>) -> Router {
        let handler = |Extension(session): Extension<AccountSession>| async move {
            serde_json::json!({ "email": session.email }).to_string().into_response()
        };

        Router::new()
            .route("/protected", get(handler))
            .layer(middleware::from_fn(auth_guard))
            .layer(Extension(store))
    }

    async fn send(
        router: Router,
        req: Request<Body>,
    ) -> (StatusCode, serde_json::Value) {
        let resp = router.oneshot(req).await.expect("request should succeed");
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value =
            serde_json::from_slice(&bytes).expect("body should be valid JSON");
        (status, json)
    }

    struct TestSession {
        browser_id: String,
        account_id: String,
        token: String,
    }

    fn create_test_session(store: &SessionStore, email: &str, password: &str, user_hash: &str) -> TestSession {
        let browser_id = store.create_browser();
        let (token, account_id) = store.add_account_to_browser(&browser_id, email.to_string(), password.to_string(), user_hash.to_string(), ServerEndpoint { host: "imap.example.com".to_string(), port: 993, tls: true }, ServerEndpoint { host: "smtp.example.com".to_string(), port: 587, tls: true });
        TestSession { browser_id, account_id, token }
    }

    fn build_auth_headers(session: &TestSession) -> String {
        format!(
            "rav_browser={}; rav_session_{}={}",
            session.browser_id, session.account_id, session.token
        )
    }

    #[tokio::test]
    async fn no_cookies_returns_401() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let router = guarded_router(store);

        let req = Request::builder()
            .uri("/protected")
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "UNAUTHORIZED");
    }

    #[tokio::test]
    async fn missing_browser_cookie_returns_401() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "alice@example.com", crate::test_support::FAKE_PASSWORD, "abc123");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session.account_id)
            .header("cookie", format!("rav_session_{}={}", session.account_id, session.token))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "UNAUTHORIZED");
    }

    #[tokio::test]
    async fn missing_active_account_header_returns_401() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "alice@example.com", crate::test_support::FAKE_PASSWORD, "abc123");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header("cookie", format!("rav_browser={}", session.browser_id))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "UNAUTHORIZED");
    }

    #[tokio::test]
    async fn missing_session_cookie_returns_account_expired() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "alice@example.com", crate::test_support::FAKE_PASSWORD, "abc123");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session.account_id)
            .header("cookie", format!("rav_browser={}", session.browser_id))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "ACCOUNT_SESSION_EXPIRED");
        assert_eq!(json["error"]["account_id"], session.account_id);
    }

    #[tokio::test]
    async fn invalid_token_returns_account_expired() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "alice@example.com", crate::test_support::FAKE_PASSWORD, "abc123");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session.account_id)
            .header("cookie", format!(
                "rav_browser={}; rav_session_{}=invalid-token",
                session.browser_id, session.account_id
            ))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "ACCOUNT_SESSION_EXPIRED");
    }

    #[tokio::test]
    async fn valid_session_returns_200_with_email() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "alice@example.com", crate::test_support::FAKE_PASSWORD, "abc123");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session.account_id)
            .header("cookie", build_auth_headers(&session))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["email"], "alice@example.com");
    }

    #[tokio::test]
    async fn wrong_browser_returns_account_expired() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "alice@example.com", crate::test_support::FAKE_PASSWORD, "abc123");
        let wrong_browser_id = store.create_browser();
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session.account_id)
            .header("cookie", format!(
                "rav_browser={}; rav_session_{}={}",
                wrong_browser_id, session.account_id, session.token
            ))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "ACCOUNT_SESSION_EXPIRED");
    }

    #[tokio::test]
    async fn expired_session_returns_account_expired() {
        let store = Arc::new(SessionStore::new(Duration::from_millis(50)));
        let session = create_test_session(store.as_ref(), "bob@example.com", crate::test_support::FAKE_PASSWORD, "hash");

        thread::sleep(Duration::from_millis(100));

        let router = guarded_router(store);

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session.account_id)
            .header("cookie", build_auth_headers(&session))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "ACCOUNT_SESSION_EXPIRED");
    }

    #[tokio::test]
    async fn cookies_among_multiple_cookies() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "multi@example.com", crate::test_support::FAKE_PASSWORD, "hash");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session.account_id)
            .header(
                "cookie",
                format!(
                    "theme=dark; rav_browser={}; lang=en; rav_session_{}={}",
                    session.browser_id, session.account_id, session.token
                ),
            )
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["email"], "multi@example.com");
    }

    #[tokio::test]
    async fn wrong_cookie_name_returns_401() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "wrong@example.com", crate::test_support::FAKE_PASSWORD, "hash");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session.account_id)
            .header("cookie", format!(
                "other_browser={}; rav_session_{}={}",
                session.browser_id, session.account_id, session.token
            ))
            .body(Body::empty())
            .unwrap();

        let (status, _) = send(router, req).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn wrong_account_in_header_returns_account_expired() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session1 = create_test_session(&store, "user1@example.com", crate::test_support::FAKE_PASSWORD, "hash1");
        let session2 = create_test_session(&store, "user2@example.com", crate::test_support::FAKE_PASSWORD, "hash2");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, &session2.account_id)
            .header("cookie", build_auth_headers(&session1))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(json["error"]["code"], "ACCOUNT_SESSION_EXPIRED");
    }

    #[tokio::test]
    async fn extract_cookie_value_finds_correct_cookie() {
        let req = Request::builder()
            .uri("/protected")
            .header("cookie", "a=1; b=2; c=3")
            .body(Body::empty())
            .unwrap();

        assert_eq!(extract_cookie_value(&req, "a"), Some("1".to_string()));
        assert_eq!(extract_cookie_value(&req, "b"), Some("2".to_string()));
        assert_eq!(extract_cookie_value(&req, "c"), Some("3".to_string()));
        assert_eq!(extract_cookie_value(&req, "d"), None);
    }

    #[tokio::test]
    async fn extract_active_account_header_works() {
        let req = Request::builder()
            .uri("/protected")
            .header(ACTIVE_ACCOUNT_HEADER, "account-123")
            .body(Body::empty())
            .unwrap();

        assert_eq!(extract_active_account_header(&req), Some("account-123".to_string()));
    }

    #[tokio::test]
    async fn extract_active_account_header_missing() {
        let req = Request::builder()
            .uri("/protected")
            .body(Body::empty())
            .unwrap();

        assert_eq!(extract_active_account_header(&req), None);
    }

    #[tokio::test]
    async fn extract_active_account_query_works() {
        let req = Request::builder()
            .uri("/protected?account_id=account-123")
            .body(Body::empty())
            .unwrap();

        assert_eq!(extract_active_account_query(&req), Some("account-123".to_string()));
    }

    #[tokio::test]
    async fn extract_active_account_query_with_encoding() {
        let req = Request::builder()
            .uri("/protected?account_id=abc%40example.com")
            .body(Body::empty())
            .unwrap();

        assert_eq!(extract_active_account_query(&req), Some("abc@example.com".to_string()));
    }

    #[tokio::test]
    async fn extract_active_account_query_missing() {
        let req = Request::builder()
            .uri("/protected?other=value")
            .body(Body::empty())
            .unwrap();

        assert_eq!(extract_active_account_query(&req), None);
    }

    #[tokio::test]
    async fn account_id_from_query_param_works() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session = create_test_session(&store, "alice@example.com", crate::test_support::FAKE_PASSWORD, "abc123");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri(format!("/protected?account_id={}", session.account_id))
            .header("cookie", build_auth_headers(&session))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["email"], "alice@example.com");
    }

    #[tokio::test]
    async fn header_takes_precedence_over_query_param() {
        let store = Arc::new(SessionStore::new(Duration::from_secs(3600)));
        let session1 = create_test_session(&store, "user1@example.com", crate::test_support::FAKE_PASSWORD, "hash1");
        let session2 = create_test_session(&store, "user2@example.com", crate::test_support::FAKE_PASSWORD, "hash2");
        let router = guarded_router(Arc::clone(&store));

        let req = Request::builder()
            .uri(format!("/protected?account_id={}", session2.account_id))
            .header(ACTIVE_ACCOUNT_HEADER, &session1.account_id)
            .header("cookie", format!(
                "rav_browser={}; rav_session_{}={}",
                session1.browser_id, session1.account_id, session1.token
            ))
            .body(Body::empty())
            .unwrap();

        let (status, json) = send(router, req).await;

        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["email"], "user1@example.com");
    }
}
