use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::extract::{Path, Query};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};

use crate::auth::session::SessionState;
use crate::config::AppConfig;
use crate::db;
use crate::error::AppError;

// ---------------------------------------------------------------------------
// WKD-specific HTTP client: no redirects, short timeout, private-IP filter
// ---------------------------------------------------------------------------

static WKD_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn wkd_client() -> &'static reqwest::Client {
    WKD_CLIENT.get_or_init(|| {
        crate::net_guard::guarded_client()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("WKD HTTP client should build")
    })
}

fn invalid_wkd_domain() -> AppError {
    AppError::BadRequest("Invalid email domain".to_string())
}

/// Validate the format of a WKD target domain before making any request and
/// return its ASCII (punycode) form. Internationalised names are converted
/// first, so IDNs still work; only plain DNS hostnames are allowed after that:
/// IP literals (including numeric IPv4 spellings the URL parser would
/// normalise), single-label hosts such as `localhost`, trailing dots, ports
/// and userinfo bypass or confuse the SSRF protections, so they are refused.
/// The resolver handles the remaining hostname-based SSRF checks.
fn validate_wkd_domain(domain: &str) -> Result<String, AppError> {
    let ascii = match url::Host::parse(domain) {
        Ok(url::Host::Domain(domain)) => domain,
        _ => return Err(invalid_wkd_domain()),
    };
    if ascii.is_empty() || ascii.len() > 253 || !ascii.is_ascii() || !ascii.contains('.') {
        return Err(invalid_wkd_domain());
    }
    for label in ascii.split('.') {
        if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
            return Err(invalid_wkd_domain());
        }
        if !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(invalid_wkd_domain());
        }
    }
    Ok(ascii)
}

/// The advanced and direct WKD lookup URLs for a validated `domain`. Built
/// through `Url::parse` so the host is exactly the validated domain (or
/// `openpgpkey.` below it) and the local part is percent-encoded in the query.
fn wkd_urls(domain: &str, local: &str, hash: &str) -> Result<(url::Url, url::Url), AppError> {
    let domain = validate_wkd_domain(domain)?;
    let build = |host: &str, path: &str| -> Result<url::Url, AppError> {
        let mut url = url::Url::parse(&format!("https://{host}/{path}")).map_err(|_| invalid_wkd_domain())?;
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !matches!(url.host(), Some(url::Host::Domain(_)))
        {
            return Err(invalid_wkd_domain());
        }
        url.query_pairs_mut().append_pair("l", local);
        Ok(url)
    };
    let advanced = build(
        &format!("openpgpkey.{domain}"),
        &format!(".well-known/openpgpkey/{domain}/hu/{hash}"),
    )?;
    let direct = build(&domain, &format!(".well-known/openpgpkey/hu/{hash}"))?;
    Ok((advanced, direct))
}

