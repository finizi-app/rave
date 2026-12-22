//! One-click sign-in from b4b (`GET /sso?ticket=`).
//!
//! b4b (which owns the user session) mints a single-use Iris ticket
//! server-side and redirects the browser here. This route redeems the ticket
//! with Iris over the internal network, then establishes a normal Rave
//! session via `auth::create_login_session` — skipping only the live IMAP
//! password check and the MFA gate, because the ticket already authenticated
//! the request once.
//!
//! Security properties:
//! - The workspace password travels server-to-server only, never to the browser.
//! - Minted sessions are `AuthMethod::Password` (never elevated); logins named
//!   in `RAVE_ADMINS` are refused outright.
//! - A sign-in another site navigated to (b4b's own redirect) is never redeemed
//!   on its own: the browser gets a confirmation page and must POST back from
//!   this origin (login-CSRF defense). `rav_browser` is `SameSite=Strict`, so a
//!   cross-site navigation carries no session and cannot prove the user chose
//!   this mailbox.
//! - Answers are `Cache-Control: no-store` HTML; the ticket never appears in
//!   subresource URLs.

use std::time::Duration;

use axum::{
    Form,
    extract::Query,
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};

use crate::auth::session::{AccountSession, AuthMethod, SessionStore};
use crate::users::login_case::{self, Scope};

pub fn router() -> axum::Router {
    axum::Router::new().route("/sso", get(sso_get).post(sso_post))
}

#[derive(Debug, Deserialize)]
struct SsoQuery {
    ticket: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SsoConfirm {
    ticket: String,
    confirm: Option<String>,
}

#[derive(Debug, Serialize)]
struct RedeemRequest<'a> {
    ticket: &'a str,
    audience: &'a str,
}

#[derive(Debug, Deserialize)]
struct RedeemResponse {
    #[allow(dead_code)]
    workspace_id: String,
    #[allow(dead_code)]
    entity_id: String,
    login: String,
    password: String,
    /// The b4b-api session this ticket was minted for: the Rave session is
    /// bound to it, so signing out (or revoking) that b4b session ends this
    /// webmail session too. Absent only while Iris has not been upgraded
    /// yet: the session then stays unbound, as before.
    #[serde(default)]
    session_id: Option<String>,
}

struct SsoConfig {
    ticket_url: String,
    internal_token: String,
    b4b_url: String,
}

fn sso_config() -> Result<SsoConfig, Box<Response>> {
    fn get(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|v| !v.trim().is_empty())
    }
    match (
        get("IRIS_TICKET_URL"),
        get("IRIS_INTERNAL_TOKEN"),
        get("B4B_URL"),
    ) {
        (Some(ticket_url), Some(internal_token), Some(b4b_url)) => Ok(SsoConfig {
            ticket_url,
            internal_token,
            b4b_url,
        }),
        _ => {
            tracing::error!("SSO is not configured (IRIS_TICKET_URL/IRIS_INTERNAL_TOKEN/B4B_URL)");
            Err(Box::new(error_page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Single sign-on is not configured on this server.",
                None,
            )))
        }
    }
}

/// `Sec-Fetch-Site` of the request, when the browser sends it.
fn fetch_site(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
}

/// A navigation this browser started itself (the address bar, a bookmark or a
/// page of this origin) — never one another site sent it to.
fn started_here(headers: &HeaderMap) -> bool {
    matches!(fetch_site(headers), Some("same-origin") | Some("none"))
}

/// A form post from a page of this origin. A browser that sends no
/// `Sec-Fetch-Site` has to present an `Origin` of this host instead.
fn posted_here(headers: &HeaderMap) -> bool {
    match fetch_site(headers) {
        Some("same-origin") => true,
        Some(_) => false,
        None => {
            let Some(origin) = headers.get("origin").and_then(|value| value.to_str().ok()) else {
                return false;
            };
            let Some(host) = headers.get("host").and_then(|value| value.to_str().ok()) else {
                return false;
            };
            origin
                .split_once("//")
                .map(|(_, authority)| authority.eq_ignore_ascii_case(host.trim()))
                .unwrap_or(false)
        }
    }
}

