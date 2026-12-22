use super::*;
use std::sync::Arc;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{KeyInit as HmacKeyInit, Mac, SimpleHmac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
/// The identity a linked SSO session stands for. The session keeps only this
/// reference (encoded in its password slot), never a copy of the refresh
/// token: the link in the server database is authoritative and rotated
/// refresh tokens stay in one place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxIdentity {
    pub provider: String,
    pub issuer: String,
    pub subject: String,
    /// Random per-session value so signing out one browser session can
    /// invalidate its mailbox tokens without touching another session.
    #[serde(default)]
    pub sid: String,
}

/// Encode a linked identity as an unforgeable session mailbox credential.
/// The server-key AEAD keeps an ordinary password that happens to start with
/// the marker prefix from ever being mistaken for an SSO session. Each
/// sign-in gets its own `sid`.
pub fn encode_mail_secret(provider_id: &str, issuer: &str, subject: &str) -> Option<String> {
    let g = global()?;
    let mut sid_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut sid_bytes);
    let identity = MailboxIdentity {
        provider: provider_id.to_string(),
        issuer: issuer.to_string(),
        subject: subject.to_string(),
        sid: URL_SAFE_NO_PAD.encode(sid_bytes),
    };
    let json = serde_json::to_vec(&identity).ok()?;
    let sealed = seal_sealed(&g.session_cipher, &json);
    Some(format!("{MAIL_OAUTH_PREFIX}{}", URL_SAFE_NO_PAD.encode(sealed)))
}

/// Open a session mailbox credential into the linked identity. Ordinary
/// passwords, including arbitrary strings with the same prefix, return `None`.
pub fn parse_mail_secret(secret: &str) -> Option<MailboxIdentity> {
    let g = global()?;
    let rest = secret.strip_prefix(MAIL_OAUTH_PREFIX)?;
    let sealed = URL_SAFE_NO_PAD.decode(rest).ok()?;
    let bytes = open_sealed(&g.session_cipher, &sealed)?;
    let identity: MailboxIdentity = serde_json::from_slice(&bytes).ok()?;
    if identity.provider.is_empty() || identity.issuer.is_empty() || identity.subject.is_empty() {
        return None;
    }
    Some(identity)
}

/// A stable, non-secret reference to the session marker, used to bind
/// mailbox tokens to the live session that created them.
pub fn session_marker_ref(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The provider that created an SSO mailbox session, when the password slot
/// holds Rave's sealed session marker.
pub fn mail_provider(secret: &str) -> Option<String> {
    parse_mail_secret(secret).map(|identity| identity.provider)
}

/// The claims inside Rave's short-lived mailbox token. Dovecot only needs the
/// username; the identity fields let introspection verify that the link and
/// account are still active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxToken {
    pub login: String,
    pub user_hash: String,
    pub provider: String,
    pub issuer: String,
    pub subject: String,
    #[serde(default)]
    pub session_ref: String,
    pub exp: i64,
}

pub(super) fn mailbox_mac(g: &Global, signed: &str) -> Result<Vec<u8>, String> {
    let mut mac = <SimpleHmac<Sha256> as HmacKeyInit>::new_from_slice(&g.mailbox_key)
        .map_err(|_| "mailbox token signing is not configured".to_string())?;
    mac.update(signed.as_bytes());
    Ok(mac.finalize().into_bytes().to_vec())
}

/// Mint a short-lived signed mailbox token for the bundled Dovecot.
pub fn mint_mailbox_token(
    login: &str,
    user_hash: &str,
    provider: &str,
    issuer: &str,
    subject: &str,
    session_ref: &str,
) -> Result<String, String> {
    let g = global().ok_or_else(|| "OIDC SSO is not initialized".to_string())?;
    let token = MailboxToken {
        login: login.to_string(),
        user_hash: user_hash.to_string(),
        provider: provider.to_string(),
        issuer: issuer.to_string(),
        subject: subject.to_string(),
        session_ref: session_ref.to_string(),
        exp: now() + MAILBOX_TOKEN_TTL_SECS,
    };
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&token).map_err(|e| format!("mailbox token: {e}"))?);
    let signed = format!("{MAILBOX_TOKEN_PREFIX}{payload}");
    let sig = mailbox_mac(g, &signed)?;
    Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig)))
}

