use axum::{Extension, Json};
use super::*;
use crate::auth::session::{AuthMethod, SessionState};
use serde::{Deserialize, Serialize};

pub async fn providers(services: AppServices) -> Json<serde_json::Value> {
    let list: Vec<serde_json::Value> = if oidc::mailbox_available(&services.config) && !services.config.demo.mode {
        oidc::providers_from_db(&services.server_db, true)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|p| serde_json::json!({ "id": p.id, "display_name": p.display_name }))
            .collect()
    } else {
        Vec::new()
    };
    let sso_only = super::policy::active(&services.config, &services.server_db).await.unwrap_or(false);
    Json(serde_json::json!({
        "providers": list,
        "ssoOnly": sso_only,
    }))
}

/// Start a sign-in with an enabled provider. The browser's id is read here,
/// on a same-site navigation, and carried in the sealed state: the
/// SameSite=Strict browser cookie is not sent on the provider's cross-site
/// redirect back, and without it the callback would start a new browser and
/// sign the other accounts of this one out.
pub async fn start(
    Path(provider_id): Path<String>,
    services: AppServices,
    crate::routes::SecureCookies(secure): crate::routes::SecureCookies,
    headers: HeaderMap,
) -> Response {
    let base = frontend_base(&services.config);
    let encoded_provider = query_value(&provider_id);
    let unavailable = || redirect(&format!("{base}/?sso_login=unavailable&provider={encoded_provider}"), vec![]);
    if !oidc::mailbox_available(&services.config) || services.config.demo.mode {
        return unavailable();
    }
    let provider = match oidc::provider_from_db(&services.server_db, &provider_id).await {
        Ok(Some(p)) if p.enabled => p,
        _ => return unavailable(),
    };
    let discovery = match oidc::discovery(&provider).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC provider discovery failed");
            return unavailable();
        }
    };
    let (nonce, verifier, challenge) = oidc::new_flow();
    let browser_id = crate::routes::auth::extract_browser_id(&headers).unwrap_or_default();
    let Some(state) = oidc::seal_state(&nonce, "login", &provider.id, &browser_id) else { return unavailable() };
    let url = oidc::auth_url(&provider, &discovery, &state, &nonce, &challenge, None);
    redirect(&url, vec![set_cookie(&nonce, &verifier, secure, STATE_TTL_SECS)])
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ReauthState {
    account_id: String,
    user_hash: String,
    return_to: String,
}

pub async fn callback(
    Path(provider_id): Path<String>,
    services: AppServices,
    client: crate::routes::sessions::Client,
    crate::routes::SecureCookies(secure): crate::routes::SecureCookies,
    crate::routes::ClientIp(client_ip): crate::routes::ClientIp,
    Query(q): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Response {
    callback_for(&provider_id, services, client, secure, q, headers, client_ip).await
}

fn link_callback_session(
    services: &AppServices,
    headers: &HeaderMap,
    account_id: &str,
    expected_user: &str,
) -> Option<SessionState> {
    // The provider redirect has no active-account header. Resolve the session
    // from the browser/session cookies when they are present, and bind it to
    // the sealed state. In a real cross-site provider redirect the
    // SameSite=Strict session cookies are not sent; then the live session of
    // the account named in the sealed state is checked instead (the __Host-
    // flow cookie already binds the browser to this flow).
    let has_session_cookies = crate::auth::middleware::cookie_value_from_headers(headers, crate::auth::middleware::BROWSER_COOKIE).is_some()
        || headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.split(';').any(|c| c.trim().starts_with("rav_session_")));
    let session = match crate::auth::middleware::session_from_headers(&services.store, headers, account_id) {
        Some(s) => Some(s),
        None if !has_session_cookies => services.store.get_session_for_account(account_id),
        None => None,
    }?;
    (session.user_hash == expected_user).then_some(session)
}

