//! Generic OpenID Connect SSO provider configuration, account linking and
//! sign-in.
//!
//! Rave is an OIDC client: discovery, authorization code + PKCE, nonce and
//! signed ID-token validation via the provider's JWKS. Administrators configure
//! providers in Settings → Security; signed-in users link an existing subject
//! to their Rave account, and only a linked subject can sign in. Sign-in never
//! creates an account.
//!
//! For a linked mailbox, Rave refreshes the provider token on every new
//! IMAP/SMTP connection and mints its own short-lived signed mailbox token for
//! the bundled Dovecot, which introspects it at the internal listener. Provider
//! access tokens never reach Dovecot.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{KeyInit as HmacKeyInit, Mac, SimpleHmac};
use rand::RngCore;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::calendar::http::{PolicyResolver, PrivateHosts};
use crate::config::AppConfig;
use crate::db::server::{OidcLink, OidcProviderRecord, ServerDb};
use crate::users::flags::UserFlags;

pub const STATE_TTL_SECS: i64 = 600;
pub const MAILBOX_TOKEN_TTL_SECS: i64 = 300;
const MAIL_OAUTH_PREFIX: &str = "oidc-session-v1:";
const MAILBOX_TOKEN_PREFIX: &str = "v1.";
const GOOGLE_ISSUER: &str = "https://accounts.google.com";
const DISCOVERY_CACHE_TTL_SECS: i64 = 3600;
const REFRESH_CACHE_MAX_SECS: i64 = 300;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Runtime provider configuration, with the client secret opened from the
/// server database.
#[derive(Clone)]
pub struct Provider {
    pub id: String,
    pub display_name: String,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    pub scopes: String,
    pub enabled: bool,
    /// Administrator-set: an SSO sign-in through this provider satisfies
    /// RAVE_ADMIN_REQUIRE_2FA without a local TOTP/passkey. Off by default.
    pub trusted_admin_two_step: bool,
}

/// One provider's discovery document.
#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    /// Whether the provider explicitly said `email_verified: true`.
    #[allow(dead_code)]
    pub email_verified: bool,
    /// The provider's `auth_time` claim, when present. Re-confirmation
    /// (administrator re-authentication) requires a fresh value.
    pub auth_time: Option<i64>,
    /// The ID token's `iat`: when the provider issued it. Re-confirmation
    /// falls back to it when the provider sends no `auth_time`.
    pub issued_at: Option<i64>,
}

pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<i64>,
    error: Option<String>,
    #[serde(rename = "error_description")]
    _error_description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OpenedState {
    pub purpose: String,
    pub provider: String,
    pub nonce: String,
    pub extra: String,
    pub issued_at: i64,
}

fn derive_key(master: &[u8; 32], label: &str) -> [u8; 32] {
    let mut mac = <SimpleHmac<Sha256> as HmacKeyInit>::new_from_slice(master)
        .expect("HMAC accepts any key length");
    mac.update(label.as_bytes());
    let out = mac.finalize().into_bytes();
    let mut key = [0u8; 32];
    key.copy_from_slice(&out);
    key
}

fn cipher_for(master: &[u8; 32], label: &str) -> Aes256Gcm {
    let key = derive_key(master, label);
    Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key))
}

/// Global OIDC state: per-purpose sealing keys, the mailbox-token signing key,
/// the HTTP client and the private-host policy.
struct Global {
    secret_cipher: Aes256Gcm,
    state_cipher: Aes256Gcm,
    refresh_cipher: Aes256Gcm,
    session_cipher: Aes256Gcm,
    http: reqwest::Client,
    policy: Arc<PrivateHosts>,
    mailbox_key: [u8; 32],
}

impl Global {
    #[cfg(test)]
    fn for_test(key: [u8; 32], policy: PrivateHosts, mailbox_key: [u8; 32], http: reqwest::Client) -> Self {
        Self {
            secret_cipher: cipher_for(&key, "oidc-client-secret"),
            state_cipher: cipher_for(&key, "oidc-state"),
            refresh_cipher: cipher_for(&key, "oidc-refresh-token"),
            session_cipher: cipher_for(&key, "oidc-session-marker"),
            http,
            policy: Arc::new(policy),
            mailbox_key,
        }
    }
}

static GLOBAL: OnceLock<Global> = OnceLock::new();
static MAILBOX_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Set false when the internal introspection listener could not bind: the
/// server keeps running, but SSO mailbox sign-in is not offered.
pub fn set_mailbox_ready(ready: bool) {
    MAILBOX_READY.store(ready, std::sync::atomic::Ordering::Relaxed);
}

pub fn mailbox_available(config: &AppConfig) -> bool {
    config.sso_mailbox_enabled() && MAILBOX_READY.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn private_hosts(config: &AppConfig) -> Result<PrivateHosts, String> {
    PrivateHosts::parse_for(&config.oidc_allowed_private_hosts, "OIDC_ALLOWED_PRIVATE_HOSTS")
}

/// What the mailbox path and the login callback need outside an HTTP request:
/// the configured mail server, the server database and the disabled flags.
struct Runtime {
    config: Arc<AppConfig>,
    server_db: Arc<ServerDb>,
    flags: Arc<UserFlags>,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn init(config: &crate::config::AppConfig) -> Result<(), String> {
    let key = crate::link_proxy::load_or_create_key_file(&config.data_dir, "oidc_signin.key")?;
    let key_bytes: [u8; 32] = key.try_into().map_err(|_| "OIDC sign-in key has the wrong size".to_string())?;
    let mailbox_key = crate::link_proxy::load_or_create_key_file(&config.data_dir, "oidc_mailbox.key")?;
    let mut mailbox_key_bytes = [0u8; 32];
    mailbox_key_bytes.copy_from_slice(&mailbox_key);
    let policy = Arc::new(private_hosts(config)?);
    if !policy.is_empty() {
        tracing::info!("SSO providers may be on the private hosts in OIDC_ALLOWED_PRIVATE_HOSTS");
    }
    // Provider URLs are entered by an administrator but the endpoints still
    // come from remote discovery: resolve through the SSRF guard and do not
    // follow redirects around the endpoint checks. The policy allows only the
    // private hosts explicitly listed in OIDC_ALLOWED_PRIVATE_HOSTS.
    let http = crate::net_guard::guarded_client()
        .dns_resolver(Arc::new(PolicyResolver::new(Arc::clone(&policy))))
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| format!("OIDC sign-in HTTP client: {e}"))?;
    let _ = GLOBAL.set(Global {
        secret_cipher: cipher_for(&key_bytes, "oidc-client-secret"),
        state_cipher: cipher_for(&key_bytes, "oidc-state"),
        refresh_cipher: cipher_for(&key_bytes, "oidc-refresh-token"),
        session_cipher: cipher_for(&key_bytes, "oidc-session-marker"),
        http,
        policy,
        mailbox_key: mailbox_key_bytes,
    });
    Ok(())
}

/// Wire the runtime state used by IMAP/SMTP mailbox connections.
pub fn init_runtime(config: Arc<AppConfig>, server_db: Arc<ServerDb>, flags: Arc<UserFlags>) {
    let _ = RUNTIME.set(Runtime { config, server_db, flags });
}

fn global() -> Option<&'static Global> {
    GLOBAL.get()
}

