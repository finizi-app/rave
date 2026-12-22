use super::*;
use std::collections::HashSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::Value;
pub(super) fn form_value(k: &str, v: &str) -> String {
    format!("{}={}", urlencoding(k), urlencoding(v))
}

pub(super) fn urlencoding(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(super) fn form_body(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| form_value(k, v)).collect::<Vec<_>>().join("&")
}

pub(super) async fn json_post(
    http: &reqwest::Client,
    url: &str,
    body: String,
    basic: Option<(&str, &str)>,
) -> Result<(reqwest::StatusCode, Value), String> {
    let mut req = http
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(reqwest::header::ACCEPT, "application/json")
        .body(body);
    if let Some((user, pass)) = basic {
        req = req.basic_auth(user, Some(pass));
    }
    let resp = tokio::time::timeout(HTTP_TIMEOUT, req.send())
        .await
        .map_err(|_| "OIDC request timed out".to_string())?
        .map_err(|e| format!("OIDC request failed: {}", e.without_url()))?;
    let status = resp.status();
    let value = resp.json::<Value>().await.unwrap_or(Value::Null);
    Ok((status, value))
}

#[derive(Clone)]
pub(super) struct CachedDiscovery {
    pub(super) issuer: String,
    pub(super) discovery: Discovery,
    pub(super) expires_at: i64,
}

pub(super) static DISCOVERY_CACHE: std::sync::LazyLock<dashmap::DashMap<String, CachedDiscovery>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);
pub(super) static DISCOVERY_LOCKS: std::sync::LazyLock<dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

