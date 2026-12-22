//! Push to the Android app through the push relay (`NATIVE_PUSH_RELAY`).
//!
//! The app registers its Firebase Cloud Messaging token with the relay and
//! gets back an opaque `push_ref` (the token sealed with a key only the relay
//! holds). It hands that ref to this server together with a Web Push key pair
//! of its own (`POST /api/push/native`). To notify it, Rave encrypts exactly
//! the payload a browser would get (RFC 8291 `aes128gcm`, see
//! [`crate::web_push`]), base64url-encodes it and posts it to the relay's
//! `/v1/push/wake` with the ref and a kind (`mail`, `calendar`, `test`, or
//! `badge` for a count-only update, see [`BadgeState`]). The
//! relay sends a data-only FCM message; the app decrypts and shows it. Google
//! and the relay see only ciphertext of a fixed size, the kind and the timing.
//!
//! Relay answers:
//! - `invalid_ref` (400: the relay can no longer open the ref, e.g. after a
//!   key rotation) and `unknown_ref` (404: FCM says the app is gone) mark the
//!   device gone; it is dropped once that has lasted 24 hours (a successful
//!   push in between clears it), so one bad answer never loses a device.
//!   Only these codes count: a 404 from a misconfigured URL does not.
//! - `rate_limited` (429) with `"scope":"token"` (or no scope): no push to
//!   that device until `Retry-After`. With `"scope":"address"` or `"global"`
//!   the limit is the relay's, not the device's: no push to any app device
//!   until then.
//! - Anything else, or no answer within the timeout: logged, device kept.
//!
//! Registration (`POST /api/push/native`) asks the relay first whether the
//! ref still works (`/v1/push/check`); `invalid_ref`/`unknown_ref` there refuse
//! it with that code in the message, so the app registers a fresh token. Any
//! other answer (relay down, an older relay without the route) registers it
//! anyway.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::db::push::NativeDeviceRow;

/// The relay takes at most this many characters of `data`.
pub const MAX_DATA_CHARS: usize = 3000;
/// RFC 8291 header (salt 16, record size 4, key id length 1, key 65) and the
/// AES-GCM tag around one record.
const OVERHEAD: usize = 16 + 4 + 1 + 65 + 16;
/// Every record is padded to this length (payload, 0x02 delimiter, zeros), so
/// all pushes have the same size: base64url of `OVERHEAD + RECORD_LEN` bytes
/// is exactly [`MAX_DATA_CHARS`] characters.
pub const RECORD_LEN: usize = MAX_DATA_CHARS / 4 * 3 - OVERHEAD;
/// The largest payload (JSON) that fits.
pub const MAX_PLAINTEXT: usize = RECORD_LEN - 1;
/// Default wait for the relay: a slow relay must not hold up other devices.
pub const TIMEOUT: Duration = Duration::from_secs(8);
/// Retry-After when the relay gives none (or nonsense), and the most honoured.
const DEFAULT_BACKOFF: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(24 * 3600);
/// How long a device may keep answering invalid_ref/unknown_ref before it is dropped.
pub const GONE_GRACE_SECS: i64 = 24 * 3600;

pub struct Relay {
    wake_url: String,
    check_url: String,
    client: reqwest::Client,
    /// Devices the relay asked to wait (device id → until).
    backoff: Mutex<HashMap<String, Instant>>,
    /// The relay asked this server to wait (an address or global limit).
    relay_backoff: Mutex<Option<Instant>>,
}