async fn callback_for(
    provider_id: &str,
    services: AppServices,
    client: crate::routes::sessions::Client,
    secure: bool,
    q: CallbackQuery,
    headers: HeaderMap,
    client_ip: std::net::IpAddr,
) -> Response {
    let config = services.config.clone();
    let base = frontend_base(&config);
    let clear = clear_cookie(secure);
    let encoded_provider = query_value(provider_id);
    let opened = q.state.as_deref().and_then(oidc::open_state);
    let purpose = opened
        .as_ref()
        .filter(|o| o.provider == provider_id)
        .map(|o| o.purpose.clone())
        .unwrap_or_default();
    let invite_token = opened
        .as_ref()
        .filter(|o| o.purpose == "invite")
        .and_then(|o| serde_json::from_str::<super::invitations::InvitationState>(&o.extra).ok())
        .map(|s| s.token);
    let link_failed = |reason: &str| {
        tracing::warn!(provider = provider_id, reason, "OIDC link did not complete");
        redirect(&format!("{base}/mail?sso=link_failed&provider={encoded_provider}#/settings/security"), vec![clear.clone()])
    };
    let reauth_failed = |reason: &str| {
        tracing::warn!(provider = provider_id, reason, "OIDC re-confirmation did not complete");
        redirect(&format!("{base}/mail?sso=reauth_failed&provider={encoded_provider}#/settings/security"), vec![clear.clone()])
    };
    let invitation_failed = |reason: &str| {
        tracing::warn!(provider = provider_id, reason, "OIDC invitation did not complete");
        let query = match invite_token.as_deref() {
            Some(token) => format!("token={}&error={reason}", query_value(token)),
            None => format!("error={reason}"),
        };
        redirect(&format!("{base}/onboarding?{query}"), vec![clear.clone()])
    };
    let login_failed = |reason: &str, login: Option<&str>| {
        crate::routes::auth::log_failed_login(client_ip, login.unwrap_or(provider_id), reason);
        redirect(&format!("{base}/?sso_login={reason}&provider={encoded_provider}"), vec![clear.clone()])
    };
    let fail = |reason: &str| match purpose.as_str() {
        "link" => link_failed(reason),
        "reauth" => reauth_failed(reason),
        "invite" => invitation_failed(reason),
        _ => login_failed(reason, None),
    };
    let provider = match oidc::provider_from_db(&services.server_db, provider_id).await {
        Ok(Some(p)) if p.enabled => p,
        _ => return fail("unavailable"),
    };
    if q.error.is_some() {
        return fail("cancelled");
    }
    let Some(code) = q.code.as_deref() else { return fail("failed") };
    let Some(opened) = opened else { return fail("expired") };
    if opened.provider != provider.id
        || !matches!(opened.purpose.as_str(), "link" | "login" | "reauth" | "invite")
    {
        return fail("expired");
    }
    let cookie = nonce_cookie(&headers, secure);
    let Some((nonce, verifier)) = cookie.as_deref().and_then(|c| c.split_once('.')) else { return fail("expired") };
    if opened.nonce != nonce {
        return fail("expired");
    }
    let link_session = if opened.purpose == "link" {
        let parts: Vec<&str> = opened.extra.split('\t').collect();
        if parts.len() != 2 {
            return link_failed("failed");
        }
        let Some(session) = link_callback_session(&services, &headers, parts[1], parts[0]) else {
            return link_failed("session");
        };
        if services.db_pool_manager.flags().is_disabled(&session.email) || !on_configured_server(&config, &session) {
            return link_failed("session");
        }
        Some(session)
    } else {
        None
    };
    if opened.purpose == "reauth" {
        let Ok(extra) = serde_json::from_str::<ReauthState>(&opened.extra) else {
            return reauth_failed("failed");
        };
        if !services.store.has_session_for(&extra.account_id, &extra.user_hash) {
            return reauth_failed("expired");
        }
    }
    let discovery = match oidc::discovery(&provider).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC provider discovery failed");
            return fail("unavailable");
        }
    };
    let tokens = match oidc::exchange_code(&provider, &discovery, code, verifier).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC token exchange failed");
            return fail("failed");
        }
    };
    let user = match oidc::authenticate(&provider, &discovery, &tokens, &opened.nonce).await {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC identity validation failed");
            return fail("failed");
        }
    };
    let ctx = CallbackContext {
        services: &services,
        config: &config,
        provider: &provider,
        base: &base,
        encoded_provider: &encoded_provider,
        clear: &clear,
        client_ip,
    };
    match opened.purpose.as_str() {
        "link" => {
            let Some(session) = link_session else { return link_failed("session") };
            finish_link(&ctx, user, tokens, session).await
        }
        "reauth" => finish_reauth(&ctx, user, tokens, &opened).await,
        "invite" => finish_invitation(&ctx, user, tokens, &opened, &client, &headers, secure).await,
        _ => finish_login(&ctx, user, tokens, &client, (&opened.extra, &headers), secure).await,
    }
}

struct CallbackContext<'a> {
    services: &'a AppServices,
    config: &'a std::sync::Arc<AppConfig>,
    provider: &'a oidc::Provider,
    base: &'a str,
    encoded_provider: &'a str,
    clear: &'a str,
    client_ip: std::net::IpAddr,
}

fn failed_redirect(base: &str, path: &str, query: &str, clear: &str) -> Response {
    redirect(&format!("{base}{path}{query}"), vec![clear.to_string()])
}