/// Verify a Rave mailbox token from Dovecot's introspection request.
pub fn verify_mailbox_token(token: &str) -> Result<MailboxToken, String> {
    let g = global().ok_or_else(|| "OIDC SSO is not initialized".to_string())?;
    let rest = token.strip_prefix(MAILBOX_TOKEN_PREFIX).ok_or_else(|| "unknown mailbox token format".to_string())?;
    let (payload, sig) = rest.split_once('.').ok_or_else(|| "malformed mailbox token".to_string())?;
    let provided = URL_SAFE_NO_PAD.decode(sig).map_err(|_| "malformed mailbox token signature".to_string())?;
    let expected = mailbox_mac(g, &format!("{MAILBOX_TOKEN_PREFIX}{payload}"))?;
    if !constant_time_eq(&provided, &expected) {
        return Err("mailbox token signature does not match".to_string());
    }
    let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| "malformed mailbox token payload".to_string())?;
    let token: MailboxToken =
        serde_json::from_slice(&bytes).map_err(|_| "malformed mailbox token payload".to_string())?;
    let now = now();
    if token.exp < now {
        return Err("mailbox token has expired".to_string());
    }
    if token.exp > now + MAILBOX_TOKEN_TTL_SECS + 60 {
        return Err("mailbox token expiry is out of range".to_string());
    }
    if token.login.is_empty() || token.user_hash.is_empty() || token.provider.is_empty() || token.issuer.is_empty() || token.subject.is_empty() {
        return Err("mailbox token is missing claims".to_string());
    }
    Ok(token)
}

/// Why a linked account may not use its mailbox: a definitive refusal
/// (disabled, deleted, not listed) or a retryable configuration/database/
/// directory failure. Keeping the two apart lets mailbox callers tell
/// Dovecot "wrong credentials" from "try again later" without matching text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAccountError {
    Refused(String),
    Unavailable(String),
}

impl std::fmt::Display for LinkAccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkAccountError::Refused(message) | LinkAccountError::Unavailable(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for LinkAccountError {}

/// Check that a linked account may still sign in and use its mailbox: active
/// in the server database and user directory, not disabled or being deleted,
/// and on the configured bundled mail server.
pub async fn check_link_account_active(config: &AppConfig, server_db: &ServerDb, flags: &UserFlags, link: &OidcLink) -> Result<(), LinkAccountError> {
    if !mailbox_available(config) {
        return Err(LinkAccountError::Unavailable("SSO mailbox sign-in is not configured on this server".to_string()));
    }
    if config.imap_host.as_deref().is_none() {
        return Err(LinkAccountError::Unavailable("the configured mail server is missing".to_string()));
    }
    if flags.is_disabled(&link.login) {
        return Err(LinkAccountError::Refused("the linked account is disabled".to_string()));
    }
    let login = link.login.clone();
    let user = crate::db::server::with_server_db(server_db, move |c| crate::db::server::get_user_ci(c, &login))
        .await
        .map_err(LinkAccountError::Unavailable)?;
    if let Some(user) = user
        && (user.disabled_at.is_some() || user.deletion_pending_at.is_some())
    {
        return Err(LinkAccountError::Refused("the linked account is disabled or being deleted".to_string()));
    }
    let listed = crate::users::listing::listed_active_login(config, &link.login)
        .await
        .map_err(LinkAccountError::Unavailable)?;
    match listed {
        Some(listed) if listed.eq_ignore_ascii_case(&link.login) => Ok(()),
        _ => Err(LinkAccountError::Refused("the linked account is not active in the user directory".to_string())),
    }
}

pub(super) fn link_lock_key(issuer: &str, subject: &str) -> String {
    format!("{issuer}\0{subject}")
}

/// Per-link refresh lock. A slow provider blocks only this link's mailbox
/// connections, not every SSO user, and every refresh-token writer (mail
/// connections and sign-in) serialises through the same lock.
pub(super) static LINK_LOCKS: std::sync::LazyLock<dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

pub(super) fn link_lock(issuer: &str, subject: &str) -> Arc<tokio::sync::Mutex<()>> {
    if LINK_LOCKS.len() > 256 {
        LINK_LOCKS.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    let entry = LINK_LOCKS
        .entry(link_lock_key(issuer, subject))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())));
    Arc::clone(entry.value())
}