#[derive(Debug, PartialEq)]
pub enum WakeError {
    /// The ref is no good any more (`invalid_ref`, `unknown_ref`): drop the device.
    Gone(&'static str),
    /// `rate_limited`: nothing to this device for this long.
    RateLimited(Duration),
    /// Still backing off from an earlier `rate_limited`: not sent.
    Waiting,
    Other(String),
}

#[derive(Deserialize)]
struct ErrorBody {
    error: String,
    /// On a 429: `token`, `address` or `global`.
    #[serde(default)]
    scope: Option<String>,
}

/// What the relay said about a ref at registration.
#[derive(Debug, PartialEq)]
pub enum CheckResult {
    Ok,
    /// `invalid_ref` or `unknown_ref`: the app must register a new token.
    Gone(&'static str),
    /// No verdict (relay unreachable, limited, an older relay): register anyway.
    Unknown(String),
}

/// Whether `host` is this machine (http is allowed only there).
fn is_loopback(url: &reqwest::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// The base URL of the relay from NATIVE_PUSH_RELAY: None when empty or off.
pub fn relay_url(config: &crate::config::AppConfig) -> Option<String> {
    config
        .native_push_relay
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("off"))
        .map(|u| u.trim_end_matches('/').to_string())
}

impl Relay {
    pub fn new(base_url: &str, timeout: Duration) -> Result<Self, String> {
        let url = reqwest::Url::parse(base_url).map_err(|e| format!("NATIVE_PUSH_RELAY: {e}"))?;
        // Plain http only to this machine (a relay next to Rave, tests).
        let ok = url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url));
        if !ok {
            return Err("NATIVE_PUSH_RELAY must be an https:// URL (http only for localhost)".into());
        }
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            // A redirect would carry the ref somewhere else: never follow one.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("push relay HTTP client: {e}"))?;
        let base = base_url.trim_end_matches('/');
        Ok(Self {
            wake_url: format!("{base}/v1/push/wake"),
            check_url: format!("{base}/v1/push/check"),
            client,
            backoff: Mutex::new(HashMap::new()),
            relay_backoff: Mutex::new(None),
        })
    }

    /// Whether the relay asked to wait before the next push to this device
    /// (or to any device).
    pub fn waiting(&self, device_id: &str) -> bool {
        let now = Instant::now();
        {
            let mut all = self.relay_backoff.lock().unwrap();
            if all.is_some_and(|until| until > now) {
                return true;
            }
            *all = None;
        }
        let mut b = self.backoff.lock().unwrap();
        b.retain(|_, until| *until > now);
        b.contains_key(device_id)
    }

    /// Ask the relay whether a ref still opens and reaches a registered app.
    pub async fn check(&self, push_ref: &str) -> CheckResult {
        let body = serde_json::json!({ "v": 1, "push_ref": push_ref });
        let resp = match self.client.post(&self.check_url).json(&body).send().await {
            Ok(r) => r,
            Err(e) => return CheckResult::Unknown(format!("push relay: {}", without_url(e))),
        };
        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            return CheckResult::Ok;
        }
        let code = resp.json::<ErrorBody>().await.map(|b| b.error).unwrap_or_default();
        match (status, code.as_str()) {
            (400, "invalid_ref") => CheckResult::Gone("invalid_ref"),
            (404, "unknown_ref") => CheckResult::Gone("unknown_ref"),
            _ => CheckResult::Unknown(format!("push relay answered {status} {code}")),
        }
    }

    /// Wake one device with `data` (base64url ciphertext).
    pub async fn wake(&self, device: &NativeDeviceRow, kind: &str, data: &str) -> Result<(), WakeError> {
        if self.waiting(&device.device_id) {
            return Err(WakeError::Waiting);
        }
        let body = serde_json::json!({ "v": 1, "push_ref": device.push_ref, "kind": kind, "data": data });
        let resp = self
            .client
            .post(&self.wake_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| WakeError::Other(format!("push relay: {}", without_url(e))))?;
        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(());
        }
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let (code, scope) = resp.json::<ErrorBody>().await.map(|b| (b.error, b.scope)).unwrap_or_default();
        match (status, code.as_str()) {
            (400, "invalid_ref") => Err(WakeError::Gone("invalid_ref")),
            (404, "unknown_ref") => Err(WakeError::Gone("unknown_ref")),
            (429, _) => {
                let wait = retry_after
                    .map(Duration::from_secs)
                    .filter(|d| !d.is_zero())
                    .unwrap_or(DEFAULT_BACKOFF)
                    .min(MAX_BACKOFF);
                let until = Instant::now() + wait;
                match scope.as_deref() {
                    // This server's or the relay's own limit: every app device waits.
                    Some("address" | "global") => {
                        let mut all = self.relay_backoff.lock().unwrap();
                        *all = Some(all.map_or(until, |u| u.max(until)));
                    }
                    _ => {
                        self.backoff.lock().unwrap().insert(device.device_id.clone(), until);
                    }
                }
                Err(WakeError::RateLimited(wait))
            }
            _ => Err(WakeError::Other(format!("push relay answered {status} {code}"))),
        }
    }
}