async fn finish_link(
    ctx: &CallbackContext<'_>,
    user: oidc::Identity,
    tokens: oidc::Tokens,
    session: SessionState,
) -> Response {
    let (services, provider, base, encoded_provider, clear) = (ctx.services, ctx.provider, ctx.base, ctx.encoded_provider, ctx.clear);
    let fail = |reason: &str| {
        tracing::warn!(provider = %provider.id, reason, "OIDC link did not complete");
        failed_redirect(base, "/mail", &format!("?sso=link_failed&provider={encoded_provider}#/settings/security"), clear)
    };
    let Some(refresh) = tokens.refresh_token else {
        tracing::warn!(provider = %provider.id, "OIDC provider returned no refresh token; ask for offline_access");
        return fail("failed");
    };
    let Some(sealed) = oidc::seal_refresh(&refresh) else { return fail("failed") };
    let link = db::server::OidcLink {
        provider_id: provider.id.clone(),
        issuer: user.issuer,
        subject: user.subject,
        user_hash: session.user_hash.clone(),
        login: session.email.clone(),
        email: user.email.filter(|e| !e.is_empty()),
        refresh_sealed: Some(sealed),
        last_login_at: None,
    };
    let connected = link.email.clone().unwrap_or_else(|| link.login.clone());
    match oidc::save_oidc_link_locked(&services.server_db, link, oidc::now()).await {
        Ok(()) => redirect(
            &format!(
                "{base}/mail?sso=connected&provider={encoded_provider}&account={}#/settings/security",
                query_value(&connected)
            ),
            vec![clear.to_string()],
        ),
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC link refused");
            oidc::revoke(provider, &refresh).await;
            fail("failed")
        }
    }
}

/// Whether an ID token proves a sign-in made for this re-confirmation
/// (started at `started`): `auth_time` from then on when the provider sends
/// it. Google and Entra ID (by default) send none; then the token must have
/// been issued (`iat`) by this flow, which asked the provider to sign in
/// again (`prompt=login`, `max_age=0`). 30 s allow for clock skew.
fn reauth_fresh(user: &oidc::Identity, started: i64, now: i64) -> bool {
    let at = match (user.auth_time, user.issued_at) {
        (Some(auth_time), _) => auth_time,
        (None, Some(iat)) => iat,
        (None, None) => return false,
    };
    at + 30 >= started && at <= now + 60
}

async fn finish_reauth(
    ctx: &CallbackContext<'_>,
    user: oidc::Identity,
    tokens: oidc::Tokens,
    opened: &oidc::OpenedState,
) -> Response {
    let (services, provider, base, encoded_provider, clear) = (ctx.services, ctx.provider, ctx.base, ctx.encoded_provider, ctx.clear);
    let fail = |reason: &str| {
        tracing::warn!(provider = %provider.id, reason, "OIDC re-confirmation did not complete");
        failed_redirect(base, "/mail", &format!("?sso=reauth_failed&provider={encoded_provider}#/settings/security"), clear)
    };
    let extra: ReauthState = match serde_json::from_str(&opened.extra) {
        Ok(v) => v,
        Err(_) => return fail("failed"),
    };
    if !services.store.has_session_for(&extra.account_id, &extra.user_hash) {
        return fail("expired");
    }
    if !reauth_fresh(&user, opened.issued_at, oidc::now()) {
        tracing::warn!(
            provider = %provider.id,
            auth_time = ?user.auth_time,
            iat = ?user.issued_at,
            issued_at = opened.issued_at,
            "OIDC re-confirmation was not fresh"
        );
        return fail("stale");
    }
    let found = db::server::with_server_db(&services.server_db, {
        let provider_id = provider.id.clone();
        let issuer = user.issuer.clone();
        let subject = user.subject.clone();
        move |c| db::server::find_oidc_link_by_subject(c, &provider_id, &issuer, &subject)
    })
    .await;
    let link = match found {
        Ok(Some(l)) if l.provider_id == provider.id && l.user_hash == extra.user_hash => l,
        Ok(_) => return fail("unlinked"),
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "Could not read the OIDC link");
            return fail("failed");
        }
    };
    if let Err(e) = oidc::check_link_account_active(ctx.config, &services.server_db, services.db_pool_manager.flags(), &link).await {
        tracing::warn!(provider = %provider.id, error = %e, "OIDC re-confirmation account is not active");
        return fail("unavailable");
    }
    if let Some(refresh) = tokens.refresh_token.as_deref() {
        let Some(sealed) = oidc::seal_refresh(refresh) else { return fail("failed") };
        match oidc::store_link_refresh_token(&services.server_db, &link.provider_id, &link.issuer, &link.subject, sealed).await {
            Ok(true) => {}
            Ok(false) => return fail("unlinked"),
            Err(e) => {
                tracing::warn!(provider = %provider.id, error = %e, "Could not store the rotated OIDC refresh token");
                return fail("failed");
            }
        }
    }
    services.admin.stamp(&extra.account_id, std::time::Instant::now());
    let target = safe_return_to(&extra.return_to, base)
        .unwrap_or_else(|| format!("{base}/mail#/settings/security"));
    redirect(&target, vec![clear.to_string()])
}