#[derive(Clone)]
pub(super) struct CachedRefresh {
    provider_id: String,
    refresh_fingerprint: [u8; 32],
    valid_until: i64,
}

/// The provider access token itself is never used by Rave (only the fact that
/// the link was recently refreshed), so cache only a short valid-until stamp.
/// The sealed refresh token's fingerprint ties the entry to the current link.
pub(super) static REFRESH_CACHE: std::sync::LazyLock<dashmap::DashMap<String, CachedRefresh>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

pub(super) fn refresh_fingerprint(sealed: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(sealed);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub(super) fn refresh_cache_expires_at(expires_in: Option<i64>) -> i64 {
    let lifetime = expires_in.unwrap_or(300).max(1);
    let margin = lifetime.saturating_sub(60).max(1);
    now() + margin.min(REFRESH_CACHE_MAX_SECS)
}

pub(super) fn prune_refresh_cache() {
    if REFRESH_CACHE.len() > 256 {
        let cutoff = now();
        REFRESH_CACHE.retain(|_, entry| entry.valid_until > cutoff);
    }
}

pub(super) fn cached_refresh(issuer: &str, subject: &str, provider_id: &str, sealed: &[u8]) -> bool {
    let key = link_lock_key(issuer, subject);
    let Some(entry) = REFRESH_CACHE.get(&key) else { return false };
    entry.provider_id == provider_id
        && entry.refresh_fingerprint == refresh_fingerprint(sealed)
        && entry.valid_until > now()
}

pub(super) fn remember_refresh(
    issuer: &str,
    subject: &str,
    provider_id: &str,
    sealed: &[u8],
    valid_until: i64,
) {
    prune_refresh_cache();
    REFRESH_CACHE.insert(
        link_lock_key(issuer, subject),
        CachedRefresh {
            provider_id: provider_id.to_string(),
            refresh_fingerprint: refresh_fingerprint(sealed),
            valid_until,
        },
    );
}

/// Forget any cached refresh stamp for a link (unlink, provider change).
pub(crate) fn forget_link_cache(issuer: &str, subject: &str) {
    REFRESH_CACHE.remove(&link_lock_key(issuer, subject));
}

pub(super) fn forget_provider_refresh_cache(provider_id: &str) {
    REFRESH_CACHE.retain(|_, entry| entry.provider_id != provider_id);
}

/// Save a freshly linked account under the link's lock and clear any cached
/// provider token for that identity.
pub async fn save_oidc_link_locked(
    server_db: &ServerDb,
    link: OidcLink,
    now: i64,
) -> Result<(), String> {
    let key = link_lock_key(&link.issuer, &link.subject);
    let lock = link_lock(&link.issuer, &link.subject);
    let _guard = lock.lock().await;
    crate::db::server::with_server_db(server_db, move |c| {
        crate::db::server::save_oidc_link(c, &link, now)
    })
    .await?;
    REFRESH_CACHE.remove(&key);
    Ok(())
}

/// Accept an SSO invitation and save its link under the link's lock, clearing
/// any cached provider token for that identity after it is saved.
pub async fn accept_invitation_with_link_locked(
    server_db: &ServerDb,
    invitation_id: &str,
    token_hash: &str,
    link: OidcLink,
    now: i64,
) -> Result<crate::db::server::AcceptInvitation, String> {
    let key = link_lock_key(&link.issuer, &link.subject);
    let lock = link_lock(&link.issuer, &link.subject);
    let _guard = lock.lock().await;
    let outcome = crate::db::server::with_server_db(server_db, {
        let invitation_id = invitation_id.to_string();
        let token_hash = token_hash.to_string();
        move |c| {
            crate::db::server::accept_sso_invitation_with_link(c, &invitation_id, &token_hash, &link, now)
        }
    })
    .await?;
    if outcome == crate::db::server::AcceptInvitation::Accepted {
        REFRESH_CACHE.remove(&key);
    }
    Ok(outcome)
}

/// Record a completed OIDC sign-in on the link (and rotate the refresh token
/// when one was returned), under the link's lock. Returns false when the link
/// was removed meanwhile.
pub async fn record_link_login(
    server_db: &ServerDb,
    provider_id: &str,
    issuer: &str,
    subject: &str,
    sealed: Option<Vec<u8>>,
    now: i64,
) -> Result<bool, String> {
    let lock = link_lock(issuer, subject);
    let _guard = lock.lock().await;
    let updated = crate::db::server::with_server_db(server_db, {
        let provider_id = provider_id.to_string();
        let issuer = issuer.to_string();
        let subject = subject.to_string();
        move |c| crate::db::server::record_oidc_link_login(c, &provider_id, &issuer, &subject, sealed.as_deref(), now)
    })
    .await?;
    if updated {
        REFRESH_CACHE.remove(&link_lock_key(issuer, subject));
    }
    Ok(updated)
}

/// Store a refresh token returned by a sign-in (or any other writer) under
/// the link's lock, dropping any cached refresh stamp with it.
pub async fn store_link_refresh_token(
    server_db: &ServerDb,
    provider_id: &str,
    issuer: &str,
    subject: &str,
    sealed: Vec<u8>,
) -> Result<bool, String> {
    let lock = link_lock(issuer, subject);
    let _guard = lock.lock().await;
    let updated = crate::db::server::with_server_db(server_db, {
        let provider_id = provider_id.to_string();
        let issuer = issuer.to_string();
        let subject = subject.to_string();
        move |c| crate::db::server::update_oidc_link_refresh(c, &provider_id, &issuer, &subject, &sealed)
    })
    .await?;
    if updated {
        REFRESH_CACHE.remove(&link_lock_key(issuer, subject));
    }
    Ok(updated)
}

/// Whether a mailbox token request is a definitive authentication refusal or
/// a retryable connectivity/configuration failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailOAuthError {
    AuthRefused(String),
    Unavailable(String),
}