fn provider_from_record(record: &OidcProviderRecord, g: &Global) -> Result<Provider, String> {
    let secret = match &record.client_secret_sealed {
        Some(sealed) => Some(String::from_utf8(open_sealed(&g.secret_cipher, sealed).ok_or_else(|| "could not decrypt OIDC client secret".to_string())?).map_err(|_| "OIDC client secret is not UTF-8".to_string())?),
        None => None,
    };
    Ok(Provider {
        id: record.id.clone(),
        display_name: record.display_name.clone(),
        issuer: record.issuer.clone(),
        client_id: record.client_id.clone(),
        client_secret: secret,
        redirect_uri: record.redirect_uri.clone(),
        scopes: record.scopes.clone(),
        enabled: record.enabled,
        trusted_admin_two_step: record.trusted_admin_two_step,
    })
}

pub fn seal_refresh(token: &str) -> Option<Vec<u8>> {
    Some(seal_sealed(&global()?.refresh_cipher, token.as_bytes()))
}

pub fn open_refresh(sealed: &[u8]) -> Option<String> {
    String::from_utf8(open_sealed(&global()?.refresh_cipher, sealed)?).ok()
}

/// Seal a provider client secret for the server database.
pub fn seal_secret(secret: &str) -> Option<Vec<u8>> {
    Some(seal_sealed(&global()?.secret_cipher, secret.as_bytes()))
}

fn seal_sealed(cipher: &Aes256Gcm, plain: &[u8]) -> Vec<u8> {
    let mut nonce = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce);
    let mut out = nonce.to_vec();
    out.extend(cipher.encrypt(Nonce::from_slice(&nonce), plain).expect("AES-GCM encrypt"));
    out
}