/// Keep the deploy wiring's `sso-enabled` marker (next to the introspection
/// secret) in sync: Dovecot only offers XOAUTH2/OAUTHBEARER while at least
/// one enabled provider exists.
pub async fn sync_enabled_marker(config: &AppConfig, server_db: &ServerDb) {
    let Some(secret_file) = config.sso_introspect_secret_file.as_deref().map(str::trim).filter(|p| !p.is_empty()) else { return };
    let path = std::path::Path::new(secret_file).with_file_name("sso-enabled");
    let enabled = match crate::db::server::with_server_db(server_db, crate::db::server::list_oidc_providers).await {
        Ok(providers) => providers.iter().any(|p| p.enabled),
        Err(_) => false,
    };
    let value = if enabled { "enabled\n" } else { "disabled\n" };
    if std::fs::read_to_string(&path).ok().as_deref() == Some(value) {
        return;
    }
    let tmp = path.with_file_name("sso-enabled.new");
    if std::fs::write(&tmp, value).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Drop cached discovery metadata after a provider is changed or deleted.
pub(crate) fn invalidate_provider_cache(provider_id: &str) {
    DISCOVERY_CACHE.remove(provider_id);
    DISCOVERY_LOCKS.remove(provider_id);
    super::mailbox::forget_provider_refresh_cache(provider_id);
}

pub(super) fn prune_discovery_locks() {
    if DISCOVERY_LOCKS.len() > 256 {
        DISCOVERY_LOCKS.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
}

pub(super) async fn fetch_discovery(http: &reqwest::Client, policy: &PrivateHosts, provider: &Provider) -> Result<Discovery, String> {
    let issuer = provider.issuer.trim().trim_end_matches('/');
    let url = format!("{issuer}/.well-known/openid-configuration");
    let resp = tokio::time::timeout(HTTP_TIMEOUT, http.get(&url).header(reqwest::header::ACCEPT, "application/json").send())
        .await
        .map_err(|_| "OIDC discovery timed out".to_string())?
        .map_err(|e| format!("OIDC discovery failed: {}", e.without_url()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("OIDC discovery returned HTTP {status}"));
    }
    let d: Discovery = resp.json().await.map_err(|e| format!("OIDC discovery returned invalid JSON: {e}"))?;
    validate_discovery_issuer(&provider.issuer, &d.issuer)?;
    for endpoint in [&d.authorization_endpoint, &d.token_endpoint, &d.jwks_uri] {
        if !valid_endpoint_url(policy, endpoint) {
            return Err("OIDC provider endpoint is not allowed".to_string());
        }
    }
    for endpoint in [&d.userinfo_endpoint, &d.revocation_endpoint].into_iter().flatten() {
        if !valid_endpoint_url(policy, endpoint) {
            return Err("OIDC provider endpoint is not allowed".to_string());
        }
    }
    Ok(d)
}

/// Whether `value` is an acceptable OAuth redirect URI for a provider
/// configuration: an absolute http(s) URL with a host and path. Rave never
/// fetches this URL, so it is not subject to the outbound private-host policy.
pub fn valid_redirect_uri(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value.trim()) else { return false };
    if !matches!(url.scheme(), "https" | "http") {
        return false;
    }
    if url.host_str().is_none() || url.path().is_empty() {
        return false;
    }
    url.username().is_empty() && url.password().is_none() && url.fragment().is_none()
}

/// Whether `value` is an acceptable provider or endpoint URL under `policy`:
/// public hosts over https, or hosts/ranges in OIDC_ALLOWED_PRIVATE_HOSTS.
pub fn valid_endpoint_url(policy: &PrivateHosts, value: &str) -> bool {
    let trimmed = value.trim();
    let Ok(url) = url::Url::parse(trimmed) else { return false };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    if !matches!(url.scheme(), "https" | "http") {
        return false;
    }
    crate::calendar::http::check_url(policy, trimmed).is_ok()
}

pub(super) fn trim_slash(s: &str) -> &str {
    s.trim().trim_end_matches('/')
}

pub fn validate_discovery_issuer(configured: &str, discovered: &str) -> Result<(), String> {
    if discovered.contains("{tenantid}") {
        // Microsoft Entra's multi-tenant metadata returns a template. Compare
        // the configured issuer against the template using its tenant segment.
        let configured_url = configured.trim().trim_end_matches('/');
        let expected = discovered.replace("{tenantid}", tenant_from_issuer(configured_url).unwrap_or("common"));
        if trim_slash(&expected) != configured_url {
            return Err("OIDC discovery issuer does not match the configured issuer".to_string());
        }
        return Ok(());
    }
    if trim_slash(configured) != trim_slash(discovered) {
        return Err("OIDC discovery issuer does not match the configured issuer".to_string());
    }
    Ok(())
}

pub(super) fn tenant_from_issuer(issuer: &str) -> Option<&str> {
    // https://login.microsoftonline.com/{tenant}/v2.0
    let before = issuer.strip_suffix("/v2.0")?;
    let (_, tenant) = before.rsplit_once('/')?;
    (!tenant.is_empty()).then_some(tenant)
}

pub(super) fn issuer_matches(discovered: &str, token_iss: &str, tid: Option<&str>) -> bool {
    if discovered.contains("{tenantid}") {
        if let Some(tid) = tid.filter(|t| !t.is_empty()) {
            return trim_slash(&discovered.replace("{tenantid}", tid)) == trim_slash(token_iss);
        }
        return false;
    }
    if trim_slash(discovered) == trim_slash(token_iss) {
        return true;
    }
    // Google historically signs some ID tokens with the bare host name.
    discovered.trim_end_matches('/') == GOOGLE_ISSUER
        && (token_iss == "accounts.google.com" || token_iss == GOOGLE_ISSUER)
}

pub(super) fn claim_str<'a>(claims: &'a Value, name: &str) -> Option<&'a str> {
    claims.get(name)?.as_str()
}

pub(super) fn claim_bool(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
        Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
        Value::Number(n) => n.as_i64().map(|n| n != 0),
        _ => None,
    }
}

pub(super) fn claim_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

pub(super) fn aud_contains(claims: &Value, client_id: &str) -> bool {
    match claims.get("aud") {
        Some(Value::String(s)) => s == client_id,
        Some(Value::Array(a)) => a.iter().any(|v| v.as_str() == Some(client_id)),
        _ => false,
    }
}

pub(super) fn email_from_claims(claims: &Value) -> Option<String> {
    claim_str(claims, "email")
        .or_else(|| claim_str(claims, "preferred_username").filter(|s| s.contains('@')))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) struct ClaimRules<'a> {
    pub(super) discovered_issuer: &'a str,
    pub(super) client_id: &'a str,
    pub(super) expected_nonce: Option<&'a str>,
    pub(super) now: i64,
}