async fn finish_login(
    ctx: &CallbackContext<'_>,
    user: oidc::Identity,
    tokens: oidc::Tokens,
    client: &crate::routes::sessions::Client,
    (state_browser, headers): (&str, &HeaderMap),
    secure: bool,
) -> Response {
    let (services, config, provider, base, encoded_provider, clear, client_ip) =
        (ctx.services, ctx.config.as_ref(), ctx.provider, ctx.base, ctx.encoded_provider, ctx.clear, ctx.client_ip);
    let fail = |reason: &str, login: Option<&str>| {
        crate::routes::auth::log_failed_login(client_ip, login.unwrap_or(&provider.id), reason);
        failed_redirect(base, "/", &format!("?sso_login={reason}&provider={encoded_provider}"), clear)
    };
    if !oidc::mailbox_available(config) || config.demo.mode {
        return fail("unavailable", user.email.as_deref());
    }
    let found = db::server::with_server_db(&services.server_db, {
        let provider_id = provider.id.clone();
        let issuer = user.issuer.clone();
        let subject = user.subject.clone();
        move |c| db::server::find_oidc_link_by_subject(c, &provider_id, &issuer, &subject)
    })
    .await;
    let link = match found {
        Ok(Some(l)) if l.provider_id == provider.id => l,
        Ok(_) => return fail("unlinked", user.email.as_deref()),
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "Could not read the OIDC link");
            return fail("failed", user.email.as_deref());
        }
    };
    if let Err(e) = oidc::check_link_account_active(config, &services.server_db, services.db_pool_manager.flags(), &link).await {
        tracing::warn!(provider = %provider.id, error = %e, "OIDC sign-in account is not active");
        return fail("unavailable", Some(&link.login));
    }
    if let Some(refresh) = tokens.refresh_token.as_deref() {
        let Some(sealed) = oidc::seal_refresh(refresh) else { return fail("failed", Some(&link.login)) };
        match oidc::store_link_refresh_token(&services.server_db, &link.provider_id, &link.issuer, &link.subject, sealed).await {
            Ok(true) => {}
            Ok(false) => return fail("unlinked", Some(&link.login)),
            Err(e) => {
                tracing::warn!(provider = %provider.id, error = %e, "Could not store the rotated OIDC refresh token");
                return fail("failed", Some(&link.login));
            }
        }
    } else if link.refresh_sealed.as_deref().and_then(oidc::open_refresh).is_none() {
        return fail("failed", Some(&link.login));
    }
    let browser_id = signin_browser(&services.store, state_browser, headers);
    match finish_oidc_sign_in(ctx, &link, browser_id, client, secure).await {
        Ok(response) => response,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e.detail(), "OIDC sign-in session was not created");
            fail(e.login_reason(), Some(&link.login))
        }
    }
}

enum SessionStartError {
    Unavailable(String),
    Unlinked(String),
    Failed(String),
}

impl SessionStartError {
    fn detail(&self) -> &str {
        match self {
            SessionStartError::Unavailable(m) | SessionStartError::Unlinked(m) | SessionStartError::Failed(m) => m,
        }
    }
    fn login_reason(&self) -> &'static str {
        match self {
            SessionStartError::Unavailable(_) => "unavailable",
            SessionStartError::Unlinked(_) => "unlinked",
            SessionStartError::Failed(_) => "failed",
        }
    }
    fn invitation_reason(&self) -> &'static str {
        match self {
            SessionStartError::Unavailable(_) => "unavailable",
            SessionStartError::Unlinked(_) | SessionStartError::Failed(_) => "failed",
        }
    }
}