async fn sso_get(
    services: crate::routes::AppServices,
    super::sessions::Client { info: client, .. }: super::sessions::Client,
    super::SecureCookies(secure): super::SecureCookies,
    headers: HeaderMap,
    Query(query): Query<SsoQuery>,
) -> Response {
    let Some(ticket) = query.ticket.filter(|t| !t.trim().is_empty()) else {
        return error_page(StatusCode::BAD_REQUEST, "Missing sign-in ticket.", None);
    };
    // Anyone holding a valid ticket can navigate another browser here, and b4b's
    // own redirect is exactly such a navigation. Redeeming on it would sign this
    // browser into a mailbox its user never chose, so the user confirms first;
    // only a navigation started here redeems at once.
    if !started_here(&headers) {
        return confirm_page(&ticket);
    }
    // A browser that already holds Rave sessions must confirm before it is
    // switched to another mailbox. The ticket is not redeemed yet, so showing
    // this page is side-effect free.
    if let Some(browser_id) = crate::routes::auth::extract_browser_id(&headers)
        && !services.store.get_browser_accounts(&browser_id).is_empty()
    {
        return confirm_page(&ticket);
    }
    redeem_and_establish(services, &client, secure, &headers, &ticket).await
}

async fn sso_post(
    services: crate::routes::AppServices,
    super::sessions::Client { info: client, .. }: super::sessions::Client,
    super::SecureCookies(secure): super::SecureCookies,
    headers: HeaderMap,
    Form(form): Form<SsoConfirm>,
) -> Response {
    if form.confirm.as_deref() != Some("1") || form.ticket.trim().is_empty() {
        return error_page(StatusCode::BAD_REQUEST, "Sign-in was not confirmed.", None);
    }
    // The confirmation has to come from a page of this origin: a form posted by
    // another site would redeem a ticket this browser's user never confirmed.
    if !posted_here(&headers) {
        tracing::warn!("SSO confirm refused: the post did not come from this site");
        return error_page(
            StatusCode::FORBIDDEN,
            "This sign-in was not started on this site. Please open mail from b4b again.",
            None,
        );
    }
    redeem_and_establish(services, &client, secure, &headers, &form.ticket).await
}