/// The body of `resp`, or None when it is larger than `max` bytes or breaks
/// off. Read chunk by chunk so a chunked answer without Content-Length cannot
/// get past the cap (`resp.bytes()` would buffer all of it).
async fn read_capped(mut resp: reqwest::Response, max: usize) -> Option<Vec<u8>> {
    if resp.content_length().is_some_and(|l| l > max as u64) {
        return None;
    }
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                bytes.extend_from_slice(&chunk);
                if bytes.len() > max {
                    return None;
                }
            }
            Ok(None) => return Some(bytes),
            Err(_) => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// Request / response types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct StoreKeyRequest {
    pub id: String,
    pub fingerprint: String,
    pub public_key: String,
    pub private_key_enc: String,
    pub identity_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct AssignIdentityRequest {
    pub identity_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct WkdQuery {
    pub email: String,
}

#[derive(Debug, Serialize)]
pub struct WkdResponse {
    pub found: bool,
    pub public_key: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct KeyServerResponse {
    pub found: bool,
    pub public_key: Option<String>,
    /// The key server it came from (`keys.openpgp.org`), when found.
    pub source: Option<&'static str>,
}

// ---------------------------------------------------------------------------
// Z-base-32 encoding for WKD
// ---------------------------------------------------------------------------

const ZBASE32_ALPHABET: &[u8] = b"ybndrfg8ejkmcpqxot1uwisza345h769";

fn zbase32_encode(data: &[u8]) -> String {
    let mut result = String::new();
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;

    for &byte in data {
        buffer = (buffer << 8) | u32::from(byte);
        bits_left += 8;
        while bits_left >= 5 {
            bits_left -= 5;
            let idx = ((buffer >> bits_left) & 0x1f) as usize;
            result.push(ZBASE32_ALPHABET[idx] as char);
        }
    }

    if bits_left > 0 {
        let idx = ((buffer << (5 - bits_left)) & 0x1f) as usize;
        result.push(ZBASE32_ALPHABET[idx] as char);
    }

    result
}

/// Compute the WKD SHA-1 + Z-base-32 hash of a local-part string.
fn wkd_hash(local: &str) -> String {
    use sha1::{Sha1, Digest};
    let mut hasher = Sha1::new();
    hasher.update(local.to_lowercase().as_bytes());
    let hash = hasher.finalize();
    zbase32_encode(&hash)
}

// ---------------------------------------------------------------------------
// Route handlers
// ---------------------------------------------------------------------------

fn require_pgp(config: &AppConfig) -> Result<(), AppError> {
    if !config.pgp_enabled {
        Err(AppError::NotFound("PGP is not enabled on this server".to_string()))
    } else {
        Ok(())
    }
}

/// `GET /pgp/keys` — list all stored key summaries.
pub async fn list_keys(
    Extension(session): Extension<SessionState>,
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    require_pgp(&config)?;
    let keys = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |conn| {
        db::pgp::list_keys(conn)
    })
    .await
    .map_err(AppError::InternalError)?;
    Ok(Json(serde_json::json!({ "keys": keys })).into_response())
}

/// `POST /pgp/keys` — store a new key.
pub async fn store_key(
    Extension(session): Extension<SessionState>,
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Json(req): Json<StoreKeyRequest>,
) -> Result<Response, AppError> {
    require_pgp(&config)?;
    if req.id.trim().is_empty() || req.fingerprint.trim().is_empty() {
        return Err(AppError::BadRequest("id and fingerprint are required".to_string()));
    }

    let key = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        db::pgp::upsert_key(
            conn,
            &req.id,
            req.identity_id,
            &req.fingerprint,
            &req.public_key,
            &req.private_key_enc,
        )?;

        db::pgp::get_key(conn, &req.id)?
            .ok_or_else(|| "Failed to read back stored key".to_string())
    })
    .await
    .map_err(AppError::InternalError)?;

    Ok((axum::http::StatusCode::CREATED, Json(key)).into_response())
}

/// `GET /pgp/keys/:id` — get full key record including private key.
pub async fn get_key(
    Extension(session): Extension<SessionState>,
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    require_pgp(&config)?;
    let key = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        db::pgp::get_key(conn, &id)
    })
    .await
    .map_err(AppError::InternalError)?;

    match key {
        Some(key) => Ok(Json(key).into_response()),
        None => Err(AppError::NotFound("PGP key not found".to_string())),
    }
}

/// `DELETE /pgp/keys/:id` — delete a key.
pub async fn delete_key(
    Extension(session): Extension<SessionState>,
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    require_pgp(&config)?;
    let deleted = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        db::pgp::delete_key(conn, &id)
    })
    .await
    .map_err(AppError::InternalError)?;

    if deleted {
        Ok(Json(serde_json::json!({ "status": "deleted" })).into_response())
    } else {
        Err(AppError::NotFound("PGP key not found".to_string()))
    }
}

/// `PUT /pgp/keys/:id/identity` — assign or unassign an identity to a key.
pub async fn assign_identity(
    Extension(session): Extension<SessionState>,
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Path(id): Path<String>,
    Json(req): Json<AssignIdentityRequest>,
) -> Result<Response, AppError> {
    require_pgp(&config)?;
    let updated = db::pool::with_user_db(&db_pool_manager, &session.user_hash, move |conn| {
        db::pgp::assign_identity(conn, &id, req.identity_id)
    })
    .await
    .map_err(AppError::InternalError)?;

    if updated {
        Ok(Json(serde_json::json!({ "status": "updated" })).into_response())
    } else {
        Err(AppError::NotFound("PGP key not found".to_string()))
    }
}