/// Build the login request, resolve the account's data directory, create the
/// SSO session and redirect into Mail. Shared by SSO sign-in and invitation
/// acceptance.
async fn finish_oidc_sign_in(
    ctx: &CallbackContext<'_>,
    link: &db::server::OidcLink,
    browser_id: Option<String>,
    client: &crate::routes::sessions::Client,
    secure: bool,
) -> Result<Response, SessionStartError> {
    let (services, config, provider, base, clear) =
        (ctx.services, ctx.config.as_ref(), ctx.provider, ctx.base, ctx.clear);
    let body = crate::routes::auth::LoginRequest {
        email: link.login.clone(),
        password: String::new(),
        remember: false,
        imap_host: None,
        imap_port: None,
        imap_tls: None,
        smtp_host: None,
        smtp_port: None,
        smtp_tls: None,
        browser_id,
        totp_code: None,
        passkey_assertion: None,
    };
    let server = crate::routes::auth::EffectiveServerConfig::build(&body, config)
        .map_err(|(_, e)| SessionStartError::Unavailable(e))?;
    let resolved = crate::users::login_case::resolve(
        config,
        &services.server_db,
        &link.login,
        crate::users::login_case::Scope::Configured,
    )
    .await
    .map_err(|e| SessionStartError::Unavailable(e.to_string()))?;
    // The link must name the data directory the login resolves to now;
    // otherwise the session would open another directory than the one
    // linked (one made from a custom-server session, or moved since).
    if resolved.hash != link.user_hash {
        return Err(SessionStartError::Unlinked("the link does not match the account's data directory".into()));
    }
    let mail_secret = oidc::encode_mail_secret(&provider.id, &link.issuer, &link.subject)
        .ok_or_else(|| SessionStartError::Failed("could not encode the SSO session marker".into()))?;
    let created = crate::routes::auth::create_login_session(
        body,
        server,
        services,
        &client.info,
        &resolved,
        (AuthMethod::Oidc, Some(mail_secret)),
        secure,
    )
    .await;
    if created.status() == StatusCode::CONFLICT {
        // This account is already signed in in this browser: nothing to add.
        return Ok(redirect(&format!("{base}/mail"), vec![clear.to_string()]));
    }
    if created.status() != StatusCode::CREATED {
        return Err(SessionStartError::Failed(format!("sign-in session returned {}", created.status())));
    }
    match oidc::record_link_login(&services.server_db, &link.provider_id, &link.issuer, &link.subject, None, oidc::now()).await {
        Ok(true) => {}
        Ok(false) => tracing::warn!(provider = %provider.id, "OIDC link disappeared after sign-in"),
        Err(e) => tracing::warn!(provider = %provider.id, error = %e, "Could not record the OIDC link login"),
    }
    let mut cookies: Vec<String> = created
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    cookies.push(clear.to_string());
    Ok(redirect(&format!("{base}/mail"), cookies))
}

/// The browser a sign-in joins: the one named in the sealed state (read at
/// `start`), else the browser cookie when the callback got it; only while
/// the session store still knows it. `None` starts a new browser.
fn signin_browser(store: &crate::auth::session::SessionStore, state_browser: &str, headers: &HeaderMap) -> Option<String> {
    let known = |id: &str| crate::auth::session::SessionStore::valid_browser_id(id) && store.browser_exists(id);
    if known(state_browser) {
        return Some(state_browser.to_string());
    }
    crate::routes::auth::extract_browser_id(headers).filter(|id| known(id))
}

/// Do not revoke a refresh token we did not use when a link for the same
/// provider identity exists now: Google treats it as the same grant and would
/// sign the account out.
async fn revoke_unused_refresh(
    services: &AppServices,
    provider: &oidc::Provider,
    issuer: &str,
    subject: &str,
    refresh: &str,
) {
    let linked = db::server::with_server_db(&services.server_db, {
        let provider_id = provider.id.clone();
        let issuer = issuer.to_string();
        let subject = subject.to_string();
        move |c| db::server::find_oidc_link_by_subject(c, &provider_id, &issuer, &subject)
    })
    .await;
    match linked {
        Ok(Some(_)) => {}
        Ok(None) => oidc::revoke(provider, refresh).await,
        Err(e) => tracing::warn!(provider = %provider.id, error = %e, "Could not check the OIDC link before revoking"),
    }
}