async fn redeem_and_establish(
    services: crate::routes::AppServices,
    client: &super::sessions::ClientInfo,
    secure: bool,
    headers: &HeaderMap,
    ticket: &str,
) -> Response {
    let config = match sso_config() {
        Ok(config) => config,
        Err(response) => return *response,
    };
    let client_http = services.http_client.clone();
    let redeemed: RedeemResponse = match client_http
        .post(&config.ticket_url)
        .header("x-internal-token", &config.internal_token)
        .timeout(Duration::from_secs(5))
        .json(&RedeemRequest {
            ticket,
            audience: "rave",
        })
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => match response.json().await {
            Ok(redeemed) => redeemed,
            Err(error) => {
                tracing::warn!(error = %error, "SSO ticket redeem: bad response body");
                return error_page(
                    StatusCode::BAD_GATEWAY,
                    "The sign-in service answered unexpectedly. Please try again from b4b.",
                    Some(&config.b4b_url),
                );
            }
        },
        Ok(response) => {
            tracing::warn!(status = %response.status(), "SSO ticket redeem refused");
            return error_page(
                StatusCode::UNAUTHORIZED,
                "This sign-in link is invalid or has expired. Please open mail from b4b again.",
                Some(&config.b4b_url),
            );
        }
        Err(error) => {
            tracing::warn!(error = %error, "SSO ticket redeem failed");
            return error_page(
                StatusCode::BAD_GATEWAY,
                "The sign-in service could not be reached. Please try again from b4b.",
                Some(&config.b4b_url),
            );
        }
    };

    // Never mint an admin session from SSO: administrators sign in normally.
    if services.config.is_admin(&redeemed.login) {
        tracing::warn!(login = %redeemed.login, "SSO refused for administrator login");
        return error_page(
            StatusCode::FORBIDDEN,
            "This account must sign in directly.",
            Some(&config.b4b_url),
        );
    }

    let request = crate::routes::auth::LoginRequest {
        email: redeemed.login.clone(),
        password: String::new(),
        remember: true,
        imap_host: None,
        imap_port: None,
        imap_tls: None,
        smtp_host: None,
        smtp_port: None,
        smtp_tls: None,
        browser_id: None,
        totp_code: None,
        passkey_assertion: None,
    };
    let server = match crate::routes::auth::EffectiveServerConfig::build(&request, &services.config)
    {
        Ok(server) => server,
        Err((status, message)) => {
            tracing::error!(status = %status, "SSO: no usable mail server configured");
            return error_page(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("Mail is not available: {message}"),
                Some(&config.b4b_url),
            );
        }
    };
    let scope = Scope::for_server(
        &services.config,
        &server.imap_host,
        server.imap_port,
        server.imap_tls,
    );
    let resolved = match login_case::resolve(
        &services.config,
        &services.server_db,
        &redeemed.login,
        scope,
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(_) => {
            tracing::warn!(login = %redeemed.login, "SSO: login could not be resolved");
            return error_page(
                StatusCode::SERVICE_UNAVAILABLE,
                "This mailbox is not available right now. Please try again from b4b.",
                Some(&config.b4b_url),
            );
        }
    };

    let browser_id = crate::routes::auth::extract_browser_id(headers)
        .filter(|id| SessionStore::valid_browser_id(id));
    // Settle the data directory first so the duplicate check below (and the
    // establish path) sees the canonical user hash. Idempotent by design.
    let ctx = crate::users::shutdown::UserServices::from_app(&services);
    let user_hash =
        match login_case::settle(&ctx, &services.config, &redeemed.login, &resolved).await {
            Ok(hash) => hash,
            Err(error) => {
                tracing::error!(error = %error, "SSO: data directory could not be settled");
                return error_page(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "This mailbox is not available right now. Please try again from b4b.",
                    Some(&config.b4b_url),
                );
            }
        };
    // The browser already holds this mailbox: re-issue cookies for the live
    // session instead of creating a duplicate account.
    if let Some(browser) = browser_id.clone() {
        let existing = services
            .store
            .get_browser_accounts(&browser)
            .into_iter()
            .find(|account: &AccountSession| {
                // The live session has to be for this mailbox on this mail
                // server: with custom servers the same address can exist on a
                // different host, and its session is not the ticket's mailbox.
                (account.email == redeemed.login || account.user_hash == user_hash)
                    && account.imap_host == server.imap_host
                    && account.imap_port == server.imap_port
                    && account.imap_tls == server.imap_tls
            });
        if let Some(account) = existing
            && let Some(token) = services.store.token_for_account(&account.account_id)
        {
            // Bind the live session to the newest b4b session: the older one
            // loses this webmail session (its browser enters again through a
            // fresh ticket, without a password).
            if let Some(sid) = redeemed.session_id.clone() {
                services.store.set_sid(&account.account_id, Some(sid.clone()));
                let (row_id, user_hash) = (SessionStore::public_id(&token), account.user_hash.clone());
                let recorded = crate::db::pool::with_user_db(&services.db_pool_manager, &user_hash, move |c| {
                    crate::db::sessions::set_sid(c, &row_id, Some(&sid))
                })
                .await;
                if let Err(error) = recorded {
                    tracing::warn!(error = %error, "SSO: could not rebind the recorded session");
                }
                tracing::info!(login = %redeemed.login, "SSO: live session bound to a new b4b session");
            }
            tracing::info!(login = %redeemed.login, "SSO: reusing live session");
            return redirect_home(&browser, &account.account_id, &token, secure, true);
        }
    }

    // The session is bound to the b4b-api session the ticket was minted for:
    // signing out (or revoking) that one ends this webmail session too.
    let mut response = crate::routes::auth::create_login_session_bound(
        crate::routes::auth::LoginRequest {
            password: redeemed.password,
            browser_id,
            ..request
        },
        server,
        &services,
        client,
        &resolved,
        crate::routes::auth::SignIn {
            method: AuthMethod::Password,
            oauth_session_secret: None,
            sid: redeemed.session_id.clone(),
        },
        secure,
    )
    .await;
    // A bare 302 leaves a cross-site initiator behind, under which Strict
    // cookies are withheld: answer same-site HTML that navigates instead.
    if response.status().is_success() {
        response = redirect_interstitial(response);
    }
    response
}