/// When the ID token says the user signed in (`auth_time`) and when it was
/// issued (`iat`), when present.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenTimes {
    pub auth_time: Option<i64>,
    pub issued_at: Option<i64>,
}

/// Validate the `nonce` and audience and return `(sub, issuer, email, verified, times)`.
pub(super) type ValidatedClaims = (String, String, Option<String>, bool, TokenTimes);

pub(super) fn validate_claims(claims: &Value, rules: &ClaimRules<'_>) -> Result<ValidatedClaims, String> {
    let ClaimRules { discovered_issuer, client_id, expected_nonce, now } = *rules;
    let token_iss = claim_str(claims, "iss").ok_or_else(|| "OIDC token has no issuer".to_string())?;
    if !issuer_matches(discovered_issuer, token_iss, claim_str(claims, "tid")) {
        return Err(format!("OIDC token issuer {token_iss} does not match discovery"));
    }
    let exp = claim_i64(claims.get("exp")).ok_or_else(|| "OIDC token has no expiry".to_string())?;
    if exp <= now - 30 {
        return Err("OIDC token is expired".to_string());
    }
    if let Some(nbf) = claim_i64(claims.get("nbf"))
        && nbf > now + 60
    {
        return Err("OIDC token is not valid yet".to_string());
    }
    let subject = claim_str(claims, "sub").filter(|s| !s.is_empty()).ok_or_else(|| "OIDC token has no subject".to_string())?.to_string();
    let azp = claim_str(claims, "azp");
    if let Some(azp) = azp
        && azp != client_id
    {
        return Err("OIDC token azp does not match this client".to_string());
    }
    if !aud_contains(claims, client_id) {
        return Err("OIDC ID token audience does not match this client".to_string());
    }
    if let Some(aud) = claims.get("aud").and_then(Value::as_array)
        && aud.len() > 1
        && azp != Some(client_id)
    {
        return Err("OIDC ID token has multiple audiences without matching azp".to_string());
    }
    if let Some(expected) = expected_nonce {
        let nonce = claim_str(claims, "nonce").ok_or_else(|| "OIDC ID token has no nonce".to_string())?;
        if nonce != expected {
            return Err("OIDC ID token nonce does not match".to_string());
        }
    }
    let email = email_from_claims(claims);
    let email_verified = claim_bool(claims.get("email_verified")).unwrap_or(false);
    let times = TokenTimes { auth_time: claim_i64(claims.get("auth_time")), issued_at: claim_i64(claims.get("iat")) };
    Ok((subject, token_iss.to_string(), email, email_verified, times))
}

pub(super) fn decoding_key_for_jwk(jwk: &Value, alg: Algorithm) -> Option<DecodingKey> {
    let kty = jwk.get("kty")?.as_str()?;
    match (kty, alg) {
        ("RSA", Algorithm::RS256 | Algorithm::RS384 | Algorithm::RS512 | Algorithm::PS256 | Algorithm::PS384 | Algorithm::PS512) => {
            let n = jwk.get("n")?.as_str()?;
            let e = jwk.get("e")?.as_str()?;
            DecodingKey::from_rsa_components(n, e).ok()
        }
        ("EC", Algorithm::ES256 | Algorithm::ES384) => {
            let x = jwk.get("x")?.as_str()?;
            let y = jwk.get("y")?.as_str()?;
            let crv = jwk.get("crv")?.as_str()?;
            if (alg == Algorithm::ES256 && crv != "P-256") || (alg == Algorithm::ES384 && crv != "P-384") {
                return None;
            }
            DecodingKey::from_ec_components(x, y).ok()
        }
        _ => None,
    }
}

pub(super) fn allowed_algorithm(alg: Algorithm) -> bool {
    matches!(
        alg,
        Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512
            | Algorithm::ES256
            | Algorithm::ES384
    )
}