/// Finish an invitation: require the provider's verified email to match the
/// invited login, consume the invitation and save the link in one transaction,
/// then create the SSO login session and enter the app.
async fn finish_invitation(
    ctx: &CallbackContext<'_>,
    user: oidc::Identity,
    tokens: oidc::Tokens,
    opened: &oidc::OpenedState,
    client: &crate::routes::sessions::Client,
    headers: &HeaderMap,
    secure: bool,
) -> Response {
    let (services, config, provider, base, clear) =
        (ctx.services, ctx.config.as_ref(), ctx.provider, ctx.base, ctx.clear);
    let state = serde_json::from_str::<super::invitations::InvitationState>(&opened.extra).ok();
    let invite_token = state.as_ref().map(|s| s.token.clone()).filter(|t| !t.is_empty());
    let fail = |reason: &str| {
        tracing::warn!(provider = %provider.id, reason, "OIDC invitation did not complete");
        let query = match invite_token.as_deref() {
            Some(token) => format!("?token={}&error={reason}", query_value(token)),
            None => format!("?error={reason}"),
        };
        failed_redirect(base, "/onboarding", &query, clear)
    };
    if !oidc::mailbox_available(config) || config.demo.mode {
        return fail("unavailable");
    }
    let Some(state) = state else { return fail("failed") };
    if state.invitation_id.is_empty() || state.token_hash.is_empty() {
        return fail("failed");
    }
    let found = db::server::with_server_db(&services.server_db, {
        let token_hash = state.token_hash.clone();
        move |c| db::server::find_sso_invitation_by_token_hash(c, &token_hash)
    })
    .await;
    let invitation = match found {
        Ok(Some(i)) if i.id == state.invitation_id => i,
        Ok(_) => return fail("invalid"),
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "Could not read the SSO invitation");
            return fail("failed");
        }
    };
    if invitation.revoked_at.is_some() {
        return fail("revoked");
    }
    if invitation.accepted_at.is_some() {
        return fail("used");
    }
    if invitation.expires_at <= oidc::now() {
        return fail("expired");
    }
    if invitation.provider_id != provider.id || !super::invitations::provider_can_invite(provider) {
        tracing::warn!(provider = %provider.id, invited_provider = %invitation.provider_id, "OIDC invitation provider did not match");
        return fail("provider");
    }
    if !user.email_verified {
        tracing::warn!(provider = %provider.id, user = %invitation.login, "OIDC invitation email is not verified");
        return fail("email_unverified");
    }
    let Some(email) = user.email.as_deref().map(str::trim).filter(|e| !e.is_empty()).map(str::to_string) else {
        tracing::warn!(provider = %provider.id, user = %invitation.login, "OIDC invitation had no verified email");
        return fail("email_unverified");
    };
    if !email.eq_ignore_ascii_case(&invitation.login) {
        tracing::warn!(provider = %provider.id, user = %invitation.login, "OIDC invitation email did not match");
        return fail("email_mismatch");
    }
    let login = match super::invitations::active_invited_login(services, &invitation.login).await {
        Ok(login) => login,
        Err(reason) => return fail(reason),
    };
    // The account must still be unused (no sign-in, no data). The sign-in
    // part is checked once more inside the accept transaction below.
    match super::invitations::account_used(services, &[invitation.login.as_str(), login.as_str()]).await {
        Ok(false) => {}
        Ok(true) => return fail("account_used"),
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC invitation: could not check whether the account was used");
            return fail("unavailable");
        }
    }
    let Some(refresh) = tokens.refresh_token else {
        tracing::warn!(provider = %provider.id, "OIDC provider returned no refresh token for invitation");
        return fail("failed");
    };
    let Some(sealed) = oidc::seal_refresh(&refresh) else { return fail("failed") };
    let resolved = match crate::users::login_case::resolve(
        config,
        &services.server_db,
        &login,
        crate::users::login_case::Scope::Configured,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC invitation account resolution failed");
            return fail("unavailable");
        }
    };
    // The session uses the settled directory hash: the lower-case login hash
    // with LOGIN_CASE=lower, otherwise the hash resolve picked.
    let user_hash = if config.lower_logins() { config.user_hash(&login) } else { resolved.hash.clone() };
    // Keep the link's login spelling consistent with the directory hash it
    // points at (and with the mailbox check in `auth::oidc::mailbox`).
    let link_login = if crate::auth::user_data::hash_email(&login) == user_hash {
        login.clone()
    } else if crate::auth::user_data::hash_email(&login.to_lowercase()) == user_hash {
        login.to_lowercase()
    } else {
        login.clone()
    };
    let link = db::server::OidcLink {
        provider_id: provider.id.clone(),
        issuer: user.issuer.clone(),
        subject: user.subject.clone(),
        user_hash,
        login: link_login,
        email: Some(email),
        refresh_sealed: Some(sealed),
        last_login_at: None,
    };
    // Consume the invitation and save the link before creating the session:
    // an expired, revoked or already-used invitation must not provision the
    // user's data directory or leave side effects behind.
    let accepted = oidc::accept_invitation_with_link_locked(
        &services.server_db,
        &state.invitation_id,
        &state.token_hash,
        link.clone(),
        oidc::now(),
    )
    .await;
    let outcome = match accepted {
        Ok(outcome) => outcome,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC invitation could not be accepted");
            revoke_unused_refresh(services, provider, &link.issuer, &link.subject, &refresh).await;
            return fail("failed");
        }
    };
    match outcome {
        db::server::AcceptInvitation::Accepted => {}
        db::server::AcceptInvitation::Invalid => {
            revoke_unused_refresh(services, provider, &link.issuer, &link.subject, &refresh).await;
            return fail("used");
        }
        db::server::AcceptInvitation::AlreadyLinked => {
            revoke_unused_refresh(services, provider, &link.issuer, &link.subject, &refresh).await;
            return fail("already_linked");
        }
        db::server::AcceptInvitation::AccountUsed => {
            revoke_unused_refresh(services, provider, &link.issuer, &link.subject, &refresh).await;
            return fail("account_used");
        }
        db::server::AcceptInvitation::IdentityLinked => {
            // The provider identity belongs to another Rave account; never
            // revoke the grant that account is using.
            return fail("linked_elsewhere");
        }
    }
    crate::routes::admin::log_action_detail(
        services,
        &invitation.login,
        "accept_invitation",
        &invitation.login,
        Some(format!("provider={} subject={}", provider.id, link.subject)),
    )
    .await;
    super::invitations::notify_invitation_accepted(config, &invitation.login, &provider.display_name).await;
    let browser_id = signin_browser(&services.store, &state.browser_id, headers);
    match finish_oidc_sign_in(ctx, &link, browser_id, client, secure).await {
        Ok(response) => response,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e.detail(), "OIDC invitation session was not created");
            fail(e.invitation_reason())
        }
    }
}