impl std::fmt::Display for MailOAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MailOAuthError::AuthRefused(m) | MailOAuthError::Unavailable(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for MailOAuthError {}

/// Where an SSO mailbox credential is about to connect. The token is only
/// minted for the configured bundled mail server.
#[derive(Debug, Clone, Copy)]
pub enum MailEndpoint<'a> {
    Imap { host: &'a str, port: u16, tls: bool },
    Smtp { host: &'a str, port: u16, tls: bool },
    Sieve { host: &'a str, port: u16 },
}

pub(super) fn endpoint_allowed(config: &AppConfig, endpoint: MailEndpoint<'_>) -> bool {
    match endpoint {
        MailEndpoint::Imap { host, port, tls } => config.is_configured_server(host, port, tls),
        MailEndpoint::Smtp { host, port, tls } => {
            let configured = config.smtp_host.as_deref().or(config.imap_host.as_deref());
            configured.is_some_and(|h| h.trim().eq_ignore_ascii_case(host.trim()))
                && port == config.smtp_port
                && tls == config.tls_enabled
        }
        MailEndpoint::Sieve { host, port } => {
            config.sieve_host.as_deref().is_some_and(|h| h.trim().eq_ignore_ascii_case(host.trim()))
                && port == config.sieve_port
        }
    }
}

pub(super) async fn resolve_mail_oauth_with(
    runtime: &Runtime,
    identity: &MailboxIdentity,
    requesting_login: &str,
    endpoint: MailEndpoint<'_>,
    session_ref: &str,
) -> Result<String, MailOAuthError> {
    if !mailbox_available(&runtime.config) {
        return Err(MailOAuthError::Unavailable("SSO mailbox sign-in is not configured on this server".to_string()));
    }
    if !endpoint_allowed(&runtime.config, endpoint) {
        return Err(MailOAuthError::Unavailable("SSO mailbox sign-in is only available on the configured mail server".to_string()));
    }
    let lock = link_lock(&identity.issuer, &identity.subject);
    let _guard = lock.lock().await;
    let link = crate::db::server::with_server_db(&runtime.server_db, {
        let provider_id = identity.provider.clone();
        let issuer = identity.issuer.clone();
        let subject = identity.subject.clone();
        move |c| crate::db::server::find_oidc_link_by_subject(c, &provider_id, &issuer, &subject)
    })
    .await
    .map_err(MailOAuthError::Unavailable)?
    .ok_or_else(|| MailOAuthError::AuthRefused("the SSO account is not linked".to_string()))?;
    if link.provider_id != identity.provider || link.issuer != identity.issuer || link.subject != identity.subject {
        return Err(MailOAuthError::AuthRefused("the SSO link does not match this session".to_string()));
    }
    if !link.login.eq_ignore_ascii_case(requesting_login.trim()) {
        return Err(MailOAuthError::AuthRefused("the SSO link does not belong to this mailbox login".to_string()));
    }
    // The link must still name the data directory this login resolves to
    // (LOGIN_CASE and moved directories included), as sign-in does.
    let resolved = crate::users::login_case::resolve(
        &runtime.config,
        &runtime.server_db,
        &link.login,
        crate::users::login_case::Scope::Configured,
    )
    .await
    .map_err(|e| MailOAuthError::Unavailable(format!("could not resolve the SSO account: {e}")))?;
    if link.user_hash != resolved.hash {
        return Err(MailOAuthError::AuthRefused("the SSO link does not match this mailbox account".to_string()));
    }
    let provider = provider_from_db(&runtime.server_db, &identity.provider)
        .await
        .map_err(MailOAuthError::Unavailable)?
        .ok_or_else(|| MailOAuthError::Unavailable("the SSO provider is not configured".to_string()))?;
    if !provider.enabled {
        return Err(MailOAuthError::AuthRefused("the SSO provider is disabled".to_string()));
    }
    if let Err(e) = check_link_account_active(&runtime.config, &runtime.server_db, &runtime.flags, &link).await {
        return Err(match e {
            LinkAccountError::Refused(message) => MailOAuthError::AuthRefused(message),
            LinkAccountError::Unavailable(message) => MailOAuthError::Unavailable(message),
        });
    }
    let Some(sealed_current) = link.refresh_sealed.as_deref() else {
        return Err(MailOAuthError::AuthRefused("the SSO link has no refresh token; link it again".to_string()));
    };
    if !cached_refresh(&link.issuer, &link.subject, &link.provider_id, sealed_current) {
        let refresh = open_refresh(sealed_current)
            .ok_or_else(|| MailOAuthError::AuthRefused("could not decrypt the SSO refresh token".to_string()))?;
        let refreshed = refresh_access_token(&provider, &refresh).await.map_err(|e| match e {
            RefreshError::AuthRefused(m) => MailOAuthError::AuthRefused(m),
            RefreshError::Transient(m) => MailOAuthError::Unavailable(m),
        })?;
        let mut sealed_for_cache = sealed_current.to_vec();
        if let Some(rotated) = refreshed.refresh_token {
            let sealed = seal_refresh(&rotated).ok_or_else(|| MailOAuthError::Unavailable("could not seal the rotated SSO refresh token".to_string()))?;
            let updated = crate::db::server::with_server_db(&runtime.server_db, {
                let provider_id = link.provider_id.clone();
                let issuer = link.issuer.clone();
                let subject = link.subject.clone();
                let old = sealed_current.to_vec();
                let sealed = sealed.clone();
                move |c| crate::db::server::update_oidc_link_refresh_if_current(c, &provider_id, &issuer, &subject, &old, &sealed)
            })
            .await
            .map_err(MailOAuthError::Unavailable)?;
            if !updated {
                return Err(MailOAuthError::Unavailable("the SSO link changed while refreshing the token".to_string()));
            }
            sealed_for_cache = sealed;
        }
        remember_refresh(
            &link.issuer,
            &link.subject,
            &link.provider_id,
            &sealed_for_cache,
            refresh_cache_expires_at(refreshed.expires_in),
        );
    }
    mint_mailbox_token(&link.login, &link.user_hash, &link.provider_id, &link.issuer, &link.subject, session_ref)
        .map_err(MailOAuthError::Unavailable)
}

/// Resolve an SSO session's mailbox credential to a fresh short-lived Rave
/// mailbox token for the bundled Dovecot. `Ok(None)` means an ordinary
/// password (connect with LOGIN as usual).
pub async fn mail_oauth_token(
    secret: &str,
    requesting_login: &str,
    endpoint: MailEndpoint<'_>,
) -> Result<Option<String>, MailOAuthError> {
    let Some(identity) = parse_mail_secret(secret) else { return Ok(None) };
    let Some(runtime) = RUNTIME.get() else {
        return Err(MailOAuthError::Unavailable("SSO mailbox sign-in is not configured on this server".to_string()));
    };
    let session_ref = session_marker_ref(secret);
    resolve_mail_oauth_with(runtime, &identity, requesting_login, endpoint, &session_ref).await.map(Some)
}