pub(super) async fn validate_jwt(
    http: &reqwest::Client,
    discovery: &Discovery,
    client_id: &str,
    token: &str,
    expected_nonce: Option<&str>,
) -> Result<ValidatedClaims, String> {
    let header = jsonwebtoken::decode_header(token).map_err(|e| format!("OIDC token header is invalid: {e}"))?;
    if !allowed_algorithm(header.alg) {
        return Err("OIDC token uses an unsupported signing algorithm".to_string());
    }
    let resp = http
        .get(&discovery.jwks_uri)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| format!("OIDC JWKS request failed: {}", e.without_url()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("OIDC JWKS returned HTTP {status}"));
    }
    let jwks: Value = resp.json().await.map_err(|e| format!("OIDC JWKS returned invalid JSON: {e}"))?;
    let keys = jwks.get("keys").and_then(Value::as_array).ok_or_else(|| "OIDC JWKS has no keys".to_string())?;
    let candidates: Vec<&Value> = keys
        .iter()
        .filter(|k| match (&header.kid, k.get("kid").and_then(Value::as_str)) {
            (Some(kid), Some(key_kid)) => kid == key_kid,
            (None, _) => true,
            (Some(_), None) => false,
        })
        .collect();
    if candidates.is_empty() {
        return Err("OIDC JWKS has no matching signing key".to_string());
    }
    let mut validation = Validation::new(header.alg);
    validation.required_spec_claims = HashSet::new();
    validation.validate_exp = false;
    validation.validate_aud = false;
    validation.validate_nbf = false;
    validation.leeway = 0;
    let mut last_error = "OIDC token signature did not verify".to_string();
    for jwk in candidates {
        let Some(key) = decoding_key_for_jwk(jwk, header.alg) else { continue };
        match jsonwebtoken::decode::<Value>(token, &key, &validation) {
            Ok(data) => {
                return validate_claims(&data.claims, &ClaimRules {
                    discovered_issuer: &discovery.issuer,
                    client_id,
                    expected_nonce,
                    now: now(),
                });
            }
            Err(e) => last_error = format!("OIDC token validation failed: {e}"),
        }
    }
    Err(last_error)
}

#[derive(Deserialize)]
pub(super) struct UserInfo {
    sub: Option<String>,
    email: Option<String>,
    preferred_username: Option<String>,
    email_verified: Option<Value>,
}

pub(super) async fn userinfo(http: &reqwest::Client, discovery: &Discovery, access_token: &str) -> Result<(String, Option<String>, bool), String> {
    let url = discovery.userinfo_endpoint.as_deref().ok_or_else(|| "provider has no userinfo endpoint".to_string())?;
    let resp = http
        .get(url)
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| format!("OIDC userinfo failed: {}", e.without_url()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("OIDC userinfo returned HTTP {status}"));
    }
    let u: UserInfo = resp.json().await.map_err(|e| format!("OIDC userinfo returned invalid JSON: {e}"))?;
    let sub = u.sub.filter(|s| !s.is_empty()).ok_or_else(|| "OIDC userinfo had no subject".to_string())?;
    let email = u.email.or(u.preferred_username.filter(|s| s.contains('@')));
    Ok((sub, email, claim_bool(u.email_verified.as_ref()).unwrap_or(false)))
}

/// Fetch discovery metadata for a provider, cached and single-flighted per
/// provider so a slow provider is not contacted on every refresh.
pub async fn discovery(provider: &Provider) -> Result<Discovery, String> {
    let g = global().ok_or_else(|| "OIDC sign-in is not configured".to_string())?;
    let key = provider.id.clone();
    if let Some(entry) = DISCOVERY_CACHE.get(&provider.id)
        && entry.issuer == provider.issuer
        && entry.expires_at > now()
    {
        return Ok(entry.discovery.clone());
    }
    prune_discovery_locks();
    let lock = DISCOVERY_LOCKS
        .entry(key.clone())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .value()
        .clone();
    let _guard = lock.lock().await;
    if let Some(entry) = DISCOVERY_CACHE.get(&provider.id)
        && entry.issuer == provider.issuer
        && entry.expires_at > now()
    {
        return Ok(entry.discovery.clone());
    }
    let fetched = fetch_discovery(&g.http, &g.policy, provider).await?;
    DISCOVERY_CACHE.insert(
        provider.id.clone(),
        CachedDiscovery {
            issuer: provider.issuer.clone(),
            discovery: fetched.clone(),
            expires_at: now() + DISCOVERY_CACHE_TTL_SECS,
        },
    );
    Ok(fetched)
}