pub async fn status(
    Extension(session): Extension<SessionState>,
    services: AppServices,
) -> Json<serde_json::Value> {
    let providers = oidc::providers_from_db(&services.server_db, true).await.unwrap_or_default();
    let mut list = Vec::new();
    for p in providers {
        let linked = db::server::with_server_db(&services.server_db, {
            let user_hash = session.user_hash.clone();
            let id = p.id.clone();
            move |c| db::server::find_oidc_link_by_user(c, &user_hash, &id)
        })
        .await
        .ok()
        .flatten();
        list.push(match linked {
            Some(l) => serde_json::json!({
                "id": p.id, "display_name": p.display_name, "linked": true, "email": l.email, "mailbox": l.login
            }),
            None => serde_json::json!({
                "id": p.id, "display_name": p.display_name, "linked": false, "email": null, "mailbox": null
            }),
        });
    }
    Json(serde_json::json!({ "providers": list }))
}

pub async fn link(
    Path(provider_id): Path<String>,
    Extension(session): Extension<SessionState>,
    services: AppServices,
    crate::routes::SecureCookies(secure): crate::routes::SecureCookies,
) -> Response {
    link_for(&provider_id, session, services, secure).await
}

/// Whether a session is on the configured mail server. A link is only made
/// from such a session: SSO signs in to the configured server, and a
/// custom-server session's login names another server's mailbox.
fn on_configured_server(config: &AppConfig, session: &SessionState) -> bool {
    config.is_configured_server(&session.imap_host, session.imap_port, session.imap_tls)
}

async fn link_for(provider_id: &str, session: SessionState, services: AppServices, secure: bool) -> Response {
    if !on_configured_server(&services.config, &session) {
        return admin_error(StatusCode::BAD_REQUEST, "Single sign-on can only be linked to an account on this server's mail server");
    }
    let provider = match oidc::provider_from_db(&services.server_db, provider_id).await {
        Ok(Some(p)) if p.enabled => p,
        _ => return admin_error(StatusCode::NOT_FOUND, "SSO provider is not enabled"),
    };
    let discovery = match oidc::discovery(&provider).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC provider discovery failed");
            return admin_error(StatusCode::SERVICE_UNAVAILABLE, "Could not reach the SSO provider");
        }
    };
    let (nonce, verifier, challenge) = oidc::new_flow();
    let extra = [session.user_hash.clone(), session.account_id.clone()].join("\t");
    let Some(state) = oidc::seal_state(&nonce, "link", &provider.id, &extra) else {
        return admin_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not start SSO linking");
    };
    let url = oidc::auth_url_with(
        &provider,
        &discovery,
        &state,
        &nonce,
        &challenge,
        oidc::AuthUrlOptions { hint: Some(&session.email), prompt: Some("select_account consent"), max_age: None },
    );
    let mut res = Json(serde_json::json!({ "url": url })).into_response();
    if let Ok(v) = axum::http::HeaderValue::from_str(&set_cookie(&nonce, &verifier, secure, STATE_TTL_SECS)) {
        res.headers_mut().insert(header::SET_COOKIE, v);
    }
    res
}

#[derive(Deserialize)]
pub struct ReauthStartRequest {
    #[serde(default)]
    pub return_to: Option<String>,
}