/// A request error without the URL (no ref ever goes in it, but keep logs short).
fn without_url(e: reqwest::Error) -> String {
    let timeout = e.is_timeout();
    let text = e.without_url().to_string();
    if timeout { format!("timed out ({text})") } else { text }
}

/// The relay's kind for a payload kind (`reminder`, `test`, `badge`, none = mail).
pub fn kind_for(payload_kind: Option<&str>) -> &'static str {
    match payload_kind {
        Some("reminder") => "calendar",
        Some("test") => "test",
        Some("badge") => "badge",
        _ => "mail",
    }
}

/// A badge push waits this long after the change that asked for it, so one
/// sync cycle's events (and the mail push that may follow) come first.
pub const BADGE_SETTLE: Duration = Duration::from_secs(5);
/// At most one badge push per user this often.
pub const BADGE_MIN_GAP: Duration = Duration::from_secs(30);
/// And at most this many per user and hour (the relay allows 60 pushes per
/// device and hour, burst 10; mail pushes need the rest).
pub const BADGE_PER_HOUR: usize = 40;
const HOUR: Duration = Duration::from_secs(3600);

/// When a user's app devices get a badge-only push (`kind: badge`, the
/// unread count changed without new mail): debounced, capped, and only when
/// the count differs from the last one the devices got (by a badge or a mail
/// push). Pure: the caller passes the time.
#[derive(Debug, Default)]
pub struct BadgeState {
    /// The count the devices last got.
    last_value: Option<u32>,
    /// Badge pushes sent within the last hour (oldest first).
    recent: std::collections::VecDeque<Instant>,
    /// A badge push is scheduled.
    pub pending: bool,
}

impl BadgeState {
    /// When a badge push asked for at `now` may go: after the settle time,
    /// [`BADGE_MIN_GAP`] after the last one, and once the hour has room.
    pub fn due(&mut self, now: Instant) -> Instant {
        while self.recent.front().is_some_and(|t| now.saturating_duration_since(*t) >= HOUR) {
            self.recent.pop_front();
        }
        let mut at = now + BADGE_SETTLE;
        if let Some(last) = self.recent.back() {
            at = at.max(*last + BADGE_MIN_GAP);
        }
        if self.recent.len() >= BADGE_PER_HOUR {
            at = at.max(self.recent[self.recent.len() - BADGE_PER_HOUR] + HOUR);
        }
        at
    }

    /// Whether a push at `now` would break the limits (it was scheduled
    /// while another was being sent): schedule it again instead.
    pub fn too_soon(&mut self, now: Instant) -> bool {
        self.due(now); // forgets what is over an hour old
        let gap = self.recent.back().is_some_and(|last| *last + BADGE_MIN_GAP > now);
        let n = self.recent.len();
        gap || (n >= BADGE_PER_HOUR && self.recent[n - BADGE_PER_HOUR] + HOUR > now)
    }

    /// Whether `value` is news to the devices.
    pub fn wanted(&self, value: u32) -> bool {
        self.last_value != Some(value)
    }

    /// A badge push was attempted at `now` (counts toward the limits).
    pub fn attempted(&mut self, now: Instant) {
        self.recent.push_back(now);
    }

    /// The devices got `value` (in a badge or a mail push).
    pub fn delivered(&mut self, value: u32) {
        self.last_value = Some(value);
    }
}