/// `GET /pgp/wkd?email=foo@example.com` — proxy WKD key discovery.
///
/// Attempts the advanced WKD method first, then falls back to direct.
/// Returns the armored key text or base64-encoded binary key data.
pub async fn wkd_lookup(
    Extension(config): Extension<Arc<AppConfig>>,
    Query(params): Query<WkdQuery>,
) -> Result<Response, AppError> {
    require_pgp(&config)?;
    let email = params.email.trim().to_lowercase();

    let (local, domain) = email
        .split_once('@')
        .ok_or_else(|| AppError::BadRequest("Invalid email address".to_string()))?;

    if local.is_empty() || domain.is_empty() {
        return Err(AppError::BadRequest("Invalid email address".to_string()));
    }

    let hash = wkd_hash(local);
    // Advanced WKD method first (openpgpkey subdomain), then direct (main domain).
    let (advanced_url, direct_url) = wkd_urls(domain, local, &hash)?;
    let client = wkd_client();

    // A PGP public key is a few KB; cap at 64 KB to prevent memory exhaustion
    // from an attacker-controlled WKD server streaming an unbounded response.
    const MAX_BYTES: usize = 64 * 1024;

    for url in [&advanced_url, &direct_url] {
        match client.get(url.clone()).send().await {
            Ok(resp) if resp.status().is_success() => {
                let Some(bytes) = read_capped(resp, MAX_BYTES).await else { continue };

                let key_str = if bytes.starts_with(b"-----BEGIN PGP") {
                    String::from_utf8_lossy(&bytes).into_owned()
                } else {
                    use base64::Engine;
                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                };

                return Ok(Json(WkdResponse {
                    found: true,
                    public_key: Some(key_str),
                })
                .into_response());
            }
            _ => continue,
        }
    }

    Ok(Json(WkdResponse {
        found: false,
        public_key: None,
    })
    .into_response())
}

/// `GET /pgp/keyserver?email=foo@example.com` — ask the public key servers
/// in `PGP_KEYSERVERS`, in order, for the address's key (the web asks after
/// WKD found none). Returns the first armored key and the server it came
/// from; `found: false` when none has one, none is configured, or one could
/// not be asked. The browser checks that the key carries the address before
/// using it.
///
/// Only for a user with PGP keys of their own: one without never signs or
/// encrypts, and checking signatures on mail they read is not worth telling
/// a key server who writes to them (WKD, the sender's own domain, is still
/// asked). Answers are cached for everyone ([`crate::pgp_keyserver::cache`]).
pub async fn keyserver_lookup(
    Extension(session): Extension<SessionState>,
    Extension(config): Extension<Arc<AppConfig>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
    Query(params): Query<WkdQuery>,
) -> Result<Response, AppError> {
    use crate::pgp_keyserver::{cache, Lookup};
    require_pgp(&config)?;
    let email = params.email.trim().to_lowercase();
    if !crate::pgp_keyserver::valid_email(&email) {
        return Err(AppError::BadRequest("Invalid email address".to_string()));
    }
    let not_found = || Json(KeyServerResponse { found: false, public_key: None, source: None }).into_response();
    let servers = config.pgp_keyservers();
    if servers.is_empty() {
        return Ok(not_found());
    }
    let has_keys = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |conn| {
        db::pgp::list_keys(conn).map(|keys| !keys.is_empty())
    })
    .await
    .map_err(AppError::InternalError)?;
    if !has_keys {
        return Ok(not_found());
    }

    let lookup = match cache().get(&email, std::time::Instant::now()) {
        Some(lookup) => lookup,
        None => {
            let lookup = ask_key_servers(&servers, &email).await;
            cache().put(&email, &lookup, std::time::Instant::now());
            lookup
        }
    };
    Ok(match lookup {
        Lookup::Found { key, source } => {
            Json(KeyServerResponse { found: true, public_key: Some(key), source: Some(source) }).into_response()
        }
        Lookup::NoKey | Lookup::Unknown => not_found(),
    })
}