/// `POST /api/auth/oidc/{provider}/reauth`: start a fresh identity-provider
/// confirmation for the current OIDC session. The callback stamps the admin
/// re-authentication TTL without replacing the mailbox session.
pub async fn reauth_start(
    Path(provider_id): Path<String>,
    Extension(session): Extension<SessionState>,
    services: AppServices,
    crate::routes::SecureCookies(secure): crate::routes::SecureCookies,
    Json(body): Json<ReauthStartRequest>,
) -> Response {
    if session.auth_method != AuthMethod::Oidc {
        return admin_error(StatusCode::BAD_REQUEST, "Only an SSO session can confirm with its identity provider");
    }
    let Some(linked_provider) = oidc::mail_provider(&session.password) else {
        return admin_error(StatusCode::BAD_REQUEST, "This SSO session has no linked provider");
    };
    if linked_provider != provider_id {
        return admin_error(StatusCode::BAD_REQUEST, "That SSO provider is not the one this session signed in with");
    }
    let provider = match oidc::provider_from_db(&services.server_db, &provider_id).await {
        Ok(Some(p)) if p.enabled => p,
        _ => return admin_error(StatusCode::NOT_FOUND, "SSO provider is not enabled"),
    };
    let discovery = match oidc::discovery(&provider).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(provider = %provider.id, error = %e, "OIDC provider discovery failed");
            return admin_error(StatusCode::SERVICE_UNAVAILABLE, "Could not reach the SSO provider");
        }
    };
    let base = frontend_base(&services.config);
    let return_to = body
        .return_to
        .filter(|r| safe_return_to(r, &base).is_some())
        .unwrap_or_else(|| format!("{base}/mail#/settings/security"));
    let extra = match serde_json::to_string(&ReauthState {
        account_id: session.account_id.clone(),
        user_hash: session.user_hash.clone(),
        return_to,
    }) {
        Ok(v) => v,
        Err(_) => return admin_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not start SSO confirmation"),
    };
    let (nonce, verifier, challenge) = oidc::new_flow();
    let Some(state) = oidc::seal_state(&nonce, "reauth", &provider.id, &extra) else {
        return admin_error(StatusCode::INTERNAL_SERVER_ERROR, "Could not start SSO confirmation");
    };
    let url = oidc::auth_url_with(
        &provider,
        &discovery,
        &state,
        &nonce,
        &challenge,
        oidc::AuthUrlOptions { hint: Some(&session.email), prompt: Some("login"), max_age: Some(0) },
    );
    let mut res = Json(serde_json::json!({ "url": url })).into_response();
    if let Ok(v) = axum::http::HeaderValue::from_str(&set_cookie(&nonce, &verifier, secure, STATE_TTL_SECS)) {
        res.headers_mut().insert(header::SET_COOKIE, v);
    }
    res
}

pub async fn unlink(
    Path(provider_id): Path<String>,
    Extension(session): Extension<SessionState>,
    services: AppServices,
) -> Response {
    unlink_for(&provider_id, session, services).await
}

async fn unlink_for(
    provider_id: &str,
    session: SessionState,
    services: AppServices,
) -> Response {
    let _policy_guard = super::policy::exclusive(&services.admin).await;
    let existing = db::server::with_server_db(&services.server_db, {
        let user_hash = session.user_hash.clone();
        let id = provider_id.to_string();
        move |c| db::server::find_oidc_link_by_user(c, &user_hash, &id)
    })
    .await
    .ok()
    .flatten();
    if existing.is_some()
        && let Err(response) = super::policy::ensure_not_locked_out(
            &services,
            super::policy::Exclude::Link { user_hash: &session.user_hash, provider_id },
        )
        .await
    {
        return response;
    }
    let removed = db::server::with_server_db(&services.server_db, {
        let user_hash = session.user_hash.clone();
        let id = provider_id.to_string();
        move |c| db::server::delete_oidc_link(c, &user_hash, &id)
    })
    .await;
    match removed {
        Ok(removed) => {
            services.store.revoke_oidc_sessions_for_provider(&session.user_hash, provider_id);
            if let Some(link) = existing {
                oidc::forget_link_cache(&link.issuer, &link.subject);
                if let Some(refresh) = link.refresh_sealed.as_deref().and_then(oidc::open_refresh)
                    && let Ok(Some(provider)) = oidc::provider_from_db(&services.server_db, &link.provider_id).await
                {
                    oidc::revoke(&provider, &refresh).await;
                }
            }
            Json(serde_json::json!({ "removed": removed })).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "Could not delete the OIDC link");
            error_json(StatusCode::INTERNAL_SERVER_ERROR, "An internal error occurred")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(auth_time: Option<i64>, issued_at: Option<i64>) -> oidc::Identity {
        oidc::Identity {
            issuer: "https://idp.example".into(),
            subject: "alice-subject".into(),
            email: None,
            email_verified: false,
            auth_time,
            issued_at,
        }
    }

    #[test]
    fn reauth_freshness_uses_auth_time_then_iat() {
        let (started, now) = (10_000, 10_020);
        assert!(reauth_fresh(&identity(Some(10_010), Some(10_010)), started, now));
        // auth_time decides when present, even if the token itself is new.
        assert!(!reauth_fresh(&identity(Some(5_000), Some(10_010)), started, now));
        // Without auth_time (Google, Entra ID): a token issued by this flow.
        assert!(reauth_fresh(&identity(None, Some(10_015)), started, now));
        assert!(reauth_fresh(&identity(None, Some(started - 20)), started, now), "clock skew");
        assert!(!reauth_fresh(&identity(None, Some(started - 600)), started, now), "a token from before the flow");
        assert!(!reauth_fresh(&identity(None, Some(now + 3600)), started, now), "a token from the future");
        assert!(!reauth_fresh(&identity(None, None), started, now));
    }
}