/// Rebuild a 2xx login response as a same-site interstitial that navigates
/// to `/`, keeping the `Set-Cookie` headers the login path already set.
fn redirect_interstitial(response: Response) -> Response {
    let cookies: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok().map(|cookie| cookie.to_string()))
        .collect();
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/html; charset=utf-8")
        .header("cache-control", "no-store");
    for cookie in cookies {
        builder = builder.header("set-cookie", cookie);
    }
    builder
        .body(
            "<!doctype html><html><head><meta http-equiv=\"refresh\" content=\"0;url=/\">\
             <meta name=\"referrer\" content=\"no-referrer\"></head>\
             <body><script>location.replace('/')</script>\
             <p>Signed in. <a href=\"/\">Continue to mail</a>.</p></body></html>"
                .into(),
        )
        .unwrap_or(response)
}

fn redirect_home(
    browser_id: &str,
    account_id: &str,
    token: &str,
    secure: bool,
    remember: bool,
) -> Response {
    let max_age = if remember { 30 * 24 * 3600 } else { 12 * 3600 };
    let browser_cookie = crate::routes::auth::browser_cookie(browser_id, max_age, secure);
    let session_cookie =
        crate::routes::auth::account_session_cookie(account_id, token, max_age, secure);
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/html; charset=utf-8")
        .header("cache-control", "no-store")
        .header("set-cookie", browser_cookie)
        .header("set-cookie", session_cookie)
        .body(
            "<!doctype html><html><head><meta http-equiv=\"refresh\" content=\"0;url=/\">\
             <meta name=\"referrer\" content=\"no-referrer\"></head>\
             <body><script>location.replace('/')</script>\
             <p>Signed in. <a href=\"/\">Continue to mail</a>.</p></body></html>"
                .into(),
        )
        .expect("static SSO response builds")
}

fn confirm_page(ticket: &str) -> Response {
    let escaped = ticket
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    (
        StatusCode::OK,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
        ],
        Html(format!(
            "<!doctype html><html><head><meta name=\"referrer\" content=\"no-referrer\">\
             <title>Confirm sign-in</title></head><body>\
             <h1>Confirm sign-in</h1>\
             <p>Continuing signs this browser into the mailbox from b4b and \
             replaces any mailbox it is signed in to now.</p>\
             <form method=\"post\" action=\"/sso\">\
             <input type=\"hidden\" name=\"ticket\" value=\"{escaped}\">\
             <input type=\"hidden\" name=\"confirm\" value=\"1\">\
             <button type=\"submit\">Continue</button></form></body></html>"
        )),
    )
        .into_response()
}

fn error_page(status: StatusCode, message: &str, b4b_url: Option<&str>) -> Response {
    let link = b4b_url.map(|url| {
        let escaped = url
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;");
        format!("<p><a href=\"{escaped}\">Back to b4b</a></p>")
    });
    (
        status,
        [
            ("content-type", "text/html; charset=utf-8"),
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
        ],
        Html(format!(
            "<!doctype html><html><head><meta name=\"referrer\" content=\"no-referrer\">\
             <title>Sign-in failed</title></head><body>\
             <h1>Could not sign you in</h1><p>{message}</p>{}</body></html>",
            link.unwrap_or_default()
        )),
    )
        .into_response()
}