fn open_sealed(cipher: &Aes256Gcm, sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < 12 {
        return None;
    }
    let (nonce, ct) = sealed.split_at(12);
    cipher.decrypt(Nonce::from_slice(nonce), ct).ok()
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// A configured provider for the web flow, read from the server database.
pub async fn provider_from_db(
    db: &crate::db::server::ServerDb,
    id: &str,
) -> Result<Option<Provider>, String> {
    let g = global().ok_or_else(|| "OIDC sign-in is not initialized".to_string())?;
    let record = crate::db::server::with_server_db(db, { let id = id.to_string(); move |c| crate::db::server::get_oidc_provider(c, &id) }).await?;
    match record {
        Some(r) => Ok(Some(provider_from_record(&r, g)?)),
        None => Ok(None),
    }
}

/// All configured providers, optionally only enabled ones, opened from the
/// server database. Used by the provider list and account-link status.
pub async fn providers_from_db(
    db: &crate::db::server::ServerDb,
    enabled_only: bool,
) -> Result<Vec<Provider>, String> {
    let g = global().ok_or_else(|| "OIDC sign-in is not initialized".to_string())?;
    let records = crate::db::server::with_server_db(db, crate::db::server::list_oidc_providers).await?;
    let mut out = Vec::new();
    for record in records {
        if enabled_only && !record.enabled {
            continue;
        }
        if let Ok(p) = provider_from_record(&record, g) {
            out.push(p);
        }
    }
    Ok(out)
}

/// Open and decode a sealed OAuth state value.
pub fn seal_state(nonce: &str, purpose: &str, provider: &str, extra: &str) -> Option<String> {
    let g = global()?;
    let issued_at = now();
    let exp = issued_at + STATE_TTL_SECS;
    let plain = format!("{purpose}|{provider}|{exp}|{issued_at}|{nonce}|{extra}");
    Some(URL_SAFE_NO_PAD.encode(seal_sealed(&g.state_cipher, plain.as_bytes())))
}

pub fn open_state(state: &str) -> Option<OpenedState> {
    let g = global()?;
    let raw = URL_SAFE_NO_PAD.decode(state).ok()?;
    let plain = String::from_utf8(open_sealed(&g.state_cipher, &raw)?).ok()?;
    let mut it = plain.splitn(6, '|');
    let purpose = it.next()?.to_string();
    let provider = it.next()?.to_string();
    let exp: i64 = it.next()?.parse().ok()?;
    let issued_at: i64 = it.next()?.parse().ok()?;
    let nonce = it.next()?.to_string();
    let extra = it.next()?.to_string();
    (exp >= now()).then_some(OpenedState { purpose, provider, nonce, extra, issued_at })
}

fn pkce_pair() -> (String, String) {
    use sha2::{Digest, Sha256};
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub fn new_flow() -> (String, String, String) {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    let nonce = URL_SAFE_NO_PAD.encode(bytes);
    let (verifier, challenge) = pkce_pair();
    (nonce, verifier, challenge)
}

mod mailbox;
mod tokens;

#[allow(unused_imports)]
pub use mailbox::{
    LinkAccountError, MailEndpoint, MailOAuthError, MailboxIdentity, MailboxToken, accept_invitation_with_link_locked,
    check_link_account_active, encode_mail_secret, mail_oauth_token, mail_provider, mint_mailbox_token,
    parse_mail_secret, record_link_login, save_oidc_link_locked, session_marker_ref, store_link_refresh_token,
    verify_mailbox_token,
};
pub(crate) use mailbox::forget_link_cache;
pub(crate) use tokens::invalidate_provider_cache;
#[allow(unused_imports)]
pub use tokens::{
    AuthUrlOptions, RefreshError, RefreshedToken, auth_url, auth_url_with, authenticate, discovery, exchange_code,
    refresh_access_token, revoke, sync_enabled_marker, valid_endpoint_url, valid_redirect_uri, validate_discovery_issuer,
};

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use super::mailbox::*;
    use super::tokens::*;
    use jsonwebtoken::Algorithm;
    use serde_json::Value;

    pub(crate) const TEST_PRIVATE_PEM: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC47Ztd9p/S+br3
QA+x+wOAhM8B0iRDGvrDf6O7RV7B3Y1hIgN4wdo+DfGnm9ECIgODrPbK1nbRzJIZ
qo/meZg0OiDleUTQlMXFO+F5T7Bhk8IB6wPSR85b0bg1DabjeCIDNLOLx6u264nH
YzmM820hiKT72xDC32TYwdouVvr6icyeT6y33+ZdbsgXxgeNbffUDvwMSNoqDNyv
Ha/bfrDMHPg0KD3ye52sd+mNRBfPrX8+SWZGmboJG+JeZo6PSqw3CM8TlgZ7Ro4v
HpKVVZLl5UOjE0lf9tCdSZAQ1fiRNt77FELPw6D96v9U7JWMpiYJYyApH6X1xqk3
0gdSkIyrAgMBAAECggEACKBEvAhSAjRV7UyWrtWnnyoSweH8gQjUI6Rjjcu5lM9x
1dMRWGOqe3SJDiltgWz2vwClbma8miKxufLDzZtkZyNC/5E9jYEzDHUzmkYGUzbi
ONaukfN5g7zvm8HsQ/YJmB6wNVf2AY1RGvTc7V85evP1xi28xWpIOPgp5jl2cZNB
biSxYBg5Zv+Jpxw8q72Z1Hezg4eOtqqX9yhpxXX3GkZ3Ha/wf0tm5AO25LyKpEXm
eXmSJbt+e2PBop64N8BaFvvP2i+EGxiHtZGXfAFZ54DHqnVp+9wKqSSWvus6rHGE
pjb7oK4K5hwDxMC1cyc77GMR+/W1L4MDkRP7ALFiIQKBgQD7fBt81wwOlkjnxzec
U8vKOv43EENyIEB6/Hm6jfHg6IxQ/h8b9jU00l/7LbIMhm8Zt594v+IkCfqxiHQs
c9Gn0RfMulBGCMuycMoWXYLu06v5e3K7KNnxSN2ZcmlkzjrKzwtrP/1sPNfw8S/D
BTT44R9vfTJCC3FIJE3XEXIFUQKBgQC8P5ZKG3sI1Q3fFog9gPWJn/i8rLYVB+4p
G99rzwmf4m3InIgSDgluAlKkZCPOwYkzFPAirVoyBKL9OBAgFDkimd6u8RD4QIQr
iqLHnqwLFho1CCImxU4RuiXL85eSMq5GRbDCJt9yoIGFveNTq9AMx+Cs/AK7fclw
eiN1nstjOwKBgDLKWfLYq8K2b3sALScRdXMefwE386c1BFDSdPNMf7FgxhYFfNr0
2sIUSvY7wF3vOLkE8Nw+RLnqmgsI+A2SRqGSBTB/4H6EgD9FsErcD/mUHoOAfyd1
lK66fKblCIwnapBTSIccoV4e2635yB+nCY/KR8MIkgHstbBQRLhO+axBAoGAAM9d
PDBmFSGlj6IvL+SQKelwTo+HsQt5sN+X1ITti6yTwFs8EqfQzpJf/KkZplga2Qds
CRop2zE96k0FdL3hiQ6UcLhE1GyipPVRwf4iy2Fq93NzgiszLMxaQUhpDI3/Rfoi
ypMUPxAFvqeUhNWmbYempdfnwxrFdSBxap4mTeUCgYEAj+X1v7YY8yDMGUpgINJ9
gQBHCoGrEJWH092toKcw+5eTTauOFCDJ9GByqllUAKAyfDvkQ9NADOG17LGapsHX
plWD/Vvg5OADumd6CCtkyYz6WLxy6cE8ujdGfp/eJrRmjO89ylBtqF1cyojxB96H
s9SBvrOqKtCVW3d3hzwMA44=
-----END PRIVATE KEY-----"#;
    pub(crate) const TEST_N: &str = "uO2bXfaf0vm690APsfsDgITPAdIkQxr6w3-ju0Vewd2NYSIDeMHaPg3xp5vRAiIDg6z2ytZ20cySGaqP5nmYNDog5XlE0JTFxTvheU-wYZPCAesD0kfOW9G4NQ2m43giAzSzi8ertuuJx2M5jPNtIYik-9sQwt9k2MHaLlb6-onMnk-st9_mXW7IF8YHjW331A78DEjaKgzcrx2v236wzBz4NCg98nudrHfpjUQXz61_PklmRpm6CRviXmaOj0qsNwjPE5YGe0aOLx6SlVWS5eVDoxNJX_bQnUmQENX4kTbe-xRCz8Og_er_VOyVjKYmCWMgKR-l9capN9IHUpCMqw";
    pub(crate) const TEST_E: &str = "AQAB";

    fn service_provider() -> Provider {
        Provider {
            id: "example".into(),
            display_name: "Example".into(),
            issuer: "https://id.example.com".into(),
            client_id: "id".into(),
            client_secret: Some("secret".into()),
            redirect_uri: "https://mail.example.com/api/auth/oidc/example/callback".into(),
            scopes: "openid email profile".into(),
            enabled: true,
            trusted_admin_two_step: false,
        }
    }

    fn test_global() -> Global {
        Global::for_test([7u8; 32], PrivateHosts::default(), [9u8; 32], reqwest::Client::new())
    }

    #[test]
    fn mail_secret_roundtrips_as_a_sealed_identity_reference() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::AppConfig::test_defaults();
        config.data_dir = dir.path().to_string_lossy().to_string();
        config.oidc_allowed_private_hosts = "127.0.0.1/32".into();
        init(&config).unwrap();
        let encoded = encode_mail_secret("example", "https://idp.example", "alice-sub").unwrap();
        let parsed = parse_mail_secret(&encoded).unwrap();
        assert_eq!((parsed.provider.as_str(), parsed.issuer.as_str(), parsed.subject.as_str()), ("example", "https://idp.example", "alice-sub"));
        assert!(!parsed.sid.is_empty(), "each sign-in gets its own session id");
        let other = encode_mail_secret("example", "https://idp.example", "alice-sub").unwrap();
        assert_ne!(parsed.sid, parse_mail_secret(&other).unwrap().sid);
        assert!(parse_mail_secret("ordinary-password").is_none());
        assert!(parse_mail_secret("oidc-session-v1:not-base64!").is_none());
        let mut tampered = encoded.into_bytes();
        let last = tampered.len() - 1;
        tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
        assert!(parse_mail_secret(std::str::from_utf8(&tampered).unwrap()).is_none());
    }

    #[test]
    fn mailbox_tokens_are_signed_expiring_and_tamper_evident() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::AppConfig::test_defaults();
        config.data_dir = dir.path().to_string_lossy().to_string();
        config.oidc_allowed_private_hosts = "127.0.0.1/32".into();
        init(&config).unwrap();
        let token = mint_mailbox_token("alice@example.com", "alice-hash", "example", "https://idp.example", "alice-sub", "session-ref").unwrap();
        let claims = verify_mailbox_token(&token).unwrap();
        assert_eq!((claims.login.as_str(), claims.provider.as_str(), claims.subject.as_str(), claims.session_ref.as_str()), ("alice@example.com", "example", "alice-sub", "session-ref"));
        let mut tampered = token.clone().into_bytes();
        let at = tampered.len() - 2;
        tampered[at] = if tampered[at] == b'A' { b'B' } else { b'A' };
        assert!(verify_mailbox_token(std::str::from_utf8(&tampered).unwrap()).is_err());
        let g = global().unwrap();
        let expired = MailboxToken {
            login: "alice@example.com".into(),
            user_hash: "alice-hash".into(),
            provider: "example".into(),
            issuer: "https://idp.example".into(),
            subject: "alice-sub".into(),
            session_ref: "session-ref".into(),
            exp: now() - 1,
        };
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&expired).unwrap());
        let signed = format!("{MAILBOX_TOKEN_PREFIX}{payload}");
        let sig = mailbox_mac(g, &signed).unwrap();
        let expired = format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig));
        assert!(verify_mailbox_token(&expired).is_err(), "expired mailbox tokens are refused");
    }

    #[test]
    fn per_purpose_keys_do_not_open_each_others_ciphertexts() {
        let g = test_global();
        let sealed = seal_sealed(&g.refresh_cipher, b"refresh-token");
        assert_eq!(open_sealed(&g.refresh_cipher, &sealed).as_deref(), Some(&b"refresh-token"[..]));
        assert!(open_sealed(&g.secret_cipher, &sealed).is_none());
        assert!(open_sealed(&g.state_cipher, &sealed).is_none());
        assert!(open_sealed(&g.session_cipher, &sealed).is_none());
        assert_ne!(derive_key(&[7u8; 32], "a"), derive_key(&[7u8; 32], "b"));
    }

    #[test]
    fn discovery_issuer_accepts_exact_and_microsoft_template() {
        assert!(validate_discovery_issuer("https://id.example.com/", "https://id.example.com").is_ok());
        assert!(validate_discovery_issuer("https://id.example.com", "https://other.example.com").is_err());
        let discovered = "https://login.microsoftonline.com/{tenantid}/v2.0";
        assert!(validate_discovery_issuer("https://login.microsoftonline.com/common/v2.0", discovered).is_ok());
        assert!(validate_discovery_issuer("https://login.microsoftonline.com/consumers/v2.0", discovered).is_ok());
    }

    #[test]
    fn issuer_matching_supports_tenant_template_and_google_alias() {
        let ms = "https://login.microsoftonline.com/{tenantid}/v2.0";
        assert!(issuer_matches(ms, "https://login.microsoftonline.com/tenant-a/v2.0", Some("tenant-a")));
        assert!(!issuer_matches(ms, "https://login.microsoftonline.com/tenant-a/v2.0", Some("tenant-b")));
        assert!(issuer_matches(GOOGLE_ISSUER, "accounts.google.com", None));
    }

    #[test]
    fn claims_require_audience_expiry_nonce_and_client_binding() {
        let now = 10_000;
        let claims: Value = serde_json::from_str(r#"{
            "iss":"https://id.example.com", "sub":"alice-sub", "aud":"id", "exp": 20000,
            "nonce":"n", "email":"alice@example.com", "email_verified": true, "auth_time": 9999
        }"#).unwrap();
        let (sub, iss, email, verified, times) = validate_claims(&claims, &ClaimRules { discovered_issuer: "https://id.example.com", client_id: "id", expected_nonce: Some("n"), now }).unwrap();
        assert_eq!((sub.as_str(), iss.as_str(), email.as_deref(), verified, times.auth_time, times.issued_at), ("alice-sub", "https://id.example.com", Some("alice@example.com"), true, Some(9999), None));
        assert!(validate_claims(&claims, &ClaimRules { discovered_issuer: "https://id.example.com", client_id: "id", expected_nonce: Some("other"), now }).is_err());
        assert!(validate_claims(&claims, &ClaimRules { discovered_issuer: "https://id.example.com", client_id: "other", expected_nonce: Some("n"), now }).is_err());
        let expired: Value = serde_json::from_str(r#"{"iss":"https://id.example.com","sub":"s","aud":"id","exp":1,"nonce":"n"}"#).unwrap();
        assert!(validate_claims(&expired, &ClaimRules { discovered_issuer: "https://id.example.com", client_id: "id", expected_nonce: Some("n"), now }).is_err());
        let missing_verified: Value = serde_json::from_str(r#"{"iss":"https://id.example.com","sub":"alice-sub","aud":"id","exp":20000,"nonce":"n","email":"alice@example.com"}"#).unwrap();
        let (_, _, _, verified, _) = validate_claims(&missing_verified, &ClaimRules { discovered_issuer: "https://id.example.com", client_id: "id", expected_nonce: Some("n"), now }).unwrap();
        assert!(!verified, "a missing email_verified claim is not verified");
    }

    #[test]
    fn endpoint_and_redirect_url_validation() {
        let public = PrivateHosts::default();
        assert!(valid_endpoint_url(&public, "https://id.example.com"));
        assert!(!valid_endpoint_url(&public, "http://127.0.0.1:8080"));
        assert!(!valid_endpoint_url(&public, "https://10.0.0.1"));
        assert!(!valid_endpoint_url(&public, "https://169.254.169.254"));
        assert!(!valid_endpoint_url(&public, "ftp://id.example.com"));
        assert!(!valid_endpoint_url(&public, "https://user:pass@id.example.com"));
        assert!(!valid_endpoint_url(&public, "https://id.example.com/?x=1"));
        let listed = PrivateHosts::parse_for("127.0.0.1/32,192.168.1.0/24,idp.internal:8443", "test").unwrap();
        assert!(valid_endpoint_url(&listed, "http://127.0.0.1:8080"));
        assert!(valid_endpoint_url(&listed, "https://idp.internal:8443"));
        assert!(!valid_endpoint_url(&listed, "https://idp.internal:9443"));
        assert!(valid_redirect_uri("https://mail.example.com/api/auth/oidc/example/callback"));
        assert!(valid_redirect_uri("http://192.168.1.10:3000/api/auth/oidc/example/callback"));
        assert!(!valid_redirect_uri("javascript:alert(1)"));
        assert!(!valid_redirect_uri("https://user:pass@mail.example.com/callback"));
    }

    #[test]
    fn authorize_url_has_pkce_nonce_and_prompt_overrides() {
        let discovery = Discovery {
            issuer: "https://accounts.google.com".into(),
            authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_endpoint: "https://oauth2.googleapis.com/token".into(),
            jwks_uri: "https://www.googleapis.com/oauth2/v3/certs".into(),
            userinfo_endpoint: None,
            revocation_endpoint: None,
        };
        let mut provider = service_provider();
        provider.id = "google".into();
        provider.issuer = GOOGLE_ISSUER.into();
        let url = auth_url(&provider, &discovery, "state", "nonce", "challenge", Some("alice@example.com"));
        for part in ["nonce=nonce", "state=state", "code_challenge=challenge", "access_type=offline", "login_hint=alice%40example.com", "scope=openid%20email"] {
            assert!(url.contains(part), "{url}");
        }
        let reauth = auth_url_with(&provider, &discovery, "state", "nonce", "challenge", AuthUrlOptions { hint: None, prompt: Some("login"), max_age: Some(0) });
        // Google has no prompt=login; it is asked for auth_time as a claim.
        assert!(reauth.contains("prompt=select_account") && reauth.contains("max_age=0") && reauth.contains("claims="), "{reauth}");
        assert!(!reauth.contains("prompt=login"));
        let other = service_provider();
        let reauth = auth_url_with(&other, &discovery, "state", "nonce", "challenge", AuthUrlOptions { hint: None, prompt: Some("login"), max_age: Some(0) });
        assert!(reauth.contains("prompt=login") && reauth.contains("max_age=0"), "{reauth}");
        assert!(!reauth.contains("select_account") && !reauth.contains("claims="), "{reauth}");
        let link = auth_url_with(&provider, &discovery, "state", "nonce", "challenge", AuthUrlOptions { hint: None, prompt: Some("select_account"), max_age: None });
        assert!(link.contains("prompt=select_account"), "{link}");
    }

    #[test]
    fn state_is_tamper_evident_and_expires() {
        let g = test_global();
        let plain = format!("login|example|{}|{}|nonce|", now() + 60, now());
        let sealed = URL_SAFE_NO_PAD.encode(seal_sealed(&g.state_cipher, plain.as_bytes()));
        let raw = URL_SAFE_NO_PAD.decode(&sealed).unwrap();
        assert!(open_sealed(&g.state_cipher, &raw).is_some());
        let mut tampered = raw.clone();
        tampered[0] ^= 1;
        assert!(open_sealed(&g.state_cipher, &tampered).is_none());
    }

    pub(crate) async fn test_mock_oidc(issuer: String) -> String {
        use axum::extract::State;
        use axum::routing::{get, post};
        use axum::{Json, Router};
        use std::sync::Arc;

        #[derive(Clone)]
        struct Mock {
            issuer: String,
            private_key: Arc<jsonwebtoken::EncodingKey>,
        }

        fn sign(state: &Mock, nonce: Option<&str>) -> String {
            let now = now();
            let mut claims = serde_json::json!({
                "iss": state.issuer,
                "sub": "alice-subject",
                "aud": "client-id",
                "exp": now + 3600,
                "iat": now,
                "auth_time": now,
                "email": "alice@example.com",
                "email_verified": true,
            });
            if let Some(n) = nonce {
                claims["nonce"] = serde_json::json!(n);
            }
            let mut header = jsonwebtoken::Header::new(Algorithm::RS256);
            header.kid = Some("test-key".into());
            jsonwebtoken::encode(&header, &claims, &state.private_key).unwrap()
        }

        async fn discovery(State(s): State<Mock>) -> Json<Value> {
            Json(serde_json::json!({
                "issuer": s.issuer,
                "authorization_endpoint": format!("{}/authorize", s.issuer),
                "token_endpoint": format!("{}/token", s.issuer),
                "jwks_uri": format!("{}/jwks", s.issuer),
                "userinfo_endpoint": format!("{}/userinfo", s.issuer),
                "revocation_endpoint": format!("{}/revoke", s.issuer),
            }))
        }

        async fn jwks() -> Json<Value> {
            Json(serde_json::json!({"keys": [{
                "kty": "RSA", "kid": "test-key", "use": "sig", "alg": "RS256",
                "n": TEST_N, "e": TEST_E
            }]}))
        }

        async fn token(State(s): State<Mock>, body: String) -> Json<Value> {
            let refresh = body.contains("grant_type=refresh_token");
            let nonce = if refresh { None } else { Some("nonce-test") };
            Json(serde_json::json!({
                "access_token": sign(&s, nonce),
                "id_token": if refresh { Value::Null } else { Value::String(sign(&s, nonce)) },
                "refresh_token": if refresh { "refresh-2" } else { "refresh-1" },
                "token_type": "Bearer",
                "expires_in": 3600
            }))
        }

        async fn userinfo() -> Json<Value> {
            Json(serde_json::json!({
                "sub": "alice-subject", "email": "alice@example.com", "email_verified": true
            }))
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let issuer = issuer.replace("LOCAL", &addr.to_string());
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(TEST_PRIVATE_PEM.as_bytes()).unwrap();
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            .with_state(Mock { issuer: issuer.clone(), private_key: Arc::new(key) });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        issuer
    }

    async fn test_mail_runtime() -> (Arc<AppConfig>, ServerDb, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let config: crate::config::AppConfig = figment::Figment::new()
            .merge(("data_dir", dir.path().to_string_lossy().to_string()))
            .merge(("oidc_allowed_private_hosts", "127.0.0.1/32"))
            .merge(("imap_host", "imap.example.com"))
            .merge(("imap_port", 993))
            .merge(("smtp_host", "smtp.example.com"))
            .merge(("smtp_port", 587))
            .merge(("sieve_host", "sieve.example.com"))
            .merge(("sieve_port", 4190))
            .merge(("tls_enabled", true))
            .merge(("sso_introspect_bind", "127.0.0.1:0"))
            .merge(("sso_introspect_secret_file", "/tmp/secret"))
            .extract()
            .unwrap();
        init(&config).unwrap();
        let issuer = test_mock_oidc("http://LOCAL".into()).await;
        (Arc::new(config), ServerDb::open_in_memory(), issuer, "example".into())
    }

    #[tokio::test]
    async fn mailbox_token_resolution_refreshes_and_persists_the_rotated_provider_token() {
        let (config, db, issuer, _) = test_mail_runtime().await;
        let provider = OidcProviderRecord {
            id: "example".into(),
            display_name: "Example".into(),
            issuer: issuer.clone(),
            client_id: "client-id".into(),
            client_secret_sealed: seal_secret("client-secret"),
            redirect_uri: "http://localhost/api/auth/oidc/example/callback".into(),
            scopes: "openid email profile offline_access".into(),
            enabled: true,
            trusted_admin_two_step: false,
            created_at: 1,
            updated_at: 1,
        };
        let login = "alice@example.com";
        let hash = crate::auth::user_data::hash_email(login);
        let link = OidcLink {
            provider_id: "example".into(),
            issuer: issuer.clone(),
            subject: "alice-subject".into(),
            user_hash: hash.clone(),
            login: login.into(),
            email: Some(login.into()),
            refresh_sealed: Some(seal_refresh("refresh-1").unwrap()),
            last_login_at: None,
        };
        crate::db::server::with_server_db(&db, move |c| crate::db::server::save_oidc_provider(c, &provider)).await.unwrap();
        crate::db::server::with_server_db(&db, move |c| crate::db::server::save_oidc_link(c, &link, 1)).await.unwrap();
        let runtime = Runtime { config: config.clone(), server_db: Arc::new(db), flags: Arc::new(UserFlags::default()) };
        let identity = MailboxIdentity { provider: "example".into(), issuer: issuer.clone(), subject: "alice-subject".into(), sid: "sid".into() };
        let endpoint = MailEndpoint::Imap { host: "imap.example.com", port: 993, tls: true };
        let minted = resolve_mail_oauth_with(&runtime, &identity, login, endpoint, "ref").await.unwrap();
        let claims = verify_mailbox_token(&minted).unwrap();
        assert_eq!((claims.login.as_str(), claims.user_hash.as_str(), claims.session_ref.as_str()), (login, hash.as_str(), "ref"));
        assert!(matches!(
            resolve_mail_oauth_with(&runtime, &identity, "bob@example.com", endpoint, "ref").await,
            Err(MailOAuthError::AuthRefused(_))
        ), "an SSO marker cannot open another mailbox login");
        assert!(matches!(
            resolve_mail_oauth_with(&runtime, &identity, login, MailEndpoint::Imap { host: "other.example.com", port: 993, tls: true }, "ref").await,
            Err(MailOAuthError::Unavailable(_))
        ), "tokens are only minted for the configured mail server");
        assert!(matches!(
            resolve_mail_oauth_with(&runtime, &identity, login, MailEndpoint::Smtp { host: "evil.example.com", port: 587, tls: true }, "ref").await,
            Err(MailOAuthError::Unavailable(_))
        ), "SMTP must also target the configured server");
        assert!(resolve_mail_oauth_with(&runtime, &identity, login, MailEndpoint::Smtp { host: "smtp.example.com", port: 587, tls: true }, "ref").await.is_ok());
        assert!(resolve_mail_oauth_with(&runtime, &identity, login, MailEndpoint::Sieve { host: "sieve.example.com", port: 4190 }, "ref").await.is_ok());
        let stored = crate::db::server::with_server_db(&runtime.server_db, {
            let issuer = issuer.clone();
            move |c| crate::db::server::find_oidc_link_by_subject(c, "example", &issuer, "alice-subject")
        }).await.unwrap().unwrap();
        assert_eq!(open_refresh(stored.refresh_sealed.as_deref().unwrap()).as_deref(), Some("refresh-2"));
        assert!(cached_refresh(&issuer, "alice-subject", "example", stored.refresh_sealed.as_deref().unwrap()));
        assert!(crate::auth::oidc::store_link_refresh_token(&runtime.server_db, "example", &issuer, "alice-subject", seal_refresh("refresh-3").unwrap()).await.unwrap());
        assert!(!cached_refresh(&issuer, "alice-subject", "example", stored.refresh_sealed.as_deref().unwrap()));
        let mut failing_config = (*config).clone();
        failing_config.user_directory_command = Some("/nonexistent/rave-user-directory-helper".into());
        let failing_runtime = Runtime {
            config: Arc::new(failing_config),
            server_db: Arc::clone(&runtime.server_db),
            flags: Arc::clone(&runtime.flags),
        };
        assert!(matches!(
            resolve_mail_oauth_with(&failing_runtime, &identity, login, endpoint, "ref").await,
            Err(MailOAuthError::Unavailable(_))
        ), "a failing user directory is a retryable unavailable error");
        runtime.flags.set_disabled(login, true);
        assert!(matches!(
            resolve_mail_oauth_with(&runtime, &identity, login, endpoint, "ref").await,
            Err(MailOAuthError::AuthRefused(_))
        ), "disabled accounts get no mailbox token");
    }

    #[tokio::test]
    async fn mailbox_token_compares_the_link_with_the_resolved_data_directory() {
        let (config, db, issuer, _) = test_mail_runtime().await;
        // LOGIN_CASE=lower: the link of a login spelled with capitals names
        // the lower-case data directory, which is the one the login resolves to.
        let mut lower = (*config).clone();
        lower.login_case = "lower".into();
        let provider = OidcProviderRecord {
            id: "example".into(),
            display_name: "Example".into(),
            issuer: issuer.clone(),
            client_id: "client-id".into(),
            client_secret_sealed: seal_secret("client-secret"),
            redirect_uri: "http://localhost/api/auth/oidc/example/callback".into(),
            scopes: "openid email profile offline_access".into(),
            enabled: true,
            trusted_admin_two_step: false,
            created_at: 1,
            updated_at: 1,
        };
        crate::db::server::with_server_db(&db, move |c| crate::db::server::save_oidc_provider(c, &provider)).await.unwrap();
        let link = OidcLink {
            provider_id: "example".into(),
            issuer: issuer.clone(),
            subject: "alice-subject".into(),
            user_hash: crate::auth::user_data::hash_email("alice@example.com"),
            login: "Alice@example.com".into(),
            email: None,
            refresh_sealed: Some(seal_refresh("refresh-1").unwrap()),
            last_login_at: None,
        };
        crate::db::server::with_server_db(&db, { let link = link.clone(); move |c| crate::db::server::save_oidc_link(c, &link, 1) }).await.unwrap();
        let runtime = Runtime { config: Arc::new(lower), server_db: Arc::new(db), flags: Arc::new(UserFlags::default()) };
        let identity = MailboxIdentity { provider: "example".into(), issuer: issuer.clone(), subject: "alice-subject".into(), sid: "sid".into() };
        let endpoint = MailEndpoint::Imap { host: "imap.example.com", port: 993, tls: true };
        let minted = resolve_mail_oauth_with(&runtime, &identity, "Alice@example.com", endpoint, "ref").await.unwrap();
        assert_eq!(verify_mailbox_token(&minted).unwrap().user_hash, link.user_hash);

        // A link naming another data directory is refused.
        let other = OidcLink { user_hash: "someone-elses-directory".into(), ..link };
        crate::db::server::with_server_db(&runtime.server_db, move |c| {
            crate::db::server::delete_oidc_link(c, &crate::auth::user_data::hash_email("alice@example.com"), "example")?;
            crate::db::server::save_oidc_link(c, &other, 2)
        })
        .await
        .unwrap();
        assert!(matches!(
            resolve_mail_oauth_with(&runtime, &identity, "Alice@example.com", endpoint, "ref").await,
            Err(MailOAuthError::AuthRefused(_))
        ));
    }

    #[tokio::test]
    async fn generic_oidc_flow_validates_tokens_and_providers() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::AppConfig::test_defaults();
        config.data_dir = dir.path().to_string_lossy().to_string();
        config.oidc_allowed_private_hosts = "127.0.0.1/32".into();
        init(&config).unwrap();
        let issuer = test_mock_oidc("http://LOCAL".to_string()).await;
        let provider = Provider {
            id: "example".into(),
            display_name: "Example".into(),
            issuer: issuer.clone(),
            client_id: "client-id".into(),
            client_secret: Some("client-secret".into()),
            redirect_uri: "http://localhost/api/auth/oidc/example/callback".into(),
            scopes: "openid email profile".into(),
            enabled: true,
            trusted_admin_two_step: false,
        };
        let discovery = discovery(&provider).await.unwrap();
        assert_eq!(discovery.issuer, issuer);
        let tokens = exchange_code(&provider, &discovery, "code", "verifier").await.unwrap();
        let identity = authenticate(&provider, &discovery, &tokens, "nonce-test").await.unwrap();
        assert_eq!((identity.subject.as_str(), identity.email.as_deref()), ("alice-subject", Some("alice@example.com")));
        assert!(identity.auth_time.is_some());
        assert!(authenticate(&provider, &discovery, &tokens, "wrong-nonce").await.is_err());
        let refreshed = refresh_access_token(&provider, "refresh-1").await.unwrap();
        assert_eq!(refreshed.refresh_token.as_deref(), Some("refresh-2"));
        assert_eq!(refreshed.expires_in, Some(3600));

        let db = crate::db::server::ServerDb::open_in_memory();
        let record = OidcProviderRecord {
            id: "example".into(),
            display_name: "Example".into(),
            issuer: issuer.clone(),
            client_id: "client-id".into(),
            client_secret_sealed: seal_secret("client-secret"),
            redirect_uri: provider.redirect_uri.clone(),
            scopes: provider.scopes.clone(),
            enabled: true,
            trusted_admin_two_step: false,
            created_at: 1,
            updated_at: 1,
        };
        crate::db::server::with_server_db(&db, { let record = record.clone(); move |c| crate::db::server::save_oidc_provider(c, &record) }).await.unwrap();
        let disabled = OidcProviderRecord { id: "disabled".into(), display_name: "Disabled".into(), enabled: false, ..record };
        crate::db::server::with_server_db(&db, move |c| crate::db::server::save_oidc_provider(c, &disabled)).await.unwrap();
        let enabled = providers_from_db(&db, true).await.unwrap();
        assert_eq!(enabled.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["example"], "disabled providers are not offered");
        assert_eq!(providers_from_db(&db, false).await.unwrap().len(), 2);
        let fetched = provider_from_db(&db, "example").await.unwrap().unwrap();
        assert_eq!((fetched.id.as_str(), fetched.enabled), ("example", true));
    }

    #[tokio::test]
    async fn losing_a_refresh_race_does_not_overwrite_the_newer_token() {
        let db = ServerDb::open_in_memory();
        let link = OidcLink {
            provider_id: "example".into(),
            issuer: "https://idp.example".into(),
            subject: "alice-sub".into(),
            user_hash: "alice-hash".into(),
            login: "alice@example.com".into(),
            email: Some("alice@example.com".into()),
            refresh_sealed: Some(seal_refresh("refresh-1").unwrap()),
            last_login_at: None,
        };
        let old = link.refresh_sealed.clone().unwrap();
        crate::db::server::with_server_db(&db, move |c| crate::db::server::save_oidc_link(c, &link, 1)).await.unwrap();
        let rotated = seal_refresh("refresh-2").unwrap();
        let old_for_update = old.clone();
        assert!(crate::db::server::with_server_db(&db, move |c| crate::db::server::update_oidc_link_refresh_if_current(
            c, "example", "https://idp.example", "alice-sub", &old_for_update, &rotated
        )).await.unwrap());
        // Another writer that still holds the old ciphertext loses the compare-and-swap.
        let stale = seal_refresh("refresh-3").unwrap();
        assert!(!crate::db::server::with_server_db(&db, move |c| crate::db::server::update_oidc_link_refresh_if_current(
            c, "example", "https://idp.example", "alice-sub", &old, &stale
        )).await.unwrap());
        let stored = crate::db::server::with_server_db(&db, |c| crate::db::server::find_oidc_link_by_subject(c, "example", "https://idp.example", "alice-sub")).await.unwrap().unwrap();
        assert_eq!(open_refresh(stored.refresh_sealed.as_deref().unwrap()).as_deref(), Some("refresh-2"));
    }

    #[tokio::test]
    async fn refresh_invalid_grant_is_auth_refusal_and_outage_is_transient() {
        use axum::routing::{get, post};
        use axum::{Json, Router};
        #[derive(Clone)]
        struct S { issuer: String, mode: &'static str }
        // Build a provider whose discovery is cached from a mock that fails the
        // token endpoint with invalid_grant; HTTP/network failures use an
        // unreachable endpoint after caching discovery.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let issuer = format!("http://{addr}");
        let state = S { issuer: issuer.clone(), mode: "invalid_grant" };
        async fn discovery(axum::extract::State(s): axum::extract::State<S>) -> Json<Value> {
            Json(serde_json::json!({
                "issuer": s.issuer,
                "authorization_endpoint": format!("{}/authorize", s.issuer),
                "token_endpoint": format!("{}/token", s.issuer),
                "jwks_uri": format!("{}/jwks", s.issuer),
            }))
        }
        async fn token(axum::extract::State(s): axum::extract::State<S>) -> (axum::http::StatusCode, Json<Value>) {
            let status = if s.mode == "invalid_grant" { axum::http::StatusCode::BAD_REQUEST } else { axum::http::StatusCode::INTERNAL_SERVER_ERROR };
            (status, Json(serde_json::json!({ "error": s.mode })))
        }
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/token", post(token))
            .with_state(state);
        tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::AppConfig::test_defaults();
        config.data_dir = dir.path().to_string_lossy().to_string();
        config.oidc_allowed_private_hosts = "127.0.0.1/32".into();
        init(&config).unwrap();
        let provider = Provider {
            id: "refresh-test".into(),
            display_name: "Test".into(),
            issuer,
            client_id: "id".into(),
            client_secret: None,
            redirect_uri: "http://localhost/callback".into(),
            scopes: "openid".into(),
            enabled: true,
            trusted_admin_two_step: false,
        };
        assert!(matches!(refresh_access_token(&provider, "r").await, Err(RefreshError::AuthRefused(_))));
        // A transport failure is transient, not an authentication refusal.
        let mut unreachable = provider;
        unreachable.id = "refresh-test-unreachable".into();
        invalidate_provider_cache(&unreachable.id);
        DISCOVERY_CACHE.insert(unreachable.id.clone(), CachedDiscovery {
            issuer: unreachable.issuer.clone(),
            discovery: Discovery {
                issuer: unreachable.issuer.clone(),
                authorization_endpoint: "http://127.0.0.1:1/authorize".into(),
                token_endpoint: "http://127.0.0.1:1/token".into(),
                jwks_uri: "http://127.0.0.1:1/jwks".into(),
                userinfo_endpoint: None,
                revocation_endpoint: None,
            },
            expires_at: now() + 60,
        });
        assert!(matches!(refresh_access_token(&unreachable, "r").await, Err(RefreshError::Transient(_))));
    }
}