/// Check what the app registers: a device id it generated (UUID-like), the
/// relay's ref, its Web Push keys, a name and the platform.
pub fn validate(d: &NativeDeviceRow) -> Result<(), String> {
    let id_ok = (8..=64).contains(&d.device_id.len()) && d.device_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !id_ok {
        return Err("device_id must be 8–64 letters, digits or dashes".into());
    }
    let ref_ok = (16..=1024).contains(&d.push_ref.len())
        && d.push_ref.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=".contains(&b));
    if !ref_ok {
        return Err("push_ref is not a relay reference".into());
    }
    if d.platform != "android" {
        return Err("platform must be android".into());
    }
    if d.name.chars().count() > 100 || d.name.chars().any(char::is_control) {
        return Err("name is too long".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use std::sync::Arc;

    fn device(id: &str, push_ref: &str) -> NativeDeviceRow {
        NativeDeviceRow {
            device_id: id.into(),
            push_ref: push_ref.into(),
            p256dh: String::new(),
            auth: String::new(),
            name: "Phone".into(),
            platform: "android".into(),
            created_at: 0,
            gone_since: None,
        }
    }

    type Seen = Arc<Mutex<Vec<serde_json::Value>>>;

    /// A relay answering by ref: `gone` → unknown_ref, `bad` → invalid_ref,
    /// `busy` → 429 Retry-After 120 (scope token), `addr` → 429 scope
    /// address, `glob` → 429 scope global, `slow` → after 2 s, `notfound` →
    /// plain 404 page, anything else → 200. `/v1/push/check` answers the same
    /// for `gone`/`bad`, 503 for `down`.
    async fn fake_relay() -> (String, Seen) {
        let seen: Seen = Arc::default();
        async fn wake(State(seen): State<Seen>, axum::Json(body): axum::Json<serde_json::Value>) -> axum::response::Response {
            seen.lock().unwrap().push(body.clone());
            match body["push_ref"].as_str().unwrap_or_default() {
                "gone-ref-0123456789" => (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({"error": "unknown_ref"}))).into_response(),
                "bad-ref-0123456789" => (StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({"error": "invalid_ref"}))).into_response(),
                "busy-ref-0123456789" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "120")],
                    axum::Json(serde_json::json!({"error": "rate_limited", "scope": "token"})),
                )
                    .into_response(),
                "addr-ref-0123456789" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "30")],
                    axum::Json(serde_json::json!({"error": "rate_limited", "scope": "address"})),
                )
                    .into_response(),
                "glob-ref-0123456789" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "30")],
                    axum::Json(serde_json::json!({"error": "rate_limited", "scope": "global"})),
                )
                    .into_response(),
                "redirect-ref-0123456789" => (StatusCode::TEMPORARY_REDIRECT, [("location", "/elsewhere")]).into_response(),
                "slow-ref-0123456789" => {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    axum::Json(serde_json::json!({})).into_response()
                }
                "notfound-ref-0123456789" => (StatusCode::NOT_FOUND, "<html>not found</html>").into_response(),
                _ => axum::Json(serde_json::json!({})).into_response(),
            }
        }
        async fn check(axum::Json(body): axum::Json<serde_json::Value>) -> axum::response::Response {
            match body["push_ref"].as_str().unwrap_or_default() {
                "gone-ref-0123456789" => (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({"error": "unknown_ref"}))).into_response(),
                "bad-ref-0123456789" => (StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({"error": "invalid_ref"}))).into_response(),
                "down-ref-0123456789" => (StatusCode::SERVICE_UNAVAILABLE, axum::Json(serde_json::json!({"error": "fcm_unavailable"}))).into_response(),
                _ => axum::Json(serde_json::json!({})).into_response(),
            }
        }
        async fn elsewhere(State(seen): State<Seen>) -> axum::response::Response {
            seen.lock().unwrap().push(serde_json::json!({"followed": true}));
            axum::Json(serde_json::json!({})).into_response()
        }
        let app = axum::Router::new()
            .route("/v1/push/wake", post(wake))
            .route("/v1/push/check", post(check))
            .route("/elsewhere", post(elsewhere))
            .with_state(Arc::clone(&seen));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/"), seen)
    }

    #[test]
    fn every_push_fills_the_relay_limit_exactly() {
        use base64::Engine;
        let n = OVERHEAD + RECORD_LEN;
        assert_eq!(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(vec![0u8; n]).len(), MAX_DATA_CHARS);
        assert_eq!(MAX_PLAINTEXT, 2147);
    }

    #[tokio::test]
    async fn wakes_with_the_contract_body() {
        let (url, seen) = fake_relay().await;
        let relay = Relay::new(&url, TIMEOUT).unwrap();
        relay.wake(&device("dev-00001", "ok-ref-0123456789"), "mail", "QUJD").await.unwrap();
        let body = seen.lock().unwrap()[0].clone();
        assert_eq!(body, serde_json::json!({"v": 1, "push_ref": "ok-ref-0123456789", "kind": "mail", "data": "QUJD"}));
    }

    #[tokio::test]
    async fn gone_refs_are_told_apart_from_other_errors() {
        let (url, _) = fake_relay().await;
        let relay = Relay::new(&url, TIMEOUT).unwrap();
        assert_eq!(relay.wake(&device("dev-00001", "gone-ref-0123456789"), "mail", "").await, Err(WakeError::Gone("unknown_ref")));
        assert_eq!(relay.wake(&device("dev-00002", "bad-ref-0123456789"), "mail", "").await, Err(WakeError::Gone("invalid_ref")));
        // A plain 404 (wrong URL, proxy page) is not the relay saying the device is gone.
        assert!(matches!(relay.wake(&device("dev-00003", "notfound-ref-0123456789"), "mail", "").await, Err(WakeError::Other(_))));
    }

    #[tokio::test]
    async fn rate_limited_devices_wait_for_retry_after() {
        let (url, seen) = fake_relay().await;
        let relay = Relay::new(&url, TIMEOUT).unwrap();
        let busy = device("dev-busy1", "busy-ref-0123456789");
        assert_eq!(relay.wake(&busy, "mail", "").await, Err(WakeError::RateLimited(Duration::from_secs(120))));
        assert_eq!(relay.wake(&busy, "mail", "").await, Err(WakeError::Waiting));
        assert_eq!(seen.lock().unwrap().len(), 1, "nothing sent while waiting");
        // Other devices are not held back.
        relay.wake(&device("dev-other", "ok-ref-0123456789"), "mail", "").await.unwrap();
        // Once the time has passed, it is sent again.
        relay.backoff.lock().unwrap().insert("dev-busy1".into(), Instant::now() - Duration::from_secs(1));
        assert!(!relay.waiting("dev-busy1"));
    }

    #[tokio::test]
    async fn an_address_or_global_limit_holds_back_every_device() {
        for r in ["addr-ref-0123456789", "glob-ref-0123456789"] {
            let (url, seen) = fake_relay().await;
            let relay = Relay::new(&url, TIMEOUT).unwrap();
            assert_eq!(relay.wake(&device("dev-a0001", r), "mail", "").await, Err(WakeError::RateLimited(Duration::from_secs(30))));
            // Another device is held back too: the limit is the relay's, not the device's.
            assert_eq!(relay.wake(&device("dev-b0001", "ok-ref-0123456789"), "mail", "").await, Err(WakeError::Waiting));
            assert_eq!(seen.lock().unwrap().len(), 1, "{r}: nothing sent while waiting");
            *relay.relay_backoff.lock().unwrap() = Some(Instant::now() - Duration::from_secs(1));
            relay.wake(&device("dev-b0001", "ok-ref-0123456789"), "mail", "").await.unwrap();
        }
    }

    #[tokio::test]
    async fn registration_check() {
        let (url, _) = fake_relay().await;
        let relay = Relay::new(&url, TIMEOUT).unwrap();
        assert_eq!(relay.check("ok-ref-0123456789").await, CheckResult::Ok);
        assert_eq!(relay.check("gone-ref-0123456789").await, CheckResult::Gone("unknown_ref"));
        assert_eq!(relay.check("bad-ref-0123456789").await, CheckResult::Gone("invalid_ref"));
        assert!(matches!(relay.check("down-ref-0123456789").await, CheckResult::Unknown(_)));
        // An older relay without the route: no verdict.
        let old = Relay::new(&format!("{url}nope"), TIMEOUT).unwrap();
        assert!(matches!(old.check("ok-ref-0123456789").await, CheckResult::Unknown(_)));
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let (url, seen) = fake_relay().await;
        let relay = Relay::new(&url, TIMEOUT).unwrap();
        let r = relay.wake(&device("dev-redir1", "redirect-ref-0123456789"), "mail", "").await;
        assert!(matches!(r, Err(WakeError::Other(ref e)) if e.contains("307")), "{r:?}");
        assert!(seen.lock().unwrap().iter().all(|b| b.get("followed").is_none()));
    }

    #[tokio::test]
    async fn a_slow_relay_times_out() {
        let (url, _) = fake_relay().await;
        let relay = Relay::new(&url, Duration::from_millis(300)).unwrap();
        let started = Instant::now();
        let r = relay.wake(&device("dev-slow1", "slow-ref-0123456789"), "mail", "").await;
        assert!(matches!(r, Err(WakeError::Other(ref e)) if e.contains("timed out")), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn registrations_are_checked() {
        let ok = NativeDeviceRow { p256dh: "x".into(), auth: "y".into(), ..device("3f2b8c1e-0000-4000-8000-000000000001", "AbC-_123456789012345") };
        assert_eq!(validate(&ok), Ok(()));
        assert!(validate(&NativeDeviceRow { device_id: "short".into(), ..ok.clone() }).is_err());
        assert!(validate(&NativeDeviceRow { device_id: "../../etc/passwd".into(), ..ok.clone() }).is_err());
        assert!(validate(&NativeDeviceRow { push_ref: "has space 0123456789".into(), ..ok.clone() }).is_err());
        assert!(validate(&NativeDeviceRow { platform: "ios".into(), ..ok.clone() }).is_err());
        assert!(validate(&NativeDeviceRow { name: "x".repeat(101), ..ok.clone() }).is_err());
        assert_eq!(kind_for(Some("reminder")), "calendar");
        assert_eq!(kind_for(Some("test")), "test");
        assert_eq!(kind_for(Some("badge")), "badge");
        assert_eq!(kind_for(None), "mail");
    }

    #[test]
    fn badge_pushes_are_debounced_and_capped() {
        let t0 = Instant::now();
        let mut s = BadgeState::default();
        // The first one waits only for the settle time.
        assert_eq!(s.due(t0), t0 + BADGE_SETTLE);
        assert!(s.wanted(3));
        s.attempted(t0 + BADGE_SETTLE);
        s.delivered(3);
        assert!(!s.wanted(3), "the same count is not sent again");
        assert!(s.wanted(2));
        assert!(s.too_soon(t0 + Duration::from_secs(10)));
        assert!(!s.too_soon(t0 + BADGE_SETTLE + BADGE_MIN_GAP));
        // The next one: not within 30 s of the last.
        let next = s.due(t0 + Duration::from_secs(6));
        assert_eq!(next, t0 + BADGE_SETTLE + BADGE_MIN_GAP);
        // Later than that: just the settle time.
        let later = t0 + Duration::from_secs(120);
        assert_eq!(s.due(later), later + BADGE_SETTLE);
        // A mail push that carried the count counts as delivered, not as a badge push.
        s.delivered(5);
        assert!(!s.wanted(5));
        assert_eq!(s.recent.len(), 1);
    }

    #[test]
    fn badge_pushes_stay_within_the_hourly_cap() {
        let t0 = Instant::now();
        let mut s = BadgeState::default();
        let mut now = t0;
        for _ in 0..BADGE_PER_HOUR {
            now = s.due(now);
            s.attempted(now);
        }
        // 40 pushes every 30 s took 19.5 min (plus the settle time); the 41st
        // waits until the first is an hour old.
        let first = t0 + BADGE_SETTLE;
        assert_eq!(s.due(now), first + HOUR);
        // Once it is, room again, and the old ones are forgotten.
        let much_later = first + HOUR + Duration::from_secs(1);
        assert_eq!(s.due(much_later), much_later + BADGE_SETTLE);
        assert_eq!(s.recent.len(), BADGE_PER_HOUR - 1);
        // Worst case within any hour: never more than the cap.
        let mut s = BadgeState::default();
        let mut now = t0;
        let mut sent = Vec::new();
        while now < t0 + 3 * HOUR {
            now = s.due(now);
            s.attempted(now);
            sent.push(now);
        }
        for (i, t) in sent.iter().enumerate() {
            let within = sent[i..].iter().take_while(|u| **u < *t + HOUR).count();
            assert!(within <= BADGE_PER_HOUR, "{within} in an hour");
        }
    }

    #[test]
    fn relay_url_from_config() {
        let mut c = crate::config::AppConfig::test_defaults();
        assert_eq!(relay_url(&c), None);
        c.native_push_relay = Some("  ".into());
        assert_eq!(relay_url(&c), None);
        c.native_push_relay = Some("https://push.rave.example/".into());
        assert_eq!(relay_url(&c).as_deref(), Some("https://push.rave.example"));
        assert!(Relay::new("ftp://x", TIMEOUT).is_err());
        // https anywhere; plain http only to this machine.
        assert!(Relay::new("https://push.rave.example", TIMEOUT).is_ok());
        assert!(Relay::new("http://push.rave.example", TIMEOUT).is_err());
        assert!(Relay::new("http://192.0.2.10:8080", TIMEOUT).is_err());
        assert!(Relay::new("http://127.0.0.1:8080", TIMEOUT).is_ok());
        assert!(Relay::new("http://localhost:8080", TIMEOUT).is_ok());
        assert!(Relay::new("http://[::1]:8080", TIMEOUT).is_ok());
    }
}