/// Build the provider's authorization URL with PKCE, state and nonce.
pub fn auth_url(provider: &Provider, discovery: &Discovery, state: &str, nonce: &str, challenge: &str, hint: Option<&str>) -> String {
    auth_url_with(provider, discovery, state, nonce, challenge, AuthUrlOptions { hint, prompt: None, max_age: None })
}

pub struct AuthUrlOptions<'a> {
    pub hint: Option<&'a str>,
    pub prompt: Option<&'a str>,
    pub max_age: Option<i64>,
}

/// Authorization URL with an explicit prompt/max_age override for matching
/// flows: re-confirmation forces `prompt=login` and `max_age=0`, linking asks
/// for account selection.
pub fn auth_url_with(
    provider: &Provider,
    discovery: &Discovery,
    state: &str,
    nonce: &str,
    challenge: &str,
    options: AuthUrlOptions<'_>,
) -> String {
    let AuthUrlOptions { hint, prompt: prompt_override, max_age } = options;
    let raw_scopes = if provider.scopes.trim().is_empty() { "openid email profile".to_string() } else { provider.scopes.clone() };
    // Google uses access_type=offline instead of the offline_access scope and
    // may reject that scope as unknown.
    let scopes = if provider.issuer.trim_end_matches('/') == GOOGLE_ISSUER {
        raw_scopes.split_whitespace().filter(|s| *s != "offline_access").collect::<Vec<_>>().join(" ")
    } else {
        raw_scopes
    };
    let mut q: Vec<(&str, String)> = vec![
        ("client_id", provider.client_id.clone()),
        ("redirect_uri", provider.redirect_uri.clone()),
        ("response_type", "code".into()),
        ("scope", scopes.clone()),
        ("state", state.to_string()),
        ("nonce", nonce.to_string()),
        ("code_challenge", challenge.to_string()),
        ("code_challenge_method", "S256".into()),
    ];
    if provider.issuer.trim_end_matches('/') == GOOGLE_ISSUER {
        q.push(("access_type", "offline".into()));
    }
    let google = provider.issuer.trim_end_matches('/') == GOOGLE_ISSUER;
    let prompt = if let Some(p) = prompt_override {
        // Google documents only none, consent and select_account: a
        // re-confirmation there shows the account chooser instead of login.
        if google && p == "login" { "select_account".to_string() } else { p.to_string() }
    } else if provider.issuer.trim_end_matches('/') == GOOGLE_ISSUER {
        "consent select_account".to_string()
    } else if scopes.split_whitespace().any(|s| s == "offline_access") {
        "consent".to_string()
    } else {
        String::new()
    };
    if !prompt.is_empty() {
        q.push(("prompt", prompt));
    }
    if let Some(max_age) = max_age {
        q.push(("max_age", max_age.to_string()));
        // Google sends auth_time only when it is asked for as a claim.
        if google {
            q.push(("claims", r#"{"id_token":{"auth_time":{"essential":true}}}"#.to_string()));
        }
    }
    if let Some(hint) = hint.filter(|h| h.contains('@')) {
        q.push(("login_hint", hint.to_string()));
    }
    let query: Vec<String> = q.iter().map(|(k, v)| form_value(k, v)).collect();
    format!("{}?{}", discovery.authorization_endpoint, query.join("&"))
}

/// Exchange an authorization code for tokens.
pub async fn exchange_code(provider: &Provider, discovery: &Discovery, code: &str, verifier: &str) -> Result<Tokens, String> {
    let g = global().ok_or_else(|| "OIDC sign-in is not configured".to_string())?;
    let mut pairs: Vec<(&str, &str)> = vec![
        ("code", code),
        ("client_id", &provider.client_id),
        ("redirect_uri", &provider.redirect_uri),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier),
    ];
    if let Some(secret) = provider.client_secret.as_deref() {
        pairs.push(("client_secret", secret));
    }
    let (status, v) = json_post(&g.http, &discovery.token_endpoint, form_body(&pairs), None).await?;
    let parsed: TokenResponse = serde_json::from_value(v).map_err(|_| format!("OIDC token exchange returned HTTP {status}"))?;
    if !status.is_success() {
        return Err(format!("OIDC token exchange refused: {}", parsed.error.unwrap_or_else(|| "no error".into())));
    }
    let access_token = parsed.access_token.ok_or_else(|| "OIDC token exchange had no access token".to_string())?;
    Ok(Tokens { access_token, refresh_token: parsed.refresh_token, id_token: parsed.id_token })
}

/// A refreshed provider token and how long the provider says it lasts.
pub struct RefreshedToken {
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
}

/// Why a refresh failed: a definitive refusal from the provider (the user
/// must link again/sign in), or anything transient (retry the connection).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshError {
    AuthRefused(String),
    Transient(String),
}

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RefreshError::AuthRefused(m) | RefreshError::Transient(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RefreshError {}

/// Refresh a provider access token with a stored refresh token, using the
/// cached discovery metadata. Only a provider `invalid_grant` refusal is a
/// definitive authentication failure; network/HTTP/configuration errors are
/// transient so mailbox workers retry instead of treating them as a wrong
/// password.
pub async fn refresh_access_token(provider: &Provider, refresh_token: &str) -> Result<RefreshedToken, RefreshError> {
    let g = global().ok_or_else(|| RefreshError::Transient("OIDC sign-in is not configured".to_string()))?;
    let discovery = discovery(provider).await.map_err(RefreshError::Transient)?;
    let mut pairs: Vec<(&str, &str)> = vec![
        ("refresh_token", refresh_token),
        ("client_id", &provider.client_id),
        ("grant_type", "refresh_token"),
    ];
    if let Some(secret) = provider.client_secret.as_deref() {
        pairs.push(("client_secret", secret));
    }
    let (status, v) = json_post(&g.http, &discovery.token_endpoint, form_body(&pairs), None)
        .await
        .map_err(RefreshError::Transient)?;
    let parsed: TokenResponse = serde_json::from_value(v)
        .map_err(|_| RefreshError::Transient(format!("OIDC token refresh returned HTTP {status}")))?;
    if !status.is_success() {
        let error = parsed.error.unwrap_or_else(|| "no error".into());
        if error == "invalid_grant" {
            return Err(RefreshError::AuthRefused(format!("OIDC token refresh refused: {error}")));
        }
        return Err(RefreshError::Transient(format!("OIDC token refresh failed: {error}")));
    }
    parsed.access_token.ok_or_else(|| RefreshError::Transient("OIDC token refresh had no access token".to_string()))?;
    Ok(RefreshedToken { refresh_token: parsed.refresh_token, expires_in: parsed.expires_in })
}

/// Validate an ID token and return the identity, using userinfo when the ID
/// token does not carry an email address.
pub async fn authenticate(
    provider: &Provider,
    discovery: &Discovery,
    tokens: &Tokens,
    expected_nonce: &str,
) -> Result<Identity, String> {
    let g = global().ok_or_else(|| "OIDC sign-in is not configured".to_string())?;
    let id_token = tokens.id_token.as_deref().ok_or_else(|| "OIDC provider returned no ID token".to_string())?;
    let (sub, issuer, mut email, mut email_verified, times) =
        validate_jwt(&g.http, discovery, &provider.client_id, id_token, Some(expected_nonce)).await?;
    if email.is_none()
        && let Ok((info_sub, info_email, info_verified)) = userinfo(&g.http, discovery, &tokens.access_token).await
    {
        if info_sub != sub {
            return Err("OIDC userinfo subject does not match the ID token".to_string());
        }
        email = info_email;
        email_verified = info_verified;
    }
    Ok(Identity { issuer, subject: sub, email, email_verified, auth_time: times.auth_time, issued_at: times.issued_at })
}

/// Best-effort revocation when a user disconnects a provider.
pub async fn revoke(provider: &Provider, refresh_token: &str) {
    let Some(g) = global() else { return };
    let Ok(discovery) = discovery(provider).await else { return };
    let Some(url) = discovery.revocation_endpoint.as_deref() else { return };
    let mut pairs: Vec<(&str, &str)> = vec![
        ("token", refresh_token),
        ("token_type_hint", "refresh_token"),
        ("client_id", &provider.client_id),
    ];
    if let Some(secret) = provider.client_secret.as_deref() {
        pairs.push(("client_secret", secret));
    }
    let _ = json_post(&g.http, url, form_body(&pairs), None).await;
}