/// Each server in turn, until one has the key. A 404 (or an answer without
/// a key) is "no key"; anything else that is not a key (429, 5xx, a
/// timeout, an answer too large) leaves it unknown.
async fn ask_key_servers(servers: &[crate::pgp_keyserver::KeyServer], email: &str) -> crate::pgp_keyserver::Lookup {
    use crate::pgp_keyserver::{Answer, Lookup};
    // A key with its signatures is a few KB; leave room for a JSON wrapper
    // and a few user IDs, no more.
    const MAX_BYTES: usize = 256 * 1024;
    let client = wkd_client();
    let mut answers = Vec::new();
    for &server in servers {
        let url = server.lookup_url(email);
        let answer = match client.get(url).header("Accept", "application/pgp-keys, application/json").send().await {
            Ok(resp) if resp.status().is_success() => match read_capped(resp, MAX_BYTES).await {
                Some(body) => server.armored_key(&body).map_or(Answer::NoKey, |key| Answer::Key(key, server.name())),
                None => Answer::Failed,
            },
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => Answer::NoKey,
            Ok(resp) => {
                tracing::debug!(server = server.name(), status = resp.status().as_u16(), "key server lookup failed");
                Answer::Failed
            }
            Err(e) => {
                tracing::debug!(server = server.name(), error = %e, "key server lookup failed");
                Answer::Failed
            }
        };
        let found = matches!(answer, Answer::Key(..));
        answers.push(answer);
        if found {
            break;
        }
    }
    Lookup::combine(answers)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------


/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::{get, put};

    Routes::new()
        .route("/pgp/keys", get(list_keys).post(store_key))
        .route("/pgp/keys/{id}", get(get_key).delete(delete_key))
        .route("/pgp/keys/{id}/identity", put(assign_identity))
        .route("/pgp/wkd", get(wkd_lookup))
        .demo_hidden()
        .route("/pgp/keyserver", get(keyserver_lookup))
        .demo_hidden()
        .authed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net_guard::is_non_public_ip;

    // Each z-base-32 character encodes 5 bits. 5 bytes = 40 bits = 8 chars exactly.
    // All-zero bytes → index 0 in alphabet → 'y' repeated.
    #[test]
    fn test_zbase32_all_zeros_five_bytes() {
        assert_eq!(zbase32_encode(&[0x00; 5]), "yyyyyyyy");
    }

    // All-one bytes → every 5-bit group is 11111 = 31 → index 31 → '9'.
    #[test]
    fn test_zbase32_all_ones_five_bytes() {
        assert_eq!(zbase32_encode(&[0xff; 5]), "99999999");
    }

    // Input crafted so every 5-bit group = 00001 = 1 → 'b'.
    // 0x08 0x42 0x10 0x84 0x21 = 00001000 01000010 00010000 10000100 00100001
    // Grouped: 00001 00001 00001 00001 00001 00001 00001 00001
    #[test]
    fn test_zbase32_every_group_is_one() {
        assert_eq!(zbase32_encode(&[0x08, 0x42, 0x10, 0x84, 0x21]), "bbbbbbbb");
    }

    // 20-byte input (SHA-1 output length) produces exactly 32 characters.
    #[test]
    fn test_zbase32_twenty_bytes_gives_32_chars() {
        let encoded = zbase32_encode(&[0xAB; 20]);
        assert_eq!(encoded.len(), 32);
        assert!(encoded.chars().all(|c| ZBASE32_ALPHABET.contains(&(c as u8))));
    }

    #[test]
    fn test_is_non_public_ip_loopback() {
        assert!(is_non_public_ip("127.0.0.1".parse().unwrap()));
        assert!(is_non_public_ip("::1".parse().unwrap()));
    }

    #[test]
    fn test_is_non_public_ip_private() {
        assert!(is_non_public_ip("10.0.0.1".parse().unwrap()));
        assert!(is_non_public_ip("172.16.0.1".parse().unwrap()));
        assert!(is_non_public_ip("192.168.1.1".parse().unwrap()));
    }

    #[test]
    fn test_is_non_public_ip_link_local() {
        assert!(is_non_public_ip("169.254.169.254".parse().unwrap())); // cloud metadata
        assert!(is_non_public_ip("fe80::1".parse().unwrap()));
    }

    #[test]
    fn test_is_non_public_ip_ipv4_mapped() {
        // ::ffff:127.0.0.1 should be treated as loopback
        assert!(is_non_public_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(is_non_public_ip("::ffff:192.168.0.1".parse().unwrap()));
    }

    #[test]
    fn test_is_non_public_ip_ula() {
        assert!(is_non_public_ip("fc00::1".parse().unwrap()));
        assert!(is_non_public_ip("fd00::1".parse().unwrap()));
    }

    #[test]
    fn test_is_non_public_ip_public_is_allowed() {
        assert!(!is_non_public_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_non_public_ip("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn test_wkd_hash_is_lowercase() {
        // wkd_hash lowercases the local part before hashing.
        let h1 = wkd_hash("Joe.Doe");
        let h2 = wkd_hash("joe.doe");
        assert_eq!(h1, h2);
    }

    #[test]
    fn test_wkd_hash_length() {
        let h = wkd_hash("user");
        assert_eq!(h.len(), 32);
    }

    #[test]
    fn wkd_domain_accepts_plain_hostnames() {
        assert_eq!(validate_wkd_domain("example.com").unwrap(), "example.com");
        assert_eq!(validate_wkd_domain("mail.example.org").unwrap(), "mail.example.org");
        assert_eq!(validate_wkd_domain("a-b.example.com").unwrap(), "a-b.example.com");
    }

    #[test]
    fn wkd_domain_punycodes_internationalised_hostnames() {
        assert_eq!(validate_wkd_domain("müller.example").unwrap(), "xn--mller-kva.example");
        let (advanced, direct) = wkd_urls("Müller.Example", "a&b", "hash").unwrap();
        assert_eq!(advanced.host_str(), Some("openpgpkey.xn--mller-kva.example"));
        assert_eq!(direct.host_str(), Some("xn--mller-kva.example"));
        assert!(advanced.as_str().contains("/.well-known/openpgpkey/xn--mller-kva.example/hu/hash"));
    }

    #[test]
    fn wkd_domain_rejects_ip_literals_in_every_spelling() {
        for d in [
            "127.0.0.1",
            "127.1",
            "0x7f000001",
            "2130706433",
            "0177.0.0.1",
            "::1",
            "[::1]",
        ] {
            assert!(validate_wkd_domain(d).is_err(), "{d} must be rejected");
        }
    }

    #[test]
    fn wkd_domain_rejects_url_syntax_and_bad_hostnames() {
        for d in [
            "",
            "example.com:443",
            "example.com/path",
            "example.com?x=1",
            "example.com#frag",
            "alice@example.com",
            "example.com.",
            ".example.com",
            "example..com",
            "-example.com",
            "example-.com",
            "localhost",
            "exa mple.com",
            "example.com\\@evil.test",
        ] {
            assert!(validate_wkd_domain(d).is_err(), "{d} must be rejected");
        }
    }

    #[test]
    fn wkd_urls_use_the_validated_host_and_encode_the_local_part() {
        let (advanced, direct) = wkd_urls("example.com", "a&b", "hash").unwrap();
        assert_eq!(advanced.host_str(), Some("openpgpkey.example.com"));
        assert_eq!(direct.host_str(), Some("example.com"));
        assert_eq!(advanced.scheme(), "https");
        assert_eq!(direct.scheme(), "https");
        assert!(advanced.port().is_none() && direct.port().is_none());
        assert_eq!(advanced.query(), Some("l=a%26b"));
        assert_eq!(direct.query(), Some("l=a%26b"));
        assert_eq!(
            direct.as_str(),
            "https://example.com/.well-known/openpgpkey/hu/hash?l=a%26b"
        );
    }
}
